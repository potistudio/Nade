//! Decoding stills into premultiplied 8-bit pictures.

use anyhow::{Context, Result};
use image::DynamicImage;
use std::path::Path;
use std::sync::OnceLock;

use crate::Picture;

/// Entries of the linear → sRGB table over `0..=1`.
const SRGB_TABLE_SIZE: usize = 16384;

/// Premultiplied 8-bit picture of the still at `path`.
///
/// Float images (OpenEXR) hold premultiplied scene-linear light: they are
/// converted to sRGB and values above 1 are clipped. `exr_layer` names the
/// OpenEXR layer to read (see [`crate::exr_view_layers`]); other formats
/// ignore it.
pub fn decode_still(path: &Path, exr_layer: Option<&str>) -> Result<Picture> {
	if is_exr(path) {
		return crate::exr::decode(path, exr_layer);
	}
	let image = image::open(path).with_context(|| format!("decoding {}", path.display()))?;
	Ok(match image {
		DynamicImage::ImageRgba32F(linear) => {
			let (width, height) = linear.dimensions();
			let mut picture = Picture::new(width, height);
			for (out, pixel) in picture.pixels_mut().zip(linear.pixels()) {
				out.0 = linear_premultiplied_to_srgb(pixel.0);
			}
			picture
		}
		DynamicImage::ImageRgb32F(linear) => {
			let (width, height) = linear.dimensions();
			let mut picture = Picture::new(width, height);
			for (out, pixel) in picture.pixels_mut().zip(linear.pixels()) {
				let [r, g, b] = pixel.0;
				out.0 = linear_premultiplied_to_srgb([r, g, b, 1.0]);
			}
			picture
		}
		image => {
			let mut picture = image.into_rgba8();
			premultiply(&mut picture);
			picture
		}
	})
}

/// Pixel size of the still at `path`, read from its header.
pub(crate) fn still_dimensions(path: &Path) -> Result<(u32, u32)> {
	if is_exr(path) {
		return crate::exr::dimensions(path);
	}
	image::image_dimensions(path).with_context(|| format!("reading image header of {}", path.display()))
}

pub(crate) fn is_exr(path: &Path) -> bool {
	path.extension()
		.is_some_and(|extension| extension.eq_ignore_ascii_case("exr"))
}

/// Premultiplied linear RGBA → premultiplied sRGB bytes.
pub(crate) fn linear_premultiplied_to_srgb([r, g, b, a]: [f32; 4]) -> [u8; 4] {
	let alpha = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 };
	if alpha <= 0.0 {
		return [0; 4];
	}
	let to_byte = |value: f32| (value * 255.0 + 0.5) as u8;
	// 乗算を外してから変換し、掛け直す（乗算済みのまま変換すると縁が暗くなる）
	let channel = |value: f32| to_byte(srgb_encode(value / alpha) * alpha);
	[channel(r), channel(g), channel(b), to_byte(alpha)]
}

/// sRGB encoding of a linear value, clipped to `0..=1`.
fn srgb_encode(linear: f32) -> f32 {
	static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
	let table = TABLE.get_or_init(|| {
		(0..SRGB_TABLE_SIZE)
			.map(|index| srgb_oetf(index as f32 / (SRGB_TABLE_SIZE - 1) as f32))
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
	table[(linear * (SRGB_TABLE_SIZE - 1) as f32 + 0.5) as usize]
}

fn srgb_oetf(linear: f32) -> f32 {
	if linear <= 0.0031308 {
		linear * 12.92
	} else {
		1.055 * linear.powf(1.0 / 2.4) - 0.055
	}
}

/// Straight alpha → premultiplied alpha, in place.
pub(crate) fn premultiply(picture: &mut Picture) {
	for pixel in picture.pixels_mut() {
		let alpha = u16::from(pixel[3]);
		if alpha == 255 {
			continue;
		}
		for channel in 0..3 {
			pixel[channel] = ((u16::from(pixel[channel]) * alpha + 127) / 255) as u8;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn linear_light_is_encoded_as_srgb() {
		assert_eq!(linear_premultiplied_to_srgb([0.0, 0.0, 0.0, 1.0]), [0, 0, 0, 255]);
		assert_eq!(linear_premultiplied_to_srgb([1.0, 1.0, 1.0, 1.0]), [255, 255, 255, 255]);
		// リニア 0.2158 ≒ sRGB 128/255
		assert_eq!(linear_premultiplied_to_srgb([0.2158, 0.2158, 0.2158, 1.0])[0], 128);
		// 1 を超える値はクリップする
		assert_eq!(linear_premultiplied_to_srgb([4.0, 0.5, -1.0, 1.0])[0], 255);
		assert_eq!(linear_premultiplied_to_srgb([4.0, 0.5, -1.0, 1.0])[2], 0);
	}

	#[test]
	fn premultiplied_linear_keeps_its_coverage() {
		// 半透明の白（乗算済みリニア 0.5）は sRGB でも白の半分
		assert_eq!(linear_premultiplied_to_srgb([0.5, 0.5, 0.5, 0.5]), [128, 128, 128, 128]);
		assert_eq!(linear_premultiplied_to_srgb([0.3, 0.3, 0.3, 0.0]), [0; 4]);
		assert_eq!(linear_premultiplied_to_srgb([f32::NAN, 0.0, 0.0, f32::NAN]), [0; 4]);
	}

	#[test]
	fn decodes_exr_and_png() {
		let dir = std::env::temp_dir().join(format!("nade-media-decode-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();

		let exr = dir.join("grey.exr");
		image::Rgba32FImage::from_pixel(4, 2, image::Rgba([0.2158, 0.2158, 0.2158, 1.0]))
			.save(&exr)
			.unwrap();
		let picture = decode_still(&exr, None).expect("exr decodes");
		assert_eq!(picture.dimensions(), (4, 2));
		assert_eq!(picture.get_pixel(0, 0).0, [128, 128, 128, 255]);

		let png = dir.join("half.png");
		image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 100, 0, 128]))
			.save(&png)
			.unwrap();
		assert_eq!(decode_still(&png, None).unwrap().get_pixel(0, 0).0, [100, 50, 0, 128]);
		assert!(decode_still(&dir.join("missing.png"), None).is_err());
	}
}
