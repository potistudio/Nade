//! Decoded pictures: 8-bit sRGB footage, or scene-linear float renders.

use half::f16;
use image::RgbaImage;
use rayon::prelude::*;

use crate::YuvPicture;

/// A decoded still or frame.
///
/// Premultiplied once read (see [`crate::MediaCache`]); straight when the
/// file stores it so and it was only decoded ([`crate::decode_still`]).
/// 8-bit footage (PNG, JPEG, video) stays as sRGB encoded bytes, the size it
/// was decoded at. Float images (OpenEXR) keep their scene-linear light,
/// values past 1 included, as half floats.
#[derive(Debug, Clone, PartialEq)]
pub enum Picture {
	/// Premultiplied sRGB encoded bytes.
	Srgb8(RgbaImage),
	/// Premultiplied scene-linear light.
	Linear(LinearImage),
	/// A video frame still in the YUV it was decoded to.
	Yuv(YuvPicture),
}

impl Picture {
	pub fn width(&self) -> u32 {
		self.dimensions().0
	}

	pub fn height(&self) -> u32 {
		self.dimensions().1
	}

	pub fn dimensions(&self) -> (u32, u32) {
		match self {
			Self::Srgb8(image) => image.dimensions(),
			Self::Linear(image) => (image.width, image.height),
			Self::Yuv(frame) => (frame.width(), frame.height()),
		}
	}

	/// Memory the pixels take.
	pub fn byte_size(&self) -> usize {
		match self {
			Self::Srgb8(image) => image.as_raw().len(),
			Self::Linear(image) => std::mem::size_of_val(image.pixels.as_slice()),
			Self::Yuv(frame) => frame.bytes().len(),
		}
	}

	/// Premultiplied linear light of one pixel (slow; for tests and tools).
	pub fn linear_pixel(&self, x: u32, y: u32) -> [f32; 4] {
		match self {
			Self::Srgb8(image) => nade_core::color::srgb8_premultiplied_to_linear(
				nade_core::color::srgb8_to_linear_table(),
				image.get_pixel(x, y).0,
			),
			Self::Linear(image) => image.texel(x, y),
			Self::Yuv(frame) => frame.rgb().linear_pixel(x, y),
		}
	}

	/// The next mip level: halved in both directions.
	/// Each pixel is the average light of the block it covers (the blocks
	/// take every row and column in, an odd last one too); 8-bit footage is
	/// averaged in linear light, not in its sRGB codes.
	pub(crate) fn half_size(&self) -> Self {
		match self {
			Self::Srgb8(image) => {
				let table = nade_core::color::srgb8_to_linear_table();
				let (width, height, light) = halve(image.width(), image.height(), |x, y| {
					nade_core::color::srgb8_premultiplied_to_linear(table, image.get_pixel(x, y).0)
				});
				let bytes = light
					.into_iter()
					.flat_map(nade_core::color::linear_premultiplied_to_srgb8)
					.collect();
				Self::Srgb8(RgbaImage::from_raw(width, height, bytes).expect("one pixel per block"))
			}
			Self::Linear(image) => Self::Linear(image.half_size()),
			Self::Yuv(frame) => frame.rgb().half_size(),
		}
	}
}

/// The next mip level of a `width` × `height` picture whose light is
/// `texel`: its size and row-major pixels, each the average of the block of
/// the source it covers.
fn halve(width: u32, height: u32, texel: impl Fn(u32, u32) -> [f32; 4] + Sync) -> (u32, u32, Vec<[f32; 4]>) {
	let (half_width, half_height) = ((width / 2).max(1), (height / 2).max(1));
	let span = |index: u32, count: u32, size: u32| {
		let (from, to) = (index * size / count, (index + 1) * size / count);
		from..to.max(from + 1)
	};
	let pixels = (0..half_width as usize * half_height as usize)
		.into_par_iter()
		.map(|index| {
			let (x, y) = (index as u32 % half_width, index as u32 / half_width);
			let (columns, rows) = (span(x, half_width, width), span(y, half_height, height));
			let count = (columns.len() * rows.len()) as f32;
			let mut sum = [0.0f32; 4];
			for sy in rows {
				for sx in columns.clone() {
					let value = texel(sx, sy);
					for channel in 0..4 {
						sum[channel] += value[channel];
					}
				}
			}
			sum.map(|value| value / count)
		})
		.collect();
	(half_width, half_height, pixels)
}

/// Premultiplied scene-linear RGBA in half floats.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearImage {
	width: u32,
	height: u32,
	/// Row-major pixels.
	pixels: Vec<[f16; 4]>,
}

impl LinearImage {
	/// Fully transparent image.
	pub fn new(width: u32, height: u32) -> Self {
		Self {
			width,
			height,
			pixels: vec![[f16::ZERO; 4]; width as usize * height as usize],
		}
	}

	/// Image of one color.
	pub fn from_pixel(width: u32, height: u32, pixel: [f32; 4]) -> Self {
		Self {
			width,
			height,
			pixels: vec![to_half(pixel); width as usize * height as usize],
		}
	}

	/// Image of row-major premultiplied linear pixels, worked out in parallel.
	pub(crate) fn from_pixels(width: u32, height: u32, pixels: impl IndexedParallelIterator<Item = [f32; 4]>) -> Self {
		debug_assert_eq!(pixels.len(), width as usize * height as usize);
		Self {
			width,
			height,
			pixels: pixels.map(to_half).collect(),
		}
	}

	pub fn width(&self) -> u32 {
		self.width
	}

	pub fn height(&self) -> u32 {
		self.height
	}

	/// Row-major pixels.
	pub fn pixels(&self) -> &[[f16; 4]] {
		&self.pixels
	}

	pub(crate) fn pixels_mut(&mut self) -> &mut [[f16; 4]] {
		&mut self.pixels
	}

	/// Sets one pixel. Light beyond half float range is held at its limit
	/// and NaN becomes 0 (renders hold huge depth for the sky, for one).
	#[inline]
	pub fn put(&mut self, x: u32, y: u32, pixel: [f32; 4]) {
		self.pixels[y as usize * self.width as usize + x as usize] = to_half(pixel);
	}

	#[inline]
	pub fn texel(&self, x: u32, y: u32) -> [f32; 4] {
		self.pixels[y as usize * self.width as usize + x as usize].map(f16::to_f32)
	}

	/// Box filtered half-size image (premultiplied, so edges stay clean).
	fn half_size(&self) -> Self {
		let (width, height, pixels) = halve(self.width, self.height, |x, y| self.texel(x, y));
		Self::from_pixels(width, height, pixels.into_par_iter())
	}
}

#[inline]
fn to_half(pixel: [f32; 4]) -> [f16; 4] {
	pixel.map(|value| {
		if value.is_nan() {
			f16::ZERO
		} else {
			f16::from_f32(value.clamp(f16::MIN.to_f32(), f16::MAX.to_f32()))
		}
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn mips_average_light_and_keep_odd_edges() {
		// 白黒の市松は、sRGB の符号の平均 (128) ではなく光の平均 (0.5 → 188) になる
		let checker = RgbaImage::from_fn(2, 2, |x, y| {
			let value = if (x + y) % 2 == 0 { 255 } else { 0 };
			image::Rgba([value, value, value, 255])
		});
		let Picture::Srgb8(mip) = Picture::Srgb8(checker).half_size() else {
			panic!("8-bit stays 8-bit");
		};
		assert_eq!(mip.get_pixel(0, 0).0, [188, 188, 188, 255]);

		// 奇数の幅でも最後の列が落ちない
		let mut image = LinearImage::new(3, 1);
		for (x, value) in [1.0, 1.0, 4.0].into_iter().enumerate() {
			image.put(x as u32, 0, [value, 0.0, 0.0, 1.0]);
		}
		let mip = Picture::Linear(image).half_size();
		assert_eq!(mip.dimensions(), (1, 1));
		assert_eq!(mip.linear_pixel(0, 0), [2.0, 0.0, 0.0, 1.0]);
	}

	#[test]
	fn linear_pictures_keep_light_past_one() {
		let mut image = LinearImage::new(2, 2);
		image.put(0, 0, [4.0, 0.5, -1.0, 1.0]);
		image.put(1, 0, [1e10, f32::NAN, 0.0, 1.0]);
		assert_eq!(image.texel(0, 0), [4.0, 0.5, -1.0, 1.0]);
		assert_eq!(image.texel(1, 0), [65504.0, 0.0, 0.0, 1.0]);

		let picture = Picture::Linear(image);
		assert_eq!(picture.byte_size(), 2 * 2 * 8);
		let mip = picture.half_size();
		assert_eq!(mip.dimensions(), (1, 1));
		assert_eq!(mip.linear_pixel(0, 0)[3], 0.5);
	}

	#[test]
	fn srgb_pictures_read_as_linear_light() {
		let picture = Picture::Srgb8(RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255])));
		assert_eq!(picture.linear_pixel(0, 0), [1.0, 0.0, 0.0, 1.0]);
		assert_eq!(picture.byte_size(), 4);
	}
}
