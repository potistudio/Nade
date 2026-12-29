//! `sbix` and `CBDT` glyphs: the largest embedded bitmap, resampled to the drawn size.

use nade_core::Affine;
use nade_typography::{LaidOutGlyph, Rect};
use skrifa::bitmap::{BitmapData, BitmapFormat, BitmapStrikes, Origin};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId};

use super::map_rect;

/// Largest accepted bitmap side, px.
const MAX_SIDE: u32 = 4096;
/// Samples averaged per pixel along a direction shrunk more than the other one.
const MAX_SAMPLES: usize = 16;

#[derive(Debug)]
pub(crate) struct BitmapSource {
	/// The bitmap and its halved copies, down to about one pixel.
	levels: Vec<Level>,
	/// Bitmap px → em units (+Y down).
	placement: Affine,
	bounds: Rect,
}

/// Premultiplied sRGB, row major.
#[derive(Debug)]
struct Level {
	width: usize,
	height: usize,
	pixels: Vec<[u8; 4]>,
}

impl BitmapSource {
	pub fn load(glyph: &LaidOutGlyph, font: &FontRef<'_>, format: BitmapFormat) -> Option<Self> {
		let id = GlyphId::new(glyph.glyph_id);
		let bitmap = BitmapStrikes::with_format(font, format)?
			.iter()
			.filter_map(|strike| strike.get(id))
			.max_by(|a, b| a.ppem_y.total_cmp(&b.ppem_y))?;
		if !(bitmap.ppem_x > 0.0 && bitmap.ppem_y > 0.0) {
			return None;
		}
		let level = match &bitmap.data {
			BitmapData::Png(data) => decode_png(data)?,
			BitmapData::Bgra(data) => {
				let size = checked_size(bitmap.width, bitmap.height)?;
				Level {
					width: bitmap.width as usize,
					height: bitmap.height as usize,
					pixels: data
						.get(..size * 4)?
						.as_chunks::<4>()
						.0
						.iter()
						.map(|[b, g, r, a]| [*r, *g, *b, *a])
						.collect(),
				}
			}
			// Grey bitmaps have no colors of their own.
			BitmapData::Mask(_) => return None,
		};
		let upem = f32::from(font.head().ok()?.units_per_em().max(1));
		let (scale_x, scale_y) = (1.0 / bitmap.ppem_x, 1.0 / bitmap.ppem_y);
		let left = bitmap.bearing_x / upem + bitmap.inner_bearing_x * scale_x;
		// Bearings are +Y up, to the top or bottom edge of the bitmap.
		let edge = -(bitmap.bearing_y / upem + bitmap.inner_bearing_y * scale_y);
		let top = match bitmap.placement_origin {
			Origin::TopLeft => edge,
			Origin::BottomLeft => edge - level.height as f32 * scale_y,
		};
		let placement = Affine::translate(left, top).then_apply(Affine::scale(scale_x, scale_y));
		let bounds = map_rect(
			&Rect::new(0.0, 0.0, level.width as f32, level.height as f32),
			&placement,
		)?;
		let mut levels = vec![level];
		while let Some(half) = levels.last().and_then(Level::halved) {
			levels.push(half);
		}
		Some(Self {
			levels,
			placement,
			bounds,
		})
	}

	pub fn bounds(&self) -> Rect {
		self.bounds
	}

	pub fn bytes(&self) -> usize {
		self.levels.iter().map(|level| level.pixels.len() * 4).sum()
	}

	/// Draws the pixels `region` through `matrix` (em → px).
	pub fn draw(&self, matrix: &Affine, region: [i32; 4]) -> Option<Vec<[u8; 4]>> {
		let to_bitmap = matrix.then_apply(self.placement).inverse()?;
		// The smallest copy that still has a pixel for every drawn one.
		// Squeezed in one direction only, the other one keeps its detail: the copy follows the
		// smaller step, and the larger one is averaged over several samples.
		let steps = [
			to_bitmap.a.hypot(to_bitmap.b).max(1.0),
			to_bitmap.c.hypot(to_bitmap.d).max(1.0),
		];
		let step = steps[0].min(steps[1]).max(steps[0].max(steps[1]) / MAX_SAMPLES as f32);
		let index = (step.log2().floor() as usize).min(self.levels.len() - 1);
		let samples = steps.map(|step| ((step / (1_u64 << index) as f32) as usize).clamp(1, MAX_SAMPLES * 2));
		let level = &self.levels[index];
		let base = &self.levels[0];
		let shrink = [
			level.width as f32 / base.width as f32,
			level.height as f32 / base.height as f32,
		];
		let mut pixels = Vec::with_capacity((region[2] - region[0]) as usize * (region[3] - region[1]) as usize);
		for y in region[1]..region[3] {
			for x in region[0]..region[2] {
				let mut sum = [0.0_f32; 4];
				for row in 0..samples[1] {
					for column in 0..samples[0] {
						let [u, v] = to_bitmap.apply([
							x as f32 + (column as f32 + 0.5) / samples[0] as f32,
							y as f32 + (row as f32 + 0.5) / samples[1] as f32,
						]);
						let sample = level.sample(u * shrink[0], v * shrink[1]);
						for (sum, value) in sum.iter_mut().zip(sample) {
							*sum += value;
						}
					}
				}
				let count = (samples[0] * samples[1]) as f32;
				pixels.push(sum.map(|value| (value / count).round() as u8));
			}
		}
		Some(pixels)
	}
}

impl Level {
	/// Half the size, averaging 2 × 2 px. `None` at one pixel.
	fn halved(&self) -> Option<Self> {
		if self.width <= 1 && self.height <= 1 {
			return None;
		}
		let (width, height) = (self.width.div_ceil(2), self.height.div_ceil(2));
		let mut pixels = Vec::with_capacity(width * height);
		for y in 0..height {
			for x in 0..width {
				let mut sum = [0_u32; 4];
				for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
					// An odd last row or column averages with itself.
					let column = (x * 2 + dx).min(self.width - 1);
					let row = (y * 2 + dy).min(self.height - 1);
					let pixel = self.pixels[row * self.width + column];
					for (sum, value) in sum.iter_mut().zip(pixel) {
						*sum += u32::from(value);
					}
				}
				pixels.push(sum.map(|value| ((value + 2) / 4) as u8));
			}
		}
		Some(Self { width, height, pixels })
	}

	/// Bilinear sample at `(u, v)` px; transparent outside.
	fn sample(&self, u: f32, v: f32) -> [f32; 4] {
		let (u, v) = (u - 0.5, v - 0.5);
		if !(u > -1.0 && v > -1.0 && u < self.width as f32 && v < self.height as f32) {
			return [0.0; 4];
		}
		let (left, top) = (u.floor(), v.floor());
		let (fx, fy) = (u - left, v - top);
		let mut sum = [0.0_f32; 4];
		for (dx, dy, weight) in [
			(0, 0, (1.0 - fx) * (1.0 - fy)),
			(1, 0, fx * (1.0 - fy)),
			(0, 1, (1.0 - fx) * fy),
			(1, 1, fx * fy),
		] {
			let (x, y) = (left as i32 + dx, top as i32 + dy);
			if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
				continue;
			}
			let pixel = self.pixels[y as usize * self.width + x as usize];
			for (sum, value) in sum.iter_mut().zip(pixel) {
				*sum += f32::from(value) * weight;
			}
		}
		sum
	}
}

/// Pixels of a `width × height` bitmap within [`MAX_SIDE`].
fn checked_size(width: u32, height: u32) -> Option<usize> {
	((1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height)).then(|| width as usize * height as usize)
}

fn decode_png(data: &[u8]) -> Option<Level> {
	let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
	decoder.set_transformations(png::Transformations::normalize_to_color8());
	let mut reader = decoder.read_info().ok()?;
	let (width, height) = reader.info().size();
	let size = checked_size(width, height)?;
	let mut buffer = vec![0; reader.output_buffer_size()?];
	let info = reader.next_frame(&mut buffer).ok()?;
	let channels = info.color_type.samples();
	let pixels: Vec<[u8; 4]> = buffer
		.chunks_exact(channels)
		.take(size)
		.map(|pixel| {
			let [r, g, b, a] = match *pixel {
				[grey] => [grey, grey, grey, 255],
				[grey, alpha] => [grey, grey, grey, alpha],
				[r, g, b] => [r, g, b, 255],
				[r, g, b, a, ..] => [r, g, b, a],
				[] => [0; 4],
			};
			let premultiply = |value: u8| ((u32::from(value) * u32::from(a) + 127) / 255) as u8;
			[premultiply(r), premultiply(g), premultiply(b), a]
		})
		.collect();
	(pixels.len() == size).then_some(Level {
		width: width as usize,
		height: height as usize,
		pixels,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Rows of alternating red and blue, squeezed to a quarter of their width: still red and blue.
	#[test]
	fn squeezing_one_direction_keeps_the_other_sharp() {
		const SIZE: usize = 16;
		let level = Level {
			width: SIZE,
			height: SIZE,
			pixels: (0..SIZE * SIZE)
				.map(|index| {
					if (index / SIZE).is_multiple_of(2) {
						[255, 0, 0, 255]
					} else {
						[0, 0, 255, 255]
					}
				})
				.collect(),
		};
		let mut levels = vec![level];
		while let Some(half) = levels.last().and_then(Level::halved) {
			levels.push(half);
		}
		let source = BitmapSource {
			levels,
			placement: Affine::IDENTITY,
			bounds: Rect::new(0.0, 0.0, SIZE as f32, SIZE as f32),
		};
		let squeezed = source.draw(&Affine::scale(0.25, 1.0), [0, 0, 4, 16]).unwrap();
		assert_eq!(squeezed[4 * 4 + 1], [255, 0, 0, 255]);
		assert_eq!(squeezed[4 * 5 + 1], [0, 0, 255, 255]);
		// Shrunk evenly, they mix.
		let small = source.draw(&Affine::scale(0.25, 0.25), [0, 0, 4, 4]).unwrap();
		assert_eq!(small[5], [128, 0, 128, 255]);
	}
}
