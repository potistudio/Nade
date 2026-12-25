//! Decoded pictures: 8-bit sRGB footage, or scene-linear float renders.

use half::f16;
use image::RgbaImage;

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
		}
	}

	/// Memory the pixels take.
	pub fn byte_size(&self) -> usize {
		match self {
			Self::Srgb8(image) => image.as_raw().len(),
			Self::Linear(image) => std::mem::size_of_val(image.pixels.as_slice()),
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
		}
	}

	/// The next mip level: halved in both directions.
	pub(crate) fn half_size(&self) -> Self {
		match self {
			Self::Srgb8(image) => {
				let (width, height) = ((image.width() / 2).max(1), (image.height() / 2).max(1));
				Self::Srgb8(image::imageops::resize(image, width, height, image::imageops::Triangle))
			}
			Self::Linear(image) => Self::Linear(image.half_size()),
		}
	}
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

	/// Image of row-major premultiplied linear pixels.
	pub(crate) fn from_pixels(width: u32, height: u32, pixels: Vec<[f32; 4]>) -> Self {
		debug_assert_eq!(pixels.len(), width as usize * height as usize);
		Self {
			width,
			height,
			pixels: pixels.into_iter().map(to_half).collect(),
		}
	}

	pub fn width(&self) -> u32 {
		self.width
	}

	pub fn height(&self) -> u32 {
		self.height
	}

	/// Row-major pixels.
	pub(crate) fn pixels(&self) -> &[[f16; 4]] {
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
		let (width, height) = ((self.width / 2).max(1), (self.height / 2).max(1));
		let mut out = Self::new(width, height);
		let (max_x, max_y) = (self.width - 1, self.height - 1);
		for y in 0..height {
			for x in 0..width {
				let (sx, sy) = (x * 2, y * 2);
				let mut sum = [0.0f32; 4];
				for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
					let texel = self.texel((sx + dx).min(max_x), (sy + dy).min(max_y));
					for channel in 0..4 {
						sum[channel] += texel[channel];
					}
				}
				out.put(x, y, sum.map(|value| value / 4.0));
			}
		}
		out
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
