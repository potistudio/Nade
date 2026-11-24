//! Text layers: `nade_typography` layout + glyph masks composited onto the canvas.

use image::RgbaImage;
use nade_typography::{
	EvaluatedText, FontCatalog, GlyphMask, Rect, TextDocument, WHITE, for_each_text_mask, layout_text,
};
use rayon::prelude::*;

use crate::compositor::{self, Paint};

/// Layout box of `evaluated` in layer px (+Y down, around the layer origin). Used by the UI
/// for selection gizmos and hit-testing; matches what [`draw_text`] lays out.
pub fn measure_text_document(evaluated: &EvaluatedText) -> Rect {
	layout_text(evaluated, FontCatalog::global()).layout_bounds
}

/// Unscaled layout box `[width, height]` of legacy text fields (block centered on the layer
/// position). `None` for empty text or a non-positive font size.
pub fn measure_text(font_path: &str, text: &str, font_size: f32, spacing: f32) -> Option<[f32; 2]> {
	if text.is_empty() || font_size <= 0.0 {
		return None;
	}
	let document = TextDocument::from_legacy(text, font_path, font_size, spacing, WHITE);
	Some(layout_text(&document.evaluate(0.0), FontCatalog::global()).size())
}

/// Draws a text layer; `paint.matrix` maps layer px to canvas px.
///
/// Every glyph mask is first composited (source-over, premultiplied) into a scratch buffer
/// covering just the text, which is then blended onto the canvas once with `paint.opacity` and
/// `paint.blend`. Overlapping glyphs and stroke / fill layers therefore never darken each other
/// when the layer is semi-transparent or uses a blend mode.
pub(crate) fn draw_text(image: &mut RgbaImage, evaluated: &EvaluatedText, paint: &Paint) {
	let opacity = paint.opacity.clamp(0.0, 1.0);
	if opacity <= 0.0 || evaluated.text.is_empty() {
		return;
	}
	let determinant = paint.matrix.determinant();
	if !determinant.is_finite() || determinant.abs() < 1e-12 {
		return;
	}
	let layout = layout_text(evaluated, FontCatalog::global());
	if layout.glyphs.is_empty() {
		return;
	}

	let (canvas_width, canvas_height) = image.dimensions();
	let canvas = [0, 0, canvas_width as i32, canvas_height as i32];
	let mut masks: Vec<(GlyphMask, [f32; 4])> = Vec::new();
	let mut region: Option<[i32; 4]> = None;
	for_each_text_mask(&layout, evaluated, &paint.matrix, |mask, color| {
		let Some(clipped) = intersect(mask_rect(mask), canvas) else {
			return;
		};
		region = Some(region.map_or(clipped, |region| union(region, clipped)));
		masks.push((mask.clone(), color));
	});
	let Some([x0, y0, x1, y1]) = region else {
		return;
	};

	let mut scratch = Scratch::new(x0, y0, x1, y1);
	for (mask, color) in &masks {
		scratch.composite(mask, *color);
	}
	scratch.blend_onto(image, opacity, paint.blend);
}

/// `[left, top, right, bottom)` canvas pixels of a mask.
fn mask_rect(mask: &GlyphMask) -> [i32; 4] {
	[
		mask.left,
		mask.top,
		mask.left + mask.width as i32,
		mask.top + mask.height as i32,
	]
}

fn intersect(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
	let rect = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
	(rect[0] < rect[2] && rect[1] < rect[3]).then_some(rect)
}

fn union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
	[a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Premultiplied RGBA (0..1) offscreen covering canvas pixels `[x0, x1) × [y0, y1)`.
struct Scratch {
	x0: i32,
	y0: i32,
	width: usize,
	height: usize,
	pixels: Vec<[f32; 4]>,
}

impl Scratch {
	fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
		let width = (x1 - x0) as usize;
		let height = (y1 - y0) as usize;
		Self {
			x0,
			y0,
			width,
			height,
			pixels: vec![[0.0; 4]; width * height],
		}
	}

	/// Source-over of straight `color` through `mask`.
	fn composite(&mut self, mask: &GlyphMask, color: [f32; 4]) {
		let alpha = color[3].clamp(0.0, 1.0);
		if alpha <= 0.0 {
			return;
		}
		let premultiplied = [
			color[0].clamp(0.0, 1.0) * alpha,
			color[1].clamp(0.0, 1.0) * alpha,
			color[2].clamp(0.0, 1.0) * alpha,
			alpha,
		];
		let bounds = [
			self.x0,
			self.y0,
			self.x0 + self.width as i32,
			self.y0 + self.height as i32,
		];
		let Some([x_start, y_start, x_end, y_end]) = intersect(mask_rect(mask), bounds) else {
			return;
		};
		for y in y_start..y_end {
			let mask_row = (y - mask.top) as usize * mask.width as usize;
			let row = (y - self.y0) as usize * self.width;
			for x in x_start..x_end {
				let coverage = mask.data[mask_row + (x - mask.left) as usize];
				if coverage == 0 {
					continue;
				}
				let coverage = f32::from(coverage) / 255.0;
				let pixel = &mut self.pixels[row + (x - self.x0) as usize];
				let keep = 1.0 - premultiplied[3] * coverage;
				for channel in 0..4 {
					pixel[channel] = premultiplied[channel] * coverage + pixel[channel] * keep;
				}
			}
		}
	}

	/// Blends the offscreen onto the canvas with the layer opacity and blend mode.
	fn blend_onto(&self, image: &mut RgbaImage, opacity: f32, blend: nade_core::BlendMode) {
		let stride = image.width() as usize * 4;
		let (x0, y0, width) = (self.x0 as usize, self.y0 as usize, self.width);
		let pixels: &mut [u8] = image;
		pixels
			.par_chunks_mut(stride)
			.skip(y0)
			.take(self.height)
			.zip(self.pixels.par_chunks(width))
			.for_each(|(row, source)| {
				for (x, color) in source.iter().enumerate() {
					if color[3] <= 0.0 {
						continue;
					}
					let offset = (x0 + x) * 4;
					compositor::composite(&mut row[offset..offset + 4], color.map(|c| c * opacity), blend);
				}
			});
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::scene::{LayerKind, Scene, SceneLayer};
	use nade_core::{Affine, BlendMode, NodeId};
	use nade_domain::{Composition, InstanceContent};
	use nade_typography::{BlockAlign, WritingMode};

	/// Bounding box `[min_x, min_y, max_x, max_y]` of pixels brighter than the background.
	fn lit_bounds(image: &RgbaImage) -> Option<[u32; 4]> {
		let mut bounds: Option<[u32; 4]> = None;
		for (x, y, pixel) in image.enumerate_pixels() {
			if pixel[0] > 128 {
				bounds = Some(bounds.map_or([x, y, x, y], |[a, b, c, d]| [a.min(x), b.min(y), c.max(x), d.max(y)]));
			}
		}
		bounds
	}

	fn text_scene(document: nade_typography::TextDocument, opacity: f32) -> Scene {
		let mut composition = Composition::new(nade_core::CompositionId::new(0), "Text", 240, 240, 30.0);
		composition.set_background([0.0, 0.0, 0.0, 1.0]);
		let layer = composition.add_instance_named(NodeId::new(0), "Text");
		layer.set_content(InstanceContent::from_text_document(document));
		layer.transform.opacity = opacity;
		Scene::from_composition(&composition, 0.0, 1.0, |_| true, &())
	}

	#[test]
	fn vertical_text_renders_top_to_bottom_through_the_scene() {
		let mut document = nade_typography::TextDocument::new("縦書きAB");
		document.default_style.font_size = 32.0;
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.block_alignment = BlockAlign::Center;
		let scene = text_scene(document, 1.0);
		let LayerKind::Text(evaluated) = &scene.layers[0].kind else {
			panic!("expected a text layer");
		};
		let bounds = measure_text_document(evaluated);
		assert!(
			bounds.height() > bounds.width() * 2.0,
			"vertical layout box: {bounds:?}"
		);

		let image = crate::render_scene(&scene);
		let [min_x, min_y, max_x, max_y] = lit_bounds(&image).expect("text pixels");
		let (width, height) = (max_x - min_x + 1, max_y - min_y + 1);
		assert!(height > width * 2, "ink runs downward: {width}x{height}");
		// Inline starts at the layer origin (comp center) and runs down; the column is centered.
		assert!((min_y as f32 - 120.0).abs() < 8.0, "top {min_y}");
		assert!(min_x < 120 && max_x > 120, "column {min_x}..{max_x}");
	}

	#[test]
	fn semi_transparent_text_composites_once() {
		// Negative tracking overlaps the glyphs; the overlap must not get denser than one glyph.
		let mut document = nade_typography::TextDocument::new("OO");
		document.default_style.font_size = 96.0;
		document.default_style.tracking = -400.0;
		let solo = crate::render_scene(&text_scene(nade_typography::TextDocument::new("O"), 0.5));
		let peak = |image: &RgbaImage| image.pixels().map(|pixel| pixel[0]).max().unwrap_or(0);
		let overlapped = crate::render_scene(&text_scene(document, 0.5));
		assert!(peak(&solo) <= 129, "half opacity, got {}", peak(&solo));
		assert!(
			peak(&overlapped) <= 129,
			"overlap double-composited: {}",
			peak(&overlapped)
		);
	}

	#[test]
	fn blend_mode_applies_to_text() {
		let mut scene = text_scene(nade_typography::TextDocument::new("I"), 1.0);
		scene.background = [0.5, 0.5, 0.5, 1.0];
		scene.layers[0].blend = BlendMode::Multiply;
		let image = crate::render_scene(&scene);
		// White multiplied over grey stays grey.
		assert!(image.pixels().all(|pixel| pixel[0] <= 129), "multiply cannot brighten");
	}

	#[test]
	fn offscreen_text_is_skipped() {
		let layer = SceneLayer::new(
			Affine::translate(-10_000.0, -10_000.0),
			1.0,
			BlendMode::Normal,
			LayerKind::Text(Box::new(nade_typography::TextDocument::new("Far").evaluate(0.0))),
		);
		let scene = Scene {
			width: 32,
			height: 32,
			background: [0.0, 0.0, 0.0, 1.0],
			layers: vec![layer],
		};
		let image = crate::render_scene(&scene);
		assert!(image.pixels().all(|pixel| pixel.0 == [0, 0, 0, 255]));
	}
}
