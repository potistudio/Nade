//! [`render_text_layer_cached`] with a [`GlyphMaskCache`] (and a [`TextLayoutCache`]): hits
//! across frames, bit-identical output, byte budget and giant glyph bypass.

use std::sync::OnceLock;

use nade_core::Affine;

use super::layer::{render_text_layer, render_text_layer_cached};
use crate::cache::{GlyphMaskCache, MAX_CACHED_MASK_BYTES};
use nade_typography::TextLayoutCache;
use nade_typography::animator::TextAnimatorPreset;
use nade_typography::font_catalog::FontCatalog;
use nade_typography::layout::layout_text;
use nade_typography::model::appearance::{
	BackgroundScope, FillStyle, GradientScope, GradientStop, StrokeJoin, StrokePosition, TextBackground, TextStroke,
};
use nade_typography::model::document::TextDocument;
use nade_typography::model::paragraph::WritingMode;

const CANVAS: [u32; 2] = [480, 320];

fn catalog() -> &'static FontCatalog {
	static CATALOG: OnceLock<FontCatalog> = OnceLock::new();
	CATALOG.get_or_init(FontCatalog::with_bundled_only)
}

fn stroke(color: [f32; 4], width: f32, position: StrokePosition, join: StrokeJoin) -> TextStroke {
	TextStroke {
		color,
		width,
		position,
		join,
		..TextStroke::default()
	}
}

/// A moving title: fill, two strokes, a background plate.
fn title() -> TextDocument {
	let mut document = TextDocument::new("Moving Title");
	document.default_style.font_size = 40.0;
	document.appearance.add_stroke(stroke(
		[1.0, 0.0, 0.0, 1.0],
		3.0,
		StrokePosition::Outside,
		StrokeJoin::Round,
	));
	document.appearance.add_stroke(stroke(
		[0.0, 0.0, 1.0, 1.0],
		8.0,
		StrokePosition::Center,
		StrokeJoin::Miter,
	));
	document.appearance.background = TextBackground {
		enabled: true,
		color: [0.0, 0.0, 0.0, 0.5],
		..TextBackground::default()
	};
	document
}

#[test]
fn translating_a_layer_hits_every_cache_after_the_first_frame() {
	let layouts = TextLayoutCache::new(16);
	let masks = GlyphMaskCache::default();
	let document = title();
	let mut first = None;
	let mut requests_per_frame = 0;
	for frame in 0..60 {
		let evaluated = document.evaluate(frame as f32 / 60.0);
		let layout = layouts.get_or_layout(&evaluated, catalog());
		let matrix = Affine::translate(60.0 + frame as f32 * 2.0, 100.0 + frame as f32);
		let layer = render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks)).expect("layer");
		assert!(layer.pixels.iter().any(|pixel| pixel[3] > 0.5));
		let stats = (
			layouts.stats().misses,
			masks.stats().misses,
			masks.outline_stats().misses,
		);
		match first {
			None => {
				assert_eq!(stats.0, 1);
				assert!(stats.1 > 10, "fill and stroke masks rasterized: {stats:?}");
				assert!(stats.2 > 5, "outlines decoded: {stats:?}");
				requests_per_frame = masks.stats().hits + masks.stats().misses;
				first = Some(stats);
			}
			Some(first) => assert_eq!(stats, first, "frame {frame} missed"),
		}
	}
	assert_eq!(layouts.stats().hits, 59);
	// Every glyph stays on the canvas: each frame requests the same masks again.
	let first_hits = requests_per_frame - first.unwrap().1;
	assert_eq!(masks.stats().hits, first_hits + 59 * requests_per_frame);
}

#[test]
fn fractional_translation_hits_once_every_phase_is_cached() {
	let masks = GlyphMaskCache::default();
	let evaluated = title().evaluate(0.0);
	let layout = layout_text(&evaluated, catalog());
	let render = |frame: usize| {
		// A quarter pixel per frame: four sub-pixel phases, then repeats.
		let matrix = Affine::translate(140.0 + frame as f32 * 0.25, 100.0);
		render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks)).expect("layer")
	};
	for frame in 0..8 {
		render(frame);
	}
	let misses = masks.stats().misses;
	for frame in 8..40 {
		let cached = render(frame);
		let matrix = Affine::translate(140.0 + frame as f32 * 0.25, 100.0);
		assert_eq!(Some(cached), render_text_layer(&layout, &evaluated, &matrix, CANVAS));
	}
	assert_eq!(masks.stats().misses, misses);
}

#[test]
fn smooth_sub_pixel_motion_mostly_hits() {
	let masks = GlyphMaskCache::default();
	let evaluated = title().evaluate(0.0);
	let layout = layout_text(&evaluated, catalog());
	for frame in 0..60 {
		// 0.37 px per frame horizontally, 0.21 px vertically: a slow, smooth drift that never
		// repeats a 1/64 px phase.
		let matrix = Affine::translate(60.0 + frame as f32 * 0.37, 100.0 + frame as f32 * 0.21);
		render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks)).expect("layer");
	}
	let stats = masks.stats();
	let rate = stats.hits as f32 / (stats.hits + stats.misses) as f32;
	assert!(rate >= 0.75, "hit rate {rate}: {stats:?}");
	const { assert!(super::PHASE_STEPS <= 4.0) };
}

fn gradient() -> FillStyle {
	FillStyle::LinearGradient {
		angle_deg: 30.0,
		stops: vec![
			GradientStop::new(0.0, [1.0, 0.2, 0.0, 1.0]),
			GradientStop::new(1.0, [0.0, 0.4, 1.0, 0.8]),
		],
		scope: GradientScope::PerGlyph,
	}
}

/// `(name, document, time)` of every scene the bit-identity test renders.
fn scenes() -> Vec<(&'static str, TextDocument, f32)> {
	let mut scenes = Vec::new();
	let base = |text: &str| {
		let mut document = TextDocument::new(text);
		document.default_style.font_size = 36.0;
		document
	};
	scenes.push(("solid", base("Solid fill"), 0.0));

	let mut document = base("Gradient");
	document.appearance.fill = gradient();
	scenes.push(("gradient", document, 0.0));

	let mut document = base("Strokes");
	document.default_style.faux_bold = 1.5;
	for (index, width) in [2.0, 5.0, 9.0].into_iter().enumerate() {
		let join = [StrokeJoin::Round, StrokeJoin::Miter, StrokeJoin::Bevel][index];
		let mut stroke = stroke(
			[0.2 * index as f32, 0.5, 1.0, 1.0],
			width,
			StrokePosition::Outside,
			join,
		);
		stroke.offset = [index as f32 * 1.5, -(index as f32)];
		document.appearance.add_stroke(stroke);
	}
	scenes.push(("multi-stroke", document, 0.0));

	let mut document = base("Background\nplate");
	document.appearance.background = TextBackground {
		enabled: true,
		scope: BackgroundScope::PerLine,
		color: [0.1, 0.1, 0.1, 0.7],
		corner_radius: 6.0,
		border_width: 2.0,
		border_color: [1.0, 1.0, 0.0, 1.0],
		..TextBackground::default()
	};
	scenes.push(("background", document, 0.0));

	let mut document = base("縦書き24日");
	document.paragraph.writing_mode = WritingMode::VerticalRl;
	document.paragraph.auto_tate_chu_yoko_digits = 2;
	document.default_style.faux_italic = 12.0;
	scenes.push(("vertical", document, 0.0));

	for preset in TextAnimatorPreset::ALL {
		let mut document = base("Animated");
		document.appearance.fill = gradient();
		document.appearance.add_stroke(stroke(
			[1.0, 1.0, 1.0, 1.0],
			4.0,
			StrokePosition::Outside,
			StrokeJoin::Round,
		));
		document.add_animator(preset.build(0));
		scenes.push(("animated", document, 0.4));
	}

	let mut document = base("W");
	document.default_style.font_size = 1400.0;
	scenes.push(("giant", document, 0.0));
	scenes
}

#[test]
fn cached_rendering_is_bit_identical_to_uncached() {
	let masks = GlyphMaskCache::default();
	let matrices = [
		Affine::translate(240.3, 160.7),
		Affine::translate(241.3, 162.7),
		Affine::translate(200.0, 150.0).then_apply(Affine::rotate(17.0)),
		Affine::translate(230.0, 150.0).then_apply(Affine::scale(1.7, 0.6)),
	];
	for (name, document, time) in scenes() {
		let evaluated = document.evaluate(time);
		let layout = layout_text(&evaluated, catalog());
		for matrix in &matrices {
			let uncached = render_text_layer(&layout, &evaluated, matrix, CANVAS);
			assert!(uncached.is_some(), "{name}: nothing rendered");
			// Cold (misses fill the cache), then warm (every glyph hits).
			for pass in ["cold", "warm"] {
				let cached = render_text_layer_cached(&layout, &evaluated, matrix, CANVAS, Some(&masks));
				assert!(cached == uncached, "{name} ({pass}) differs at {matrix:?}");
			}
		}
	}
	assert!(masks.stats().hits > 0);
}

#[test]
fn mask_cache_stays_within_its_byte_budget() {
	let budget = 48 << 10;
	let masks = GlyphMaskCache::new(10_000, budget);
	let mut document = title();
	for size in [24.0, 40.0, 64.0, 96.0] {
		document.default_style.font_size = size;
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, catalog());
		for frame in 0..4 {
			let matrix = Affine::translate(240.0, 160.0).then_apply(Affine::rotate(frame as f32 * 9.0));
			let cached = render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks));
			assert_eq!(cached, render_text_layer(&layout, &evaluated, &matrix, CANVAS));
			let stats = masks.stats();
			assert!(stats.bytes <= budget, "{stats:?}");
			assert!(masks.outline_stats().bytes <= budget / 4);
		}
	}
	assert!(masks.stats().entries > 0);
	masks.clear();
	assert_eq!(masks.stats(), Default::default());
}

#[test]
fn giant_glyphs_bypass_the_mask_cache() {
	let masks = GlyphMaskCache::default();
	let mut document = TextDocument::new("W");
	document.default_style.font_size = 1200.0;
	let evaluated = document.evaluate(0.0);
	let layout = layout_text(&evaluated, catalog());
	let matrix = Affine::translate(240.0, 160.0);
	let layer = render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks)).expect("layer");
	assert!(layer.pixels.iter().any(|pixel| pixel[3] > 0.99), "giant glyph drawn");
	assert!(
		layer.width as usize * layer.height as usize <= (CANVAS[0] * CANVAS[1]) as usize,
		"clipped to the canvas"
	);
	let stats = masks.stats();
	assert_eq!(stats.entries, 0, "{stats:?}");
	assert_eq!(stats.bytes, 0);
	// The outline is still cached: the next frame does not decode it again.
	render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks));
	assert_eq!(masks.outline_stats().misses, 1);
	assert_eq!(masks.outline_stats().hits, 1);

	// A mask rendered above the limit is returned but never stored.
	let big = super::GlyphMask {
		width: 1024,
		height: 1024,
		left: 0,
		top: 0,
		data: vec![1; MAX_CACHED_MASK_BYTES * 4],
	};
	let glyph = &layout.glyphs[0];
	let key = crate::cache::GlyphMaskKey {
		outline: crate::cache::OutlineKey::new(glyph, 1.0, &Affine::IDENTITY, None),
		linear: [0; 4],
		style: crate::cache::MaskStyleKey::Fill { faux_bold: None },
		phase: [0, 0],
	};
	assert!(masks.mask(&key, || Some(big.clone())).is_some());
	assert_eq!(masks.stats().entries, 0);
}
