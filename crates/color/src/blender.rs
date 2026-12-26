//! Blender's AgX and Filmic view transforms (Blender 5 color management)
//! for the sRGB display, rebuilt from the tables of an installed Blender.
//!
//! Each follows the chain Blender's OpenColorIO config describes, with the
//! look applied the way Blender applies it: scene linear → the look's
//! process space → look → back to scene linear → view transform. The
//! matrices are the config's color space conversions, taken from
//! OpenColorIO, between Nade's scene-linear Rec.709 and the spaces used.

use std::path::Path;

use nade_core::color::Look;

use crate::lut::{Lut1d, Lut3d};
use crate::program::{AgxLook, AgxProgram, Table};
use crate::punchy::{PUNCHY, PUNCHY_HI, PUNCHY_LO};

pub type Matrix = [[f32; 3]; 3];

/// Linear Rec.709 → Linear FilmLight E-Gamut.
const REC709_TO_EGAMUT: Matrix = [
	[0.559_371_1, 0.304_783_34, 0.135_845_56],
	[0.076_220_706, 0.787_971_8, 0.135_807_47],
	[0.065_526_71, 0.164_546_76, 0.769_926_5],
];
/// Linear FilmLight E-Gamut → Linear Rec.2020.
const EGAMUT_TO_REC2020: Matrix = [
	[1.137_580_8, 0.008_350_408, -0.145_931_17],
	[-0.019_087_473, 1.215_335_2, -0.196_247_86],
	[-0.097_311_06, -0.100_873_16, 1.198_184_3],
];
/// Linear Rec.2020 → Linear FilmLight E-Gamut.
const REC2020_TO_EGAMUT: Matrix = [
	[0.888_404_1, 0.002_916_328_4, 0.108_679_585],
	[0.025_956_578, 0.834_243_36, 0.139_800_15],
	[0.074_337_39, 0.070_470_42, 0.855_192_1],
];
/// AgX Log's chroma inset and rotation of the Rec.2020 primaries.
const AGX_INSET: Matrix = [
	[0.856_627_15, 0.095_121_24, 0.048_251_606],
	[0.137_318_97, 0.761_242, 0.101_439_04],
	[0.111_898_21, 0.076_799_42, 0.811_302_4],
];
/// "AgX - Greyscale" luminance weights (in AgX Log's inset primaries).
const AGX_GREY: [f32; 3] = [0.258_923_54, 0.610_498_5, 0.130_577_93];

/// Pivot of the contrast of AgX's looks: OpenColorIO's default, in AgX Log.
const AGX_PIVOT: f32 = 0.4;

/// Stops below / above 18% grey the AgX log encodings span (`lg2` allocation).
const AGX_LOG: [f32; 2] = [-12.473_93, 12.526_069];
/// Filmic Log's encoding range, and the range it decodes with.
const FILMIC_LOG: [f32; 2] = [-12.473_931, 12.526_069];
const FILMIC_LOG_DECODE: [f32; 2] = [-12.473_931, 4.026_069];
/// Filmic Log ends with a uniform allocation from `0..=0.66`.
const FILMIC_SCALE: f32 = 0.66;

/// Rec.709 → E-Gamut and back, the primaries AgX's tables are laid out in.
/// sRGB display code of a Rec.1886 (gamma 2.4) code value: AgX's tables
/// encode their output for Rec.1886, and Blender re-encodes it for sRGB.
#[inline]
fn rec1886_to_srgb(value: f32) -> f32 {
	nade_core::color::linear_to_srgb(value.max(0.0).powf(2.4))
}

#[inline]
fn apply(matrix: &Matrix, v: [f32; 3]) -> [f32; 3] {
	matrix.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn inverse(m: &Matrix) -> Matrix {
	let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
		+ m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
	let cofactor = |r0: usize, r1: usize, c0: usize, c1: usize| m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0];
	[
		[cofactor(1, 2, 1, 2), -cofactor(0, 2, 1, 2), cofactor(0, 1, 1, 2)],
		[-cofactor(1, 2, 0, 2), cofactor(0, 2, 0, 2), -cofactor(0, 1, 0, 2)],
		[cofactor(1, 2, 0, 1), -cofactor(0, 2, 0, 1), cofactor(0, 1, 0, 1)],
	]
	.map(|row| row.map(|value| value / det))
}

/// OpenColorIO's `lg2` allocation: log2 mapped from `[lo, hi]` to `0..=1`
/// (zero and negative light count as the smallest float).
#[inline]
fn log_encode(v: [f32; 3], [lo, hi]: [f32; 2]) -> [f32; 3] {
	v.map(|value| (value.max(f32::MIN_POSITIVE).log2() - lo) / (hi - lo))
}

#[inline]
fn log_decode(v: [f32; 3], [lo, hi]: [f32; 2]) -> [f32; 3] {
	v.map(|value| (value * (hi - lo) + lo).exp2())
}

/// Blender's AgX: the base formation table and the luminance compensation
/// table its looks are graded through.
pub(crate) struct Agx {
	base: Lut3d,
	luminance: Lut3d,
	inset_inverse: Matrix,
}

impl Agx {
	/// Reads the tables from a Blender 5 color management folder.
	pub(crate) fn load(folder: &Path) -> Result<Self, String> {
		let base = read(&folder.join("luts/AgX_Base_sRGB.cube"))?;
		// Blender 4 の AgX は入力の符号化が異なるので使わない
		if !base.contains("E Gamut Log2") {
			return Err("AgX tables of an older Blender (Blender 5 or later is needed)".into());
		}
		let luminance = read(&folder.join("luts/luminance_compensation_bt2020.cube"))?;
		Ok(Self {
			base: Lut3d::parse_cube(&base)?,
			luminance: Lut3d::parse_cube(&luminance)?,
			inset_inverse: inverse(&AGX_INSET),
		})
	}

	/// sRGB display code values (`0..=1`) of scene-linear Rec.709 light,
	/// computed in full.
	pub(crate) fn display(&self, linear: [f32; 3], look: Look) -> [f32; 3] {
		let mut coordinates = Self::coordinates(linear);
		if look != Look::None {
			coordinates = self.look(coordinates, look);
		}
		self.form(coordinates)
	}

	/// The tables and numbers [`Self::display`] works with.
	pub(crate) fn program(&self, look: Look) -> AgxProgram<'_> {
		AgxProgram {
			base: Table::of(&self.base),
			luminance: Table::of(&self.luminance),
			stops: AGX_LOG,
			rec709_to_egamut: REC709_TO_EGAMUT,
			egamut_to_rec2020: EGAMUT_TO_REC2020,
			inset: AGX_INSET,
			inset_inverse: self.inset_inverse,
			rec2020_to_egamut: REC2020_TO_EGAMUT,
			look: agx_look(look),
		}
	}

	/// Coordinates of the forming table for scene-linear Rec.709 light:
	/// log2 of its E-Gamut values.
	#[inline]
	fn coordinates(linear: [f32; 3]) -> [f32; 3] {
		log_encode(apply(&REC709_TO_EGAMUT, linear), AGX_LOG)
	}

	/// sRGB display code values (`0..=1`) at forming-table coordinates.
	#[inline]
	fn form(&self, coordinates: [f32; 3]) -> [f32; 3] {
		self.base.sample(coordinates).map(rec1886_to_srgb)
	}

	/// Forming-table coordinates with `look` applied: the look grades AgX
	/// Log, and the result returns to scene-linear light (Rec.2020).
	fn look(&self, coordinates: [f32; 3], look: Look) -> [f32; 3] {
		let log = self.agx_log(coordinates);
		let graded = grade_agx(log, look);
		let rec2020 = apply(&self.inset_inverse, log_decode(graded, AGX_LOG));
		log_encode(apply(&REC2020_TO_EGAMUT, rec2020), AGX_LOG)
	}

	/// AgX Log at forming-table coordinates: luminance compensation in
	/// Rec.2020, chroma inset, log2.
	fn agx_log(&self, coordinates: [f32; 3]) -> [f32; 3] {
		let compensated = log_decode(self.luminance.sample(coordinates), AGX_LOG);
		let rec2020 = apply(&EGAMUT_TO_REC2020, compensated);
		log_encode(apply(&AGX_INSET, rec2020), AGX_LOG)
	}
}

/// An AgX look on AgX Log values.
fn grade_agx(log: [f32; 3], look: Look) -> [f32; 3] {
	match agx_look(look) {
		AgxLook::None => log,
		AgxLook::Curve { .. } => log.map(punchy),
		AgxLook::Greyscale { weights } => {
			let linear = log_decode(log, AGX_LOG);
			let grey = weights[0] * linear[0] + weights[1] * linear[1] + weights[2] * linear[2];
			log_encode([grey; 3], AGX_LOG)
		}
		AgxLook::Grade {
			pivot,
			contrast,
			saturation,
		} => grading_primary_log(log, pivot, contrast, saturation),
	}
}

fn agx_look(look: Look) -> AgxLook {
	let (contrast, saturation) = match look {
		Look::None => return AgxLook::None,
		Look::Punchy => {
			return AgxLook::Curve {
				values: &PUNCHY,
				range: [PUNCHY_LO, PUNCHY_HI],
			};
		}
		Look::Greyscale => return AgxLook::Greyscale { weights: AGX_GREY },
		Look::VeryHighContrast => (1.57, 0.9),
		Look::HighContrast => (1.4, 0.95),
		Look::MediumHighContrast => (1.2, 1.0),
		Look::MediumLowContrast => (0.9, 1.05),
		Look::LowContrast => (0.8, 1.1),
		Look::VeryLowContrast => (0.7, 1.15),
		Look::BaseContrast | Look::MediumContrast => (1.0, 1.0),
	};
	AgxLook::Grade {
		pivot: AGX_PIVOT,
		contrast,
		saturation,
	}
}

/// OpenColorIO's GradingPrimaryTransform, log style, with only contrast
/// (around `pivot`) and saturation set.
fn grading_primary_log(log: [f32; 3], pivot: f32, contrast: f32, saturation: f32) -> [f32; 3] {
	let contrasted = log.map(|value| (value - pivot) * contrast + pivot);
	let luma = 0.2126 * contrasted[0] + 0.7152 * contrasted[1] + 0.0722 * contrasted[2];
	contrasted.map(|value| luma + (value - luma) * saturation)
}

/// "AgX - Punchy" on one AgX Log channel.
fn punchy(value: f32) -> f32 {
	let last = (PUNCHY.len() - 1) as f32;
	let position = (value - PUNCHY_LO) / (PUNCHY_HI - PUNCHY_LO) * last;
	let position = if position > 0.0 { position.min(last) } else { 0.0 };
	let index = (position as usize).min(PUNCHY.len() - 2);
	let fraction = position - index as f32;
	PUNCHY[index] + (PUNCHY[index + 1] - PUNCHY[index]) * fraction
}

/// Blender's Filmic: the desaturation table of Filmic Log, its base contrast
/// curve, and the curves of its looks.
pub(crate) struct Filmic {
	desaturate: Lut3d,
	base: Lut1d,
	looks: Vec<(Look, Lut1d)>,
}

impl Filmic {
	pub(crate) fn load(folder: &Path) -> Result<Self, String> {
		let curve = |name: &str| Lut1d::parse_spi1d(&read(&folder.join("filmic").join(name))?);
		let looks = [
			(Look::VeryHighContrast, "filmic_to_1.20_1-00.spi1d"),
			(Look::HighContrast, "filmic_to_0.99_1-0075.spi1d"),
			(Look::MediumHighContrast, "filmic_to_0-85_1-011.spi1d"),
			(Look::MediumLowContrast, "filmic_to_0-60_1-04.spi1d"),
			(Look::LowContrast, "filmic_to_0-48_1-09.spi1d"),
			(Look::VeryLowContrast, "filmic_to_0-35_1-30.spi1d"),
		]
		.into_iter()
		.map(|(look, name)| Ok((look, curve(name)?)))
		.collect::<Result<_, String>>()?;
		Ok(Self {
			desaturate: Lut3d::parse_cube(&read(&folder.join("filmic/filmic_desat_33.cube"))?)?,
			base: curve("filmic_to_0-70_1-03.spi1d")?,
			looks,
		})
	}

	/// sRGB display code values (`0..=1`) of scene-linear Rec.709 light.
	pub(crate) fn display(&self, linear: [f32; 3], look: Look) -> [f32; 3] {
		let linear = if look == Look::None {
			linear
		} else {
			// Filmic Log で Look の曲線を掛けて基本の曲線を外し、シーンリニアに戻す
			let mut log = self.filmic_log(linear);
			if let Some((_, curve)) = self.looks.iter().find(|(candidate, _)| *candidate == look) {
				log = [0, 1, 2].map(|channel| self.base.inverse(channel, curve.sample(channel, log[channel])));
			}
			log_decode(log, FILMIC_LOG_DECODE)
		};
		let log = self.filmic_log(linear);
		[0, 1, 2].map(|channel| self.base.sample(channel, log[channel]))
	}

	fn filmic_log(&self, linear: [f32; 3]) -> [f32; 3] {
		self.desaturate
			.sample(log_encode(linear, FILMIC_LOG))
			.map(|value| value / FILMIC_SCALE)
	}
}

fn read(path: &Path) -> Result<String, String> {
	std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn matrices_invert() {
		let product = |a: &Matrix, b: &Matrix| -> Matrix {
			std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
		};
		let identity = product(&AGX_INSET, &inverse(&AGX_INSET));
		let round_trip = product(&EGAMUT_TO_REC2020, &REC2020_TO_EGAMUT);
		for (r, (row, trip)) in identity.iter().zip(&round_trip).enumerate() {
			for c in 0..3 {
				let expected = if r == c { 1.0 } else { 0.0 };
				assert!((row[c] - expected).abs() < 1e-5 && (trip[c] - expected).abs() < 1e-5);
			}
		}
	}

	#[test]
	fn log_allocation_matches_opencolorio() {
		// OpenColorIO: 0.18 → 0.39999956、0 は最小の浮動小数として扱う
		assert!((log_encode([0.18; 3], AGX_LOG)[0] - 0.399_999_56).abs() < 1e-5);
		assert!((log_encode([0.0; 3], AGX_LOG)[0] - -4.541_043).abs() < 1e-4);
		assert!((log_decode([1.0; 3], AGX_LOG)[0] - 5_898.235).abs() < 0.05);
	}

	#[test]
	fn grading_matches_opencolorio() {
		// OpenColorIO の GradingPrimaryTransform (log, contrast 1.4, saturation 0.95)
		let out = grading_primary_log([0.6, 0.4, 0.2], AGX_PIVOT, 1.4, 0.95);
		for (value, expected) in out.into_iter().zip([0.667_965_6, 0.401_965_6, 0.135_965_6]) {
			assert!((value - expected).abs() < 1e-6, "{out:?}");
		}
		assert!((punchy(0.3) - 0.242_274_34).abs() < 1e-4);
		assert!((punchy(1.0) - 1.000_012_4).abs() < 1e-4);
	}
}
