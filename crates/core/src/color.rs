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

#[cfg(test)]
mod tests {
	use super::*;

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
}
