//! sRGB ⇄ scene-linear conversions.
//!
//! Compositing happens in premultiplied scene-linear light (values may go
//! past 1). Colors picked in the UI and 8-bit footage are sRGB encoded, and
//! the finished frame is encoded back to 8-bit sRGB for the screen and the
//! encoder.

use std::sync::OnceLock;

/// Entries of the linear → sRGB table over `0..=1`.
const ENCODE_TABLE_SIZE: usize = 16384;

/// Linear light of an sRGB encoded value (`0..=1`; values outside follow
/// the curve's mirror / extension so nothing is clipped).
#[inline]
pub fn srgb_to_linear(encoded: f32) -> f32 {
	if encoded <= 0.04045 {
		encoded / 12.92
	} else {
		((encoded + 0.055) / 1.055).powf(2.4)
	}
}

/// sRGB encoding of linear light (not clipped).
#[inline]
pub fn linear_to_srgb(linear: f32) -> f32 {
	if linear <= 0.0031308 {
		linear * 12.92
	} else {
		1.055 * linear.powf(1.0 / 2.4) - 0.055
	}
}

/// Linear light of a straight sRGB color (alpha, if any, is kept).
#[inline]
pub fn srgb_color_to_linear<const N: usize>(color: [f32; N]) -> [f32; N] {
	let mut out = color;
	for channel in out.iter_mut().take(3) {
		*channel = srgb_to_linear(*channel);
	}
	out
}

/// Premultiplied linear RGBA of a straight sRGB RGBA color.
#[inline]
pub fn premultiplied_linear(color: [f32; 4]) -> [f32; 4] {
	let alpha = color[3].clamp(0.0, 1.0);
	let [r, g, b] = [color[0], color[1], color[2]].map(srgb_to_linear);
	[r * alpha, g * alpha, b * alpha, alpha]
}

/// Premultiplied linear RGBA of premultiplied sRGB encoded floats (the
/// color is taken off its alpha, decoded, and put back on).
#[inline]
pub fn srgb_premultiplied_to_linear(pixel: [f32; 4]) -> [f32; 4] {
	let alpha = pixel[3];
	if alpha <= 0.0 {
		return [0.0; 4];
	}
	let decode = |channel: f32| srgb_to_linear(channel / alpha) * alpha;
	[decode(pixel[0]), decode(pixel[1]), decode(pixel[2]), alpha]
}

/// Linear light of each 8-bit sRGB code value.
pub fn srgb8_to_linear_table() -> &'static [f32; 256] {
	static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
	TABLE.get_or_init(|| std::array::from_fn(|code| srgb_to_linear(code as f32 / 255.0)))
}

/// Premultiplied linear RGBA of a premultiplied 8-bit sRGB pixel.
#[inline]
pub fn srgb8_premultiplied_to_linear(table: &[f32; 256], [r, g, b, a]: [u8; 4]) -> [f32; 4] {
	match a {
		0 => [0.0; 4],
		255 => [table[r as usize], table[g as usize], table[b as usize], 1.0],
		_ => {
			// 乗算を外した色で表を引き、掛け直す
			let alpha = f32::from(a) / 255.0;
			let straight = |code: u8| {
				let index = ((u16::from(code) * 255 + u16::from(a) / 2) / u16::from(a)).min(255);
				table[index as usize] * alpha
			};
			[straight(r), straight(g), straight(b), alpha]
		}
	}
}

/// sRGB encoding of linear light, clipped to `0..=1`.
#[inline]
pub fn encode_srgb_clipped(linear: f32) -> f32 {
	static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
	let table = TABLE.get_or_init(|| {
		(0..ENCODE_TABLE_SIZE)
			.map(|index| linear_to_srgb(index as f32 / (ENCODE_TABLE_SIZE - 1) as f32))
			.collect()
	});
	if linear.is_nan() || linear <= 0.0 {
		return 0.0;
	}
	if linear >= 1.0 {
		return 1.0;
	}
	// 暗部は表の刻みより細かく変わるので式で求める
	if linear < 0.0031308 {
		return linear * 12.92;
	}
	table[(linear * (ENCODE_TABLE_SIZE - 1) as f32 + 0.5) as usize]
}

/// Premultiplied 8-bit sRGB pixel of premultiplied linear light. Light past
/// 1 is clipped here, at the very end.
#[inline]
pub fn linear_premultiplied_to_srgb8([r, g, b, a]: [f32; 4]) -> [u8; 4] {
	let alpha = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 };
	if alpha <= 0.0 {
		return [0; 4];
	}
	let to_byte = |value: f32| (value * 255.0 + 0.5) as u8;
	// 乗算を外してから変換し、掛け直す（乗算済みのまま変換すると縁が暗くなる）
	let channel = |value: f32| to_byte(encode_srgb_clipped(value / alpha) * alpha);
	[channel(r), channel(g), channel(b), to_byte(alpha)]
}

/// How a composition's scene-linear light becomes the picture on screen and
/// in the exported file.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ColorView {
	pub transform: ViewTransform,
	/// Only for transforms that have looks; see [`ViewTransform::looks`].
	pub look: Look,
	/// Stops applied to the scene-linear light before the view transform.
	pub exposure: f32,
}

impl ColorView {
	/// The look that applies: `None` when the transform has no such look.
	pub fn effective_look(&self) -> Look {
		if self.transform.looks().contains(&self.look) {
			self.look
		} else {
			Look::None
		}
	}
}

/// Tone mapping from scene-linear light to the sRGB display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum ViewTransform {
	/// The plain sRGB curve: light past 1 is clipped.
	#[default]
	Standard,
	/// Blender's AgX (needs Blender's color management files).
	AgX,
	/// Blender's Filmic (needs Blender's color management files).
	Filmic,
	/// ACES 1.0 filmic curve, Stephen Hill's fit of the RRT + sRGB ODT.
	Aces,
	/// Khronos PBR Neutral.
	PbrNeutral,
}

impl ViewTransform {
	pub const ALL: [Self; 5] = [Self::Standard, Self::AgX, Self::Filmic, Self::Aces, Self::PbrNeutral];

	pub fn label(self) -> &'static str {
		match self {
			Self::Standard => "Standard",
			Self::AgX => "AgX",
			Self::Filmic => "Filmic",
			Self::Aces => "ACES",
			Self::PbrNeutral => "Khronos PBR Neutral",
		}
	}

	/// Looks this transform offers, `Look::None` first (as Blender lists them).
	pub fn looks(self) -> &'static [Look] {
		match self {
			Self::AgX => &[
				Look::None,
				Look::Punchy,
				Look::Greyscale,
				Look::VeryHighContrast,
				Look::HighContrast,
				Look::MediumHighContrast,
				Look::BaseContrast,
				Look::MediumLowContrast,
				Look::LowContrast,
				Look::VeryLowContrast,
			],
			Self::Filmic => &[
				Look::None,
				Look::VeryHighContrast,
				Look::HighContrast,
				Look::MediumHighContrast,
				Look::MediumContrast,
				Look::MediumLowContrast,
				Look::LowContrast,
				Look::VeryLowContrast,
			],
			_ => &[Look::None],
		}
	}
}

impl std::fmt::Display for ViewTransform {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.label())
	}
}

/// Creative look applied before the view transform (Blender's looks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum Look {
	#[default]
	None,
	Punchy,
	Greyscale,
	VeryHighContrast,
	HighContrast,
	MediumHighContrast,
	/// AgX only.
	BaseContrast,
	/// Filmic only.
	MediumContrast,
	MediumLowContrast,
	LowContrast,
	VeryLowContrast,
}

impl Look {
	pub fn label(self) -> &'static str {
		match self {
			Self::None => "None",
			Self::Punchy => "Punchy",
			Self::Greyscale => "Greyscale",
			Self::VeryHighContrast => "Very High Contrast",
			Self::HighContrast => "High Contrast",
			Self::MediumHighContrast => "Medium High Contrast",
			Self::BaseContrast => "Base Contrast",
			Self::MediumContrast => "Medium Contrast",
			Self::MediumLowContrast => "Medium Low Contrast",
			Self::LowContrast => "Low Contrast",
			Self::VeryLowContrast => "Very Low Contrast",
		}
	}
}

impl std::fmt::Display for Look {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.label())
	}
}

/// How a footage item's pixel values become the working space's
/// premultiplied scene-linear Rec.709 light (After Effects' Interpret
/// Footage): its color space, input view and alpha.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct InputColor {
	pub space: InputColorSpace,
	/// A view transform applied as the footage comes in: the picture enters
	/// as that view shows it (display light, `0..=1`), ready to composite
	/// as a finished picture. Non-Color footage and data passes ignore it.
	pub view: Option<ColorView>,
	/// How the color channels relate to the alpha channel.
	pub alpha: AlphaMode,
}

/// How footage stores its alpha channel (After Effects' Interpret Footage
/// › Alpha).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum AlphaMode {
	/// Premultiplied for OpenEXR and other float images, straight for
	/// everything else (PNG, video), as those formats are usually written.
	#[default]
	Auto,
	/// Color channels are not multiplied by alpha (PNG).
	Straight,
	/// Color channels are already multiplied by alpha (OpenEXR, renders
	/// over black).
	Premultiplied,
	/// The picture is opaque: alpha is dropped and the color kept.
	Ignore,
}

impl AlphaMode {
	pub const ALL: [Self; 4] = [Self::Auto, Self::Straight, Self::Premultiplied, Self::Ignore];

	pub fn label(self) -> &'static str {
		match self {
			Self::Auto => "Auto",
			Self::Straight => "Straight",
			Self::Premultiplied => "Premultiplied",
			Self::Ignore => "Ignore",
		}
	}

	/// What Auto means for a picture decoded from floats (`float`) or not.
	pub fn auto_for(float: bool) -> Self {
		if float { Self::Premultiplied } else { Self::Straight }
	}
}

impl std::fmt::Display for AlphaMode {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.label())
	}
}

impl InputColor {
	/// The space and input view that apply to a picture: `float` when it was
	/// decoded from floats (OpenEXR), `data` when it is a data pass (see
	/// [`crate::is_data_pass`]), which is always Non-Color.
	pub fn resolve(&self, float: bool, data: bool) -> (InputColorSpace, Option<ColorView>) {
		let space = match self.space {
			_ if data => InputColorSpace::NonColor,
			InputColorSpace::Auto if float => InputColorSpace::LinearRec709,
			InputColorSpace::Auto => InputColorSpace::Srgb,
			space => space,
		};
		let view = self.view.filter(|_| space != InputColorSpace::NonColor);
		(space, view)
	}

	/// How the alpha of a picture is stored: `float` when it was decoded
	/// from floats (OpenEXR). A data pass (`data`) is kept as it is stored,
	/// its channels being values, not color over alpha.
	pub fn resolve_alpha(&self, float: bool, data: bool) -> AlphaMode {
		match self.alpha {
			_ if data => AlphaMode::Premultiplied,
			AlphaMode::Auto => AlphaMode::auto_for(float),
			alpha => alpha,
		}
	}

	/// Every setting is Auto (or none): footage is read as its format says.
	pub fn is_default(&self) -> bool {
		*self == Self::default()
	}

	/// A hashable stand-in for the settings, for caches keyed by them.
	pub fn key(&self) -> InputColorKey {
		InputColorKey {
			space: self.space,
			view: self
				.view
				.map(|view| (view.transform, view.look, view.exposure.to_bits())),
			alpha: self.alpha,
		}
	}
}

/// [`InputColor`] as a hashable key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct InputColorKey {
	space: InputColorSpace,
	view: Option<(ViewTransform, Look, u32)>,
	alpha: AlphaMode,
}

/// Color space footage pixel values are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum InputColorSpace {
	/// sRGB for 8-bit footage, Linear Rec.709 for OpenEXR.
	#[default]
	Auto,
	Srgb,
	/// sRGB curve with P3 (D65) primaries, as phones and Macs save.
	DisplayP3,
	LinearRec709,
	LinearRec2020,
	LinearDisplayP3,
	/// ACES AP1 primaries, linear.
	AcesCg,
	/// ACES AP0 primaries, linear.
	Aces2065,
	/// Not color (depth, normals, masks): values are used as they are, and
	/// no input view applies.
	NonColor,
}

/// Linear → linear Rec.709 matrices, as Blender's OpenColorIO config
/// converts (Bradford adaptation from the ACES white).
const REC2020_TO_REC709: [[f32; 3]; 3] = [
	[1.660_490_9, -0.587_641_2, -0.072_849_92],
	[-0.124_550_4, 1.132_899_9, -0.008_349_307],
	[-0.018_150_765, -0.100_578_94, 1.118_729_7],
];
const P3_TO_REC709: [[f32; 3]; 3] = [
	[1.224_940_2, -0.224_940_21, 0.0],
	[-0.042_056_933, 1.042_056_9, 0.0],
	[-0.019_637_555, -0.078_636_05, 1.098_273_6],
];
const AP1_TO_REC709: [[f32; 3]; 3] = [
	[1.705_051, -0.621_792_14, -0.083_258_93],
	[-0.130_256_4, 1.140_804_8, -0.010_548_267],
	[-0.024_003_355, -0.128_969, 1.152_972_3],
];
const AP0_TO_REC709: [[f32; 3]; 3] = [
	[2.521_686, -1.134_131, -0.387_555_24],
	[-0.276_479_87, 1.372_719, -0.096_239_13],
	[-0.015_378_06, -0.152_975_37, 1.168_353_4],
];

impl InputColorSpace {
	pub const ALL: [Self; 9] = [
		Self::Auto,
		Self::Srgb,
		Self::DisplayP3,
		Self::LinearRec709,
		Self::LinearRec2020,
		Self::LinearDisplayP3,
		Self::AcesCg,
		Self::Aces2065,
		Self::NonColor,
	];

	pub fn label(self) -> &'static str {
		match self {
			Self::Auto => "Auto",
			Self::Srgb => "sRGB",
			Self::DisplayP3 => "Display P3",
			Self::LinearRec709 => "Linear Rec.709",
			Self::LinearRec2020 => "Linear Rec.2020",
			Self::LinearDisplayP3 => "Linear Display P3",
			Self::AcesCg => "ACEScg",
			Self::Aces2065 => "ACES2065-1",
			Self::NonColor => "Non-Color",
		}
	}

	/// Leaves pixel values as they are decoded (8-bit values read as
	/// `0..=1`).
	pub fn is_identity(self) -> bool {
		matches!(self, Self::LinearRec709 | Self::NonColor)
	}

	/// Scene-linear Rec.709 light of a pixel value in this space (`Auto`
	/// reads as Linear Rec.709; resolve it first, see
	/// [`InputColor::resolve`]).
	#[inline]
	pub fn to_linear_rec709(self, rgb: [f32; 3]) -> [f32; 3] {
		let apply = |m: &[[f32; 3]; 3], v: [f32; 3]| m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2]);
		match self {
			Self::Auto | Self::LinearRec709 | Self::NonColor => rgb,
			Self::Srgb => rgb.map(srgb_to_linear),
			Self::DisplayP3 => apply(&P3_TO_REC709, rgb.map(srgb_to_linear)),
			Self::LinearRec2020 => apply(&REC2020_TO_REC709, rgb),
			Self::LinearDisplayP3 => apply(&P3_TO_REC709, rgb),
			Self::AcesCg => apply(&AP1_TO_REC709, rgb),
			Self::Aces2065 => apply(&AP0_TO_REC709, rgb),
		}
	}

	/// [`Self::to_linear_rec709`] as data: whether the sRGB curve is taken
	/// off first, then the matrix (by rows).
	pub fn rec709_program(self) -> (bool, [[f32; 3]; 3]) {
		// 0 と 1 はカーブで動かないので、原色の行き先がそのまま行列の列になる
		let columns = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|axis| self.to_linear_rec709(axis));
		let rows = [0, 1, 2].map(|row| columns.map(|column| column[row]));
		(matches!(self, Self::Srgb | Self::DisplayP3), rows)
	}
}

impl std::fmt::Display for InputColorSpace {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.label())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn looks_belong_to_their_transform() {
		let view = ColorView {
			transform: ViewTransform::Filmic,
			look: Look::Punchy,
			exposure: 0.0,
		};
		assert_eq!(view.effective_look(), Look::None, "Punchy is an AgX look");
		let view = ColorView {
			transform: ViewTransform::AgX,
			..view
		};
		assert_eq!(view.effective_look(), Look::Punchy);
		assert_eq!(ViewTransform::Aces.looks(), [Look::None]);
	}

	#[test]
	fn curves_round_trip() {
		for value in [0.0, 0.002, 0.04, 0.2, 0.5, 0.9, 1.0, 3.0] {
			assert!((linear_to_srgb(srgb_to_linear(value)) - value).abs() < 1e-5, "{value}");
		}
		// sRGB 128/255 ≒ リニア 0.2158
		assert!((srgb_to_linear(128.0 / 255.0) - 0.2158).abs() < 1e-3);
	}

	#[test]
	fn encodes_linear_light_as_srgb_bytes() {
		assert_eq!(linear_premultiplied_to_srgb8([0.0, 0.0, 0.0, 1.0]), [0, 0, 0, 255]);
		assert_eq!(
			linear_premultiplied_to_srgb8([1.0, 1.0, 1.0, 1.0]),
			[255, 255, 255, 255]
		);
		assert_eq!(linear_premultiplied_to_srgb8([0.2158, 0.2158, 0.2158, 1.0])[0], 128);
		// 1 を超える値は最後にクリップする
		assert_eq!(linear_premultiplied_to_srgb8([4.0, 0.5, -1.0, 1.0])[0], 255);
		assert_eq!(linear_premultiplied_to_srgb8([4.0, 0.5, -1.0, 1.0])[2], 0);
		// 半透明の白（乗算済みリニア 0.5）は sRGB でも白の半分
		assert_eq!(
			linear_premultiplied_to_srgb8([0.5, 0.5, 0.5, 0.5]),
			[128, 128, 128, 128]
		);
		assert_eq!(linear_premultiplied_to_srgb8([f32::NAN, 0.0, 0.0, f32::NAN]), [0; 4]);
	}

	#[test]
	fn decodes_premultiplied_srgb() {
		let table = srgb8_to_linear_table();
		assert_eq!(
			srgb8_premultiplied_to_linear(table, [255, 0, 0, 255]),
			[1.0, 0.0, 0.0, 1.0]
		);
		assert_eq!(srgb8_premultiplied_to_linear(table, [9, 9, 9, 0]), [0.0; 4]);
		// 半透明の白は、乗算を外すと白
		let half = srgb8_premultiplied_to_linear(table, [128, 128, 128, 128]);
		assert!((half[0] - 128.0 / 255.0).abs() < 1e-6 && half[3] == half[0]);
		let float = srgb_premultiplied_to_linear([0.5, 0.25, 0.0, 0.5]);
		assert!((float[0] - 0.5).abs() < 1e-6);
		assert!((float[1] - srgb_to_linear(0.5) * 0.5).abs() < 1e-6);
		assert_eq!(premultiplied_linear([1.0, 1.0, 1.0, 0.5]), [0.5, 0.5, 0.5, 0.5]);
	}

	#[test]
	fn input_spaces_resolve_by_picture_and_pass() {
		let auto = InputColor::default();
		assert_eq!(auto.resolve(false, false).0, InputColorSpace::Srgb);
		assert_eq!(auto.resolve(true, false).0, InputColorSpace::LinearRec709);
		let toned = InputColor {
			space: InputColorSpace::AcesCg,
			view: Some(ColorView {
				transform: ViewTransform::AgX,
				..ColorView::default()
			}),
			..InputColor::default()
		};
		assert_eq!(toned.resolve(true, false), (InputColorSpace::AcesCg, toned.view));
		assert_eq!(
			toned.resolve(true, true),
			(InputColorSpace::NonColor, None),
			"data passes stay data"
		);
		assert_ne!(toned.key(), auto.key());
	}

	#[test]
	fn alpha_resolves_by_picture_and_pass() {
		let auto = InputColor::default();
		assert_eq!(auto.resolve_alpha(false, false), AlphaMode::Straight);
		assert_eq!(auto.resolve_alpha(true, false), AlphaMode::Premultiplied);
		let ignore = InputColor {
			alpha: AlphaMode::Ignore,
			..InputColor::default()
		};
		assert_eq!(ignore.resolve_alpha(false, false), AlphaMode::Ignore);
		assert_eq!(
			ignore.resolve_alpha(true, true),
			AlphaMode::Premultiplied,
			"data passes stay as stored"
		);
		assert_ne!(ignore.key(), auto.key());
	}

	#[test]
	fn input_spaces_convert_to_rec709() {
		let white = InputColorSpace::AcesCg.to_linear_rec709([1.0; 3]);
		assert!(white.iter().all(|value| (value - 1.0).abs() < 1e-3), "{white:?}");
		let grey = InputColorSpace::DisplayP3.to_linear_rec709([0.5; 3]);
		assert!((grey[0] - 0.214_036_85).abs() < 1e-4, "{grey:?}");
		assert_eq!(
			InputColorSpace::NonColor.to_linear_rec709([2.0, -1.0, 0.5]),
			[2.0, -1.0, 0.5]
		);
	}
}
