//! Decoding stills into pictures, their values as the file stores them.

use anyhow::{Context, Result};
use image::DynamicImage;
use std::path::Path;

use crate::{LinearImage, Picture};

/// Picture of the still at `path`, its values as the file stores them:
/// alpha is not multiplied in (or out) here, see
/// [`nade_core::color::AlphaMode`].
///
/// Float images (OpenEXR) keep their scene-linear light, values past 1
/// included. `exr_layer` names the OpenEXR pass to read (see
/// [`crate::exr_passes`]); other formats ignore it. Everything else is 8-bit
/// sRGB.
pub fn decode_still(path: &Path, exr_layer: Option<&str>) -> Result<Picture> {
	if is_exr(path) {
		return crate::exr::decode(path, exr_layer);
	}
	let image = image::open(path).with_context(|| format!("decoding {}", path.display()))?;
	Ok(match image {
		DynamicImage::ImageRgba32F(linear) => {
			let mut picture = LinearImage::new(linear.width(), linear.height());
			for (x, y, pixel) in linear.enumerate_pixels() {
				picture.put(x, y, pixel.0);
			}
			Picture::Linear(picture)
		}
		DynamicImage::ImageRgb32F(linear) => {
			let mut picture = LinearImage::new(linear.width(), linear.height());
			for (x, y, pixel) in linear.enumerate_pixels() {
				let [r, g, b] = pixel.0;
				picture.put(x, y, [r, g, b, 1.0]);
			}
			Picture::Linear(picture)
		}
		image => Picture::Srgb8(image.into_rgba8()),
	})
}

/// Pixel size of the still at `path`, read from its header.
pub(crate) fn still_dimensions(path: &Path) -> Result<(u32, u32)> {
	if is_exr(path) {
		return crate::exr::dimensions(path);
	}
	image::image_dimensions(path).with_context(|| format!("reading image header of {}", path.display()))
}

/// Whether the still at `path` decodes as float pixels (OpenEXR, a float
/// TIFF or Radiance HDR), which is what Auto color and alpha go by. Reads
/// the file's header once for each version of the file.
pub fn decodes_as_float(path: &Path) -> bool {
	use std::collections::HashMap;
	use std::sync::{LazyLock, Mutex};
	type Seen = (Option<std::time::SystemTime>, u64);
	static SEEN: LazyLock<Mutex<HashMap<std::path::PathBuf, (Seen, bool)>>> = LazyLock::new(Default::default);

	if is_exr(path) {
		return true;
	}
	let Ok(metadata) = std::fs::metadata(path) else {
		return false;
	};
	let stamp = (metadata.modified().ok(), metadata.len());
	if let Some((seen, float)) = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(path)
		&& *seen == stamp
	{
		return *float;
	}
	let float = image::ImageReader::open(path)
		.and_then(|reader| reader.with_guessed_format())
		.ok()
		.and_then(|reader| reader.into_decoder().ok())
		.is_some_and(|decoder| {
			use image::ImageDecoder;
			matches!(
				decoder.color_type(),
				image::ColorType::Rgb32F | image::ColorType::Rgba32F
			)
		});
	SEEN.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner())
		.insert(path.to_path_buf(), (stamp, float));
	float
}

pub(crate) fn is_exr(path: &Path) -> bool {
	path.extension()
		.is_some_and(|extension| extension.eq_ignore_ascii_case("exr"))
}

/// Straight alpha → premultiplied alpha, in place.
pub(crate) fn premultiply(picture: &mut image::RgbaImage) {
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
	fn decodes_exr_as_linear_and_png_as_srgb() {
		let dir = std::env::temp_dir().join(format!("nade-media-decode-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();

		let exr = dir.join("bright.exr");
		image::Rgba32FImage::from_pixel(4, 2, image::Rgba([4.0, 0.25, 0.0, 1.0]))
			.save(&exr)
			.unwrap();
		let picture = decode_still(&exr, None).expect("exr decodes");
		assert!(matches!(picture, Picture::Linear(_)));
		assert_eq!(picture.dimensions(), (4, 2));
		// 1 を超える光もそのまま残る
		assert_eq!(picture.linear_pixel(0, 0), [4.0, 0.25, 0.0, 1.0]);

		let png = dir.join("half.png");
		image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 100, 0, 128]))
			.save(&png)
			.unwrap();
		let Picture::Srgb8(image) = decode_still(&png, None).unwrap() else {
			panic!("PNG stays 8-bit sRGB");
		};
		// 保存されたまま（乗算は読み込みの解釈で）
		assert_eq!(image.get_pixel(0, 0).0, [200, 100, 0, 128]);
		assert!(decode_still(&dir.join("missing.png"), None).is_err());
	}

	#[test]
	fn float_tiffs_count_as_float_footage() {
		let dir = std::env::temp_dir().join(format!("nade-media-float-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let tiff = dir.join("light.tif");
		image::Rgb32FImage::from_pixel(2, 2, image::Rgb([2.0, 0.5, 0.0]))
			.save(&tiff)
			.unwrap();
		assert!(matches!(decode_still(&tiff, None).unwrap(), Picture::Linear(_)));
		assert!(decodes_as_float(&tiff));
		let png = dir.join("plain.png");
		image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3]))
			.save(&png)
			.unwrap();
		assert!(!decodes_as_float(&png));
		assert!(decodes_as_float(Path::new("never.exr")));
	}
}
