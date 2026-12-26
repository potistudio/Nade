//! What drawing a scene is made of. The compositor walks a scene the same
//! way on the CPU ([`CpuBackend`]) and on the GPU ([`crate::gpu`]).

use nade_core::BlendMode;
use nade_core::color::srgb_premultiplied_to_linear;
use nade_effect_model::EvaluatedEffect;
use nade_effects::{EffectContext, Surface};
use nade_media::Picture;
use nade_text_render::TextLayer;
use rayon::prelude::*;
use std::sync::Arc;

use crate::compositor::{self, Paint};

pub(crate) trait Backend {
	/// Premultiplied scene-linear pixels, light past 1 included.
	type Surface;

	/// Surface filled with one premultiplied linear color.
	fn surface(&mut self, width: usize, height: usize, fill: [f32; 4]) -> Self::Surface;

	/// Takes back a surface that is no longer needed.
	fn recycle(&mut self, surface: Self::Surface);

	/// Width and height.
	fn size(surface: &Self::Surface) -> [usize; 2];

	/// Rectangle of a straight sRGB color, `size` layer pixels large.
	fn draw_solid(&mut self, canvas: &mut Self::Surface, size: [f32; 2], color: [f32; 4], paint: &Paint);

	/// Footage stretched over `size` layer pixels.
	fn draw_picture(&mut self, canvas: &mut Self::Surface, picture: &Arc<Picture>, size: [f32; 2], paint: &Paint);

	/// Another surface stretched over `size` layer pixels.
	fn draw_surface(&mut self, canvas: &mut Self::Surface, surface: &Self::Surface, size: [f32; 2], paint: &Paint);

	/// Rendered text, in its place on the canvas.
	fn draw_text(&mut self, canvas: &mut Self::Surface, text: &TextLayer, opacity: f32, blend: BlendMode);

	/// Blends a surface of the canvas' size, pixel for pixel.
	fn composite(&mut self, canvas: &mut Self::Surface, surface: &Self::Surface, opacity: f32, blend: BlendMode);

	/// Runs `effects` on the surface, in order.
	fn apply_effects(&mut self, surface: &mut Self::Surface, effects: &[EvaluatedEffect], ctx: &EffectContext);
}

/// Draws on the rayon pool.
#[derive(Default)]
pub(crate) struct CpuBackend;

impl Backend for CpuBackend {
	type Surface = Surface;

	fn surface(&mut self, width: usize, height: usize, fill: [f32; 4]) -> Surface {
		compositor::filled_surface(width, height, fill)
	}

	fn recycle(&mut self, _surface: Surface) {}

	fn size(surface: &Surface) -> [usize; 2] {
		[surface.width, surface.height]
	}

	fn draw_solid(&mut self, canvas: &mut Surface, size: [f32; 2], color: [f32; 4], paint: &Paint) {
		compositor::draw_solid(canvas, paint, size, color);
	}

	fn draw_picture(&mut self, canvas: &mut Surface, picture: &Arc<Picture>, size: [f32; 2], paint: &Paint) {
		compositor::draw_picture(canvas, picture, size, paint);
	}

	fn draw_surface(&mut self, canvas: &mut Surface, surface: &Surface, size: [f32; 2], paint: &Paint) {
		let texels = (surface.width as u32, surface.height as u32);
		compositor::draw_texels(canvas, texels, size, paint, |x, y| surface.get(x as usize, y as usize));
	}

	fn draw_text(&mut self, canvas: &mut Surface, text: &TextLayer, opacity: f32, blend: BlendMode) {
		if text.left < 0 || text.top < 0 || text.width == 0 {
			return;
		}
		let opacity = opacity.clamp(0.0, 1.0);
		let (x0, y0, width) = (text.left as usize, text.top as usize, text.width as usize);
		canvas
			.pixels
			.par_chunks_mut(canvas.width.max(1))
			.skip(y0)
			.take(text.height as usize)
			.zip(text.pixels.par_chunks(width))
			.for_each(|(row, source)| {
				for (x, color) in source.iter().enumerate() {
					if color[3] <= 0.0 {
						continue;
					}
					// 文字は選んだ色のまま sRGB で描かれているので、合成のリニアに直す
					let color = srgb_premultiplied_to_linear(*color);
					compositor::composite(&mut row[x0 + x], color.map(|c| c * opacity), blend);
				}
			});
	}

	fn composite(&mut self, canvas: &mut Surface, surface: &Surface, opacity: f32, blend: BlendMode) {
		compositor::composite_surface(canvas, surface, opacity, blend);
	}

	fn apply_effects(&mut self, surface: &mut Surface, effects: &[EvaluatedEffect], ctx: &EffectContext) {
		nade_effects::apply_stack(surface, effects, ctx);
	}
}
