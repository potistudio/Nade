//! Text layers: `nade_typography` layout + `nade_text_render` layered offscreen rendering,
//! composited onto the canvas.

use image::RgbaImage;
use nade_core::BlendMode;
use nade_effects::{EffectContext, Surface};
use nade_text_render::{GlyphMaskCache, TextLayer, render_text_coverage, render_text_layer_cached};
use nade_typography::{EvaluatedText, FontCatalog, Rect, TextDocument, TextLayoutCache, TextPaintList, WHITE};
use rayon::prelude::*;

use crate::compositor::{self, Paint};

/// Layout box of `evaluated` in layer px (+Y down, around the layer origin). Used by the UI
/// for selection gizmos and hit-testing; matches what [`draw_text`] lays out. Text animators
/// move the drawn glyphs, never this box: gizmos stay put while the text animates.
///
/// Layouts come from [`TextLayoutCache::global`], so UI redraws never re-shape unchanged text.
pub fn measure_text_document(evaluated: &EvaluatedText) -> Rect {
	TextLayoutCache::global()
		.get_or_layout(evaluated, FontCatalog::global())
		.layout_bounds
}

/// Unscaled layout box `[width, height]` of legacy text fields (block centered on the layer
/// position). `None` for empty text or a non-positive font size.
pub fn measure_text(font_path: &str, text: &str, font_size: f32, spacing: f32) -> Option<[f32; 2]> {
	if text.is_empty() || font_size <= 0.0 {
		return None;
	}
	let document = TextDocument::from_legacy(text, font_path, font_size, spacing, WHITE);
	Some(
		TextLayoutCache::global()
			.get_or_layout(&document.evaluate(0.0), FontCatalog::global())
			.size(),
	)
}

/// Draws a text layer; `paint.matrix` maps layer px to canvas px.
///
/// The text is drawn as its [`TextPaintList`]. A text that is one plain node (no span or
/// glyph effects) takes the fast path: [`nade_text_render::render_text_layer`] paints the
/// background box, strokes, fill and decorations into one tight premultiplied offscreen
/// covering just the visible part of the text, which is then blended onto the canvas once with
/// `paint.opacity` and `paint.blend`. Overlapping glyphs, strokes and boxes therefore never
/// darken each other when the layer is semi-transparent or uses a blend mode.
///
/// Otherwise every node's coverage is rendered on its own, run through the node's effects
/// (`effect_scale` and `time` as for layer effects) and composited into a canvas sized group,
/// which is then blended onto the canvas like the fast path's offscreen.
///
/// The layout comes from `layouts` and glyph outlines / masks from `masks`, so a layer that
/// only moves, fades or changes its appearance is neither re-shaped nor re-rasterized.
pub(crate) fn draw_text(
	image: &mut RgbaImage,
	evaluated: &EvaluatedText,
	paint: &Paint,
	layouts: &TextLayoutCache,
	masks: &GlyphMaskCache,
	effect_scale: f32,
	time: f32,
) {
	let opacity = paint.opacity.clamp(0.0, 1.0);
	if opacity <= 0.0 {
		return;
	}
	let determinant = paint.matrix.determinant();
	if !determinant.is_finite() || determinant.abs() < 1e-12 {
		return;
	}
	let layout = layouts.get_or_layout(evaluated, FontCatalog::global());
	let canvas = [image.width(), image.height()];
	let list = TextPaintList::new(&layout, evaluated);
	if list.is_single_plain() {
		let Some(layer) = render_text_layer_cached(&layout, evaluated, &paint.matrix, canvas, Some(masks)) else {
			return;
		};
		blend_onto(image, &layer, opacity, paint.blend);
		return;
	}
	let ctx = EffectContext {
		scale: effect_scale,
		time,
		width: canvas[0] as usize,
		height: canvas[1] as usize,
	};
	let mut group = Surface::new(ctx.width, ctx.height);
	for node in &list.nodes {
		let matrix = paint.matrix.then_apply(node.transform);
		let Some(layer) = render_text_coverage(&layout, evaluated, &node.coverage, &matrix, canvas, Some(masks)) else {
			continue;
		};
		if node.effects.is_empty() {
			blend_layer(&mut group, &layer, node.opacity, node.blend);
			continue;
		}
		let mut surface = Surface::new(ctx.width, ctx.height);
		place(&mut surface, &layer);
		nade_effects::apply_stack(&mut surface, &node.effects, &ctx);
		blend_surface(&mut group, &surface, node.opacity, node.blend);
	}
	compositor::composite_surface(image, &group, paint);
}

/// Copies the offscreen into its place on a canvas sized surface.
fn place(surface: &mut Surface, layer: &TextLayer) {
	let width = surface.width;
	surface
		.pixels
		.par_chunks_mut(width.max(1))
		.enumerate()
		.for_each(|(y, row)| {
			for (x, pixel) in row.iter_mut().enumerate() {
				*pixel = layer.pixel(x as i32, y as i32);
			}
		});
}

/// Blends a node's offscreen into the group.
fn blend_layer(group: &mut Surface, layer: &TextLayer, opacity: f32, blend: BlendMode) {
	let opacity = opacity.clamp(0.0, 1.0);
	let width = group.width;
	group
		.pixels
		.par_chunks_mut(width.max(1))
		.enumerate()
		.for_each(|(y, row)| {
			for (x, pixel) in row.iter_mut().enumerate() {
				blend_pixel(pixel, layer.pixel(x as i32, y as i32).map(|c| c * opacity), blend);
			}
		});
}

/// Blends a node's (effected) surface into the group.
fn blend_surface(group: &mut Surface, surface: &Surface, opacity: f32, blend: BlendMode) {
	let opacity = opacity.clamp(0.0, 1.0);
	group
		.pixels
		.par_iter_mut()
		.zip(surface.pixels.par_iter())
		.for_each(|(pixel, source)| {
			let alpha = source[3].clamp(0.0, 1.0);
			let source = [
				source[0].clamp(0.0, alpha),
				source[1].clamp(0.0, alpha),
				source[2].clamp(0.0, alpha),
				alpha,
			];
			blend_pixel(pixel, source.map(|c| c * opacity), blend);
		});
}

/// [`compositor::composite`] on premultiplied float pixels.
fn blend_pixel(pixel: &mut [f32; 4], source: [f32; 4], blend: BlendMode) {
	let sa = source[3].clamp(0.0, 1.0);
	if sa <= 0.0 {
		return;
	}
	let ba = pixel[3];
	let keep = 1.0 - sa;
	for channel in 0..3 {
		let (cs, cb) = (source[channel], pixel[channel]);
		pixel[channel] = match blend {
			BlendMode::Normal => cs + cb * keep,
			mode => {
				let straight_b = if ba > 0.0 { (cb / ba).min(1.0) } else { 0.0 };
				let straight_s = (cs / sa).min(1.0);
				cs * (1.0 - ba) + cb * keep + sa * ba * mode.channel(straight_b, straight_s)
			}
		};
	}
	pixel[3] = sa + ba * keep;
}

/// Blends the offscreen onto the canvas with the layer opacity and blend mode.
fn blend_onto(image: &mut RgbaImage, layer: &TextLayer, opacity: f32, blend: BlendMode) {
	if layer.left < 0 || layer.top < 0 || layer.width == 0 {
		return;
	}
	let stride = image.width() as usize * 4;
	let (x0, y0, width) = (layer.left as usize, layer.top as usize, layer.width as usize);
	let pixels: &mut [u8] = image;
	pixels
		.par_chunks_mut(stride)
		.skip(y0)
		.take(layer.height as usize)
		.zip(layer.pixels.par_chunks(width))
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
		text_scene_at(document, opacity, 0.0)
	}

	fn text_scene_at(document: nade_typography::TextDocument, opacity: f32, time: f32) -> Scene {
		let mut composition = Composition::new(nade_core::CompositionId::new(0), "Text", 240, 240, 30.0);
		composition.set_background([0.0, 0.0, 0.0, 1.0]);
		let layer = composition.add_instance_named(NodeId::new(0), "Text");
		layer.set_content(InstanceContent::from_text_document(document));
		layer.transform.opacity = opacity;
		Scene::from_composition(&composition, time, 1.0, |_| true, &())
	}

	#[test]
	fn compositor_reuses_text_caches_across_moving_frames() {
		let mut document = nade_typography::TextDocument::new("Cached");
		document.default_style.font_size = 32.0;
		document.appearance.add_stroke(nade_typography::TextStroke {
			color: [1.0, 0.0, 0.0, 1.0],
			width: 4.0,
			..nade_typography::TextStroke::default()
		});
		let mut composition = Composition::new(nade_core::CompositionId::new(0), "Text", 240, 240, 30.0);
		composition.set_background([0.0, 0.0, 0.0, 1.0]);
		let id = {
			let layer = composition.add_instance_named(NodeId::new(0), "Text");
			layer.set_content(InstanceContent::from_text_document(document));
			layer.id()
		};
		let mut compositor = crate::Compositor::new();
		let mut first = None;
		for frame in 0..10 {
			let layer = composition.get_mut(id).unwrap();
			layer.transform.position = [frame as f32 * 4.0 - 60.0, frame as f32 * 3.0 - 20.0, 0.0];
			layer.transform.opacity = 1.0 - frame as f32 * 0.05;
			let scene = Scene::from_composition(&composition, frame as f32 / 30.0, 1.0, |_| true, &());
			let image = compositor.render(&scene);
			// A cold compositor draws the very same frame.
			assert_eq!(image, crate::render_scene(&scene), "frame {frame}");
			assert!(lit_bounds(&image).is_some());
			let (layouts, masks) = compositor.text_cache_stats();
			match first {
				None => {
					assert_eq!(layouts.misses, 1);
					assert!(masks.misses > 0);
					first = Some((layouts.misses, masks.misses));
				}
				Some(first) => {
					assert_eq!((layouts.misses, masks.misses), first, "frame {frame} missed");
					assert_eq!(layouts.hits, frame);
					assert!(masks.hits >= frame * first.1);
				}
			}
		}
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

	#[test]
	fn layered_appearance_composites_once_at_half_opacity() {
		use nade_typography::{TextAppearance, TextBackground, TextStroke};
		let white = [1.0, 1.0, 1.0, 1.0];
		let mut document = nade_typography::TextDocument::new("OOO");
		document.default_style.font_size = 96.0;
		document.default_style.tracking = -400.0;
		document.appearance = TextAppearance {
			strokes: vec![
				TextStroke {
					color: white,
					width: 6.0,
					..TextStroke::default()
				},
				TextStroke {
					color: white,
					width: 12.0,
					..TextStroke::default()
				},
			],
			background: TextBackground {
				enabled: true,
				color: white,
				..TextBackground::default()
			},
			..TextAppearance::default()
		};
		let image = crate::render_scene(&text_scene(document, 0.5));
		let peak = image.pixels().map(|pixel| pixel[0]).max().unwrap_or(0);
		assert!(
			(126..=129).contains(&peak),
			"background, strokes and fill overlap: {peak}"
		);
		// The background plate fills the whole box evenly.
		let lit = image.pixels().filter(|pixel| pixel[0] >= 126).count();
		assert!(lit > 2_000, "{lit}");
	}

	#[test]
	fn gradient_fill_varies_across_one_glyph() {
		use nade_typography::{FillStyle, GradientScope, GradientStop};
		let mut document = nade_typography::TextDocument::new("W");
		document.default_style.font_size = 160.0;
		document.appearance.fill = FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: vec![
				GradientStop::new(0.0, [1.0, 0.0, 0.0, 1.0]),
				GradientStop::new(1.0, [0.0, 0.0, 1.0, 1.0]),
			],
			scope: GradientScope::Block,
		};
		let image = crate::render_scene(&text_scene(document, 1.0));
		let lit: Vec<(u32, [u8; 4])> = image
			.enumerate_pixels()
			.filter(|(_, _, pixel)| u16::from(pixel[0]) + u16::from(pixel[2]) > 200)
			.map(|(x, _, pixel)| (x, pixel.0))
			.collect();
		let left = lit.iter().min_by_key(|(x, _)| *x).unwrap().1;
		let right = lit.iter().max_by_key(|(x, _)| *x).unwrap().1;
		assert!(left[0] > left[2] + 100, "left {left:?}");
		assert!(right[2] > right[0] + 100, "right {right:?}");
	}

	#[test]
	fn area_background_renders_without_text() {
		use nade_typography::{BoxMode, OverflowMode};
		let mut document = nade_typography::TextDocument::new("");
		document.paragraph.box_mode = BoxMode::Area {
			width: 80.0,
			height: 40.0,
			overflow: OverflowMode::Visible,
		};
		document.appearance.background.enabled = true;
		document.appearance.background.color = [1.0, 1.0, 1.0, 1.0];
		document.appearance.background.padding = [0.0; 4];
		let image = crate::render_scene(&text_scene(document, 1.0));
		let [min_x, min_y, max_x, max_y] = lit_bounds(&image).expect("plate pixels");
		assert_eq!((max_x - min_x + 1, max_y - min_y + 1), (80, 40));
	}
	/// Lit pixel count of `image` left and right of the column `split`.
	fn lit_halves(image: &RgbaImage, split: u32) -> (usize, usize) {
		image
			.enumerate_pixels()
			.filter(|(_, _, pixel)| pixel[0] > 32)
			.fold((0, 0), |(left, right), (x, _, _)| {
				if x < split {
					(left + 1, right)
				} else {
					(left, right + 1)
				}
			})
	}

	fn animated(preset: nade_typography::TextAnimatorPreset) -> nade_typography::TextDocument {
		let mut document = nade_typography::TextDocument::new("HHHH");
		document.default_style.font_size = 40.0;
		document.add_animator(preset.build(0));
		document
	}

	#[test]
	fn typewriter_animates_across_frames() {
		let document = animated(nade_typography::TextAnimatorPreset::Typewriter);
		let frames = [0.0, 0.5, 1.0].map(|time| {
			let scene = text_scene_at(document.clone(), 1.0, time);
			let LayerKind::Text(evaluated) = &scene.layers[0].kind else {
				panic!("expected a text layer");
			};
			(measure_text_document(evaluated), crate::render_scene(&scene))
		});
		// The gizmo box never moves while the text animates.
		assert!(frames.iter().all(|(bounds, _)| *bounds == frames[0].0));
		// Layer origin at the comp center (120, 120); the split between the 2nd and 3rd H.
		let split = (120.0 + frames[0].0.center()[0]).round() as u32;
		let [start, middle, end] = frames.map(|(_, image)| lit_halves(&image, split));
		assert_eq!(start, (0, 0), "nothing typed at 0 s");
		assert!(middle.0 > 50 && middle.1 == 0, "left half typed at 0.5 s: {middle:?}");
		assert!(end.0 >= middle.0 && end.1 > 50, "everything typed at 1 s: {end:?}");
	}

	#[test]
	fn fade_up_settles_on_the_static_text() {
		let document = animated(nade_typography::TextAnimatorPreset::FadeUp);
		let mut plain = document.clone();
		plain.animators.clear();
		let render = |document: &nade_typography::TextDocument, time: f32| {
			crate::render_scene(&text_scene_at(document.clone(), 1.0, time))
		};
		let start = render(&document, 0.0);
		assert!(lit_bounds(&start).is_none(), "hidden at 0 s");
		let middle = render(&document, 0.5);
		let end = render(&document, 1.0);
		let rest = render(&plain, 1.0);
		assert!(lit_bounds(&middle).is_some());
		assert_ne!(middle, rest, "still moving at 0.5 s");
		assert_eq!(end, rest, "landed at 1 s");
		// The animator pushes glyphs below the static ink.
		let [_, _, _, middle_bottom] = lit_bounds(&middle).unwrap();
		let [_, _, _, rest_bottom] = lit_bounds(&rest).unwrap();
		assert!(middle_bottom > rest_bottom, "{middle_bottom} vs {rest_bottom}");
	}

	#[test]
	fn tracking_expand_renders_beyond_the_layout_box() {
		let mut document = animated(nade_typography::TextAnimatorPreset::TrackingExpand);
		// Small enough to stay on the 240 px canvas: three gaps of 0.2 em = 12 px.
		document.default_style.font_size = 20.0;
		let scene = text_scene_at(document, 1.0, 1.0);
		let LayerKind::Text(evaluated) = &scene.layers[0].kind else {
			panic!("expected a text layer");
		};
		let bounds = measure_text_document(evaluated);
		let [_, _, max_x, _] = lit_bounds(&crate::render_scene(&scene)).unwrap();
		assert!(max_x < 239, "on canvas");
		assert!(max_x as f32 > 120.0 + bounds.max_x + 6.0, "{max_x} vs {bounds:?}");
	}

	#[test]
	fn span_effects_run_on_their_span_only() {
		let text = "AB CD";
		let mut document = nade_typography::TextDocument::new(text);
		document.default_style.font_size = 48.0;
		let mut effects = nade_domain::EffectStack::new();
		// Fill: paints the span's own pixels red, nothing else.
		effects.add(nade_domain::EffectKind::Fill);
		document.spans.push(nade_typography::StyleSpan::new(
			3,
			5,
			nade_typography::CharacterStylePatch {
				effects: Some(effects),
				..Default::default()
			},
		));
		let image = crate::compositor::render_scene(&text_scene(document, 1.0));
		let (mut white, mut red) = (0, 0);
		for pixel in image.pixels() {
			let [r, g, _, _] = pixel.0;
			if r > 200 && g > 200 {
				white += 1;
			} else if r > 200 && g < 40 {
				red += 1;
			}
		}
		assert!(white > 50, "AB stays white ({white})");
		assert!(red > 50, "CD is filled red ({red})");
	}

	#[test]
	fn effect_nodes_fade_with_the_layer() {
		let mut document = nade_typography::TextDocument::new("Glow");
		document.default_style.font_size = 48.0;
		document.default_style.effects.add(nade_domain::EffectKind::Fill);
		let brightest = |opacity: f32| {
			let image = crate::compositor::render_scene(&text_scene(document.clone(), opacity));
			image.pixels().map(|pixel| pixel.0[0]).max().unwrap()
		};
		let (full, half) = (brightest(1.0), brightest(0.5));
		assert!(full > 240, "{full}");
		assert!((i32::from(half) - 128).abs() <= 3, "{half}");
	}
}
