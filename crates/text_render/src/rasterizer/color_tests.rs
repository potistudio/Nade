//! Pixel tests of color glyphs with the small fonts of `nade_typography/tests/fonts` (see
//! `generate.py` there): every glyph is a 0.8 em square, 0.1 em from its origin, on the baseline.

use std::path::Path;
use std::sync::OnceLock;

use nade_core::Affine;

use super::layer::{TextLayer, render_text_layer, render_text_layer_cached};
use crate::cache::GlyphMaskCache;
use nade_typography::font_catalog::FontCatalog;
use nade_typography::layout::{TextLayout, layout_text};
use nade_typography::model::animation::{AnimatorProperties, TextAnimator};
use nade_typography::model::appearance::{
	ColorGlyphPaint, FillStyle, GradientScope, GradientStop, StrokePosition, TextStroke, WHITE,
};
use nade_typography::model::document::TextDocument;
use nade_typography::model::paragraph::WritingMode;

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const YELLOW: [f32; 4] = [1.0, 1.0, 0.0, 1.0];
const CLEAR: [f32; 4] = [0.0; 4];
const SIZE: f32 = 100.0;
const CANVAS: [u32; 2] = [400, 300];
/// Middle of the left and right half of a glyph, em from its origin (+Y down).
const LEFT: [f32; 2] = [0.3, -0.4];
const RIGHT: [f32; 2] = [0.7, -0.4];

fn catalog() -> &'static FontCatalog {
	static CATALOG: OnceLock<FontCatalog> = OnceLock::new();
	CATALOG.get_or_init(FontCatalog::with_bundled_only)
}

fn document(font: &str, text: &str) -> TextDocument {
	let mut document = TextDocument::new(text);
	let path = Path::new(env!("CARGO_MANIFEST_DIR"))
		.join("../typography/tests/fonts")
		.join(font);
	document.default_style.font.custom_path = Some(path);
	document.default_style.font_size = SIZE;
	document.appearance.fill = FillStyle::Solid(WHITE);
	document
}

struct Rendered {
	layout: TextLayout,
	layer: Option<TextLayer>,
	matrix: Affine,
}

impl Rendered {
	/// The pixel at `em` in the space of glyph `index`.
	fn at(&self, index: usize, em: [f32; 2]) -> [f32; 4] {
		let glyph = &self.layout.glyphs[index];
		let to_canvas = self.matrix.then_apply(glyph.local_transform());
		let [x, y] = to_canvas.apply(em.map(|value| value * glyph.font_size));
		self.layer
			.as_ref()
			.map_or(CLEAR, |layer| layer.pixel(x.floor() as i32, y.floor() as i32))
	}

	#[track_caller]
	fn expect(&self, em: [f32; 2], expected: [f32; 4]) {
		let pixel = self.at(0, em);
		let close = pixel.iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.02);
		assert!(close, "at {em:?}: {pixel:?}, expected {expected:?}");
	}
}

fn render_with(document: &TextDocument, time: f32, matrix: Affine) -> Rendered {
	let evaluated = document.evaluate(time);
	let layout = layout_text(&evaluated, catalog());
	let layer = render_text_layer(&layout, &evaluated, &matrix, CANVAS);
	Rendered { layout, layer, matrix }
}

fn render(document: &TextDocument) -> Rendered {
	render_with(document, 0.0, Affine::translate(100.0, 100.0))
}

fn stroke(color: [f32; 4], width: f32) -> TextStroke {
	TextStroke {
		color,
		width,
		position: StrokePosition::Outside,
		..TextStroke::default()
	}
}

#[test]
fn every_format_draws_its_own_colors() {
	for (font, text) in [("colr.ttf", "B"), ("sbix.ttf", "A"), ("cbdt.ttf", "A")] {
		let mut document = document(font, text);
		// The fill color is not theirs.
		document.appearance.fill = FillStyle::Solid(GREEN);
		let rendered = render(&document);
		for (em, color) in [
			(LEFT, RED),
			(RIGHT, BLUE),
			([0.13, -0.77], RED),
			([0.87, -0.03], BLUE),
			([0.05, -0.4], CLEAR),
			([0.95, -0.4], CLEAR),
			([0.5, 0.05], CLEAR),
			([0.5, -0.85], CLEAR),
		] {
			let pixel = rendered.at(0, em);
			assert!(
				pixel.iter().zip(color).all(|(a, b)| (a - b).abs() < 0.05),
				"{font} at {em:?}: {pixel:?}"
			);
		}
	}
}

#[test]
fn svg_glyphs_use_the_palette_and_the_text_color() {
	let mut document = document("svg.ttf", "A");
	document.appearance.fill = FillStyle::Solid(YELLOW);
	let rendered = render(&document);
	rendered.expect(LEFT, RED);
	rendered.expect(RIGHT, YELLOW);
	document.appearance.color_glyphs.palette = 1.0;
	render(&document).expect(LEFT, GREEN);

	// Another glyph of the same document, inside a moved group; a viewBox.
	document.default_style.font_size = SIZE;
	for (text, color) in [("B", BLUE), ("C", GREEN)] {
		document.text = text.into();
		let rendered = render(&document);
		rendered.expect(LEFT, color);
		rendered.expect(RIGHT, color);
		rendered.expect([0.05, -0.4], CLEAR);
	}
}

#[test]
fn colr_v1_gradients_and_composites_are_drawn() {
	let gradient = render(&document("colr.ttf", "C"));
	gradient.expect([0.105, -0.4], [0.99, 0.0, 0.01, 1.0]);
	gradient.expect([0.505, -0.4], [0.5, 0.0, 0.5, 1.0]);
	gradient.expect([0.895, -0.4], [0.01, 0.0, 0.99, 1.0]);

	let radial = render(&document("colr.ttf", "D"));
	radial.expect([0.505, -0.395], [0.98, 0.0, 0.02, 1.0]);
	radial.expect([0.705, -0.395], [0.49, 0.0, 0.51, 1.0]);

	// Counter-clockwise from the right: red, green, blue.
	let sweep = render(&document("colr.ttf", "E"));
	sweep.expect([0.7, -0.6], RED);
	sweep.expect([0.3, -0.6], GREEN);
	sweep.expect([0.3, -0.2], BLUE);
	sweep.expect([0.7, -0.2], BLUE);

	let cut_out = render(&document("colr.ttf", "F"));
	cut_out.expect(LEFT, CLEAR);
	cut_out.expect(RIGHT, RED);

	let moved = render(&document("colr.ttf", "H"));
	moved.expect(LEFT, CLEAR);
	moved.expect(RIGHT, GREEN);

	let translucent = render(&document("colr.ttf", "I"));
	translucent.expect(LEFT, [0.5, 0.0, 0.0, 0.5]);
}

#[test]
fn palettes_and_overrides_recolor_the_glyph() {
	let mut document = document("colr.ttf", "B");
	document.appearance.color_glyphs.palette = 1.0;
	let rendered = render(&document);
	rendered.expect(LEFT, GREEN);
	rendered.expect(RIGHT, YELLOW);
	// Half way between two palettes.
	document.appearance.color_glyphs.palette = 0.5;
	render(&document).expect(LEFT, [0.5, 0.5, 0.0, 1.0]);
	document.appearance.color_glyphs.set_override(1, [1.0, 1.0, 1.0, 0.5]);
	let rendered = render(&document);
	rendered.expect(LEFT, [0.5, 0.5, 0.0, 1.0]);
	rendered.expect(RIGHT, [0.5, 0.5, 0.5, 0.5]);
}

#[test]
fn text_colored_layers_follow_the_fill() {
	let mut document = document("colr.ttf", "G");
	document.appearance.fill = FillStyle::Solid([0.0, 1.0, 0.0, 0.5]);
	// The fill's opacity counts once, for the whole glyph.
	let rendered = render(&document);
	rendered.expect(LEFT, [0.0, 0.5, 0.0, 0.5]);
	rendered.expect(RIGHT, [0.0, 0.0, 0.5, 0.5]);
}

#[test]
fn fill_can_tint_or_replace_the_font_colors() {
	let mut document = document("colr.ttf", "B");
	document.appearance.color_glyphs.paint = ColorGlyphPaint::Multiply;
	document.appearance.fill = FillStyle::Solid([0.5, 1.0, 0.25, 1.0]);
	let rendered = render(&document);
	rendered.expect(LEFT, [0.5, 0.0, 0.0, 1.0]);
	rendered.expect(RIGHT, [0.0, 0.0, 0.25, 1.0]);

	document.appearance.color_glyphs.paint = ColorGlyphPaint::Fill;
	document.appearance.fill = FillStyle::Solid(GREEN);
	for text in ["A", "B", "C", "H"] {
		document.text = text.into();
		let rendered = render(&document);
		// "H" has no outline: its silhouette is the right half.
		rendered.expect(LEFT, if text == "H" { CLEAR } else { GREEN });
		rendered.expect(RIGHT, GREEN);
	}
}

#[test]
fn multiplied_gradients_run_across_the_text() {
	let mut document = document("svg.ttf", "A");
	document.appearance.color_glyphs.paint = ColorGlyphPaint::Multiply;
	document.appearance.fill = FillStyle::LinearGradient {
		stops: vec![
			GradientStop {
				offset: 0.0,
				color: [0.0, 0.0, 0.0, 1.0],
			},
			GradientStop {
				offset: 1.0,
				color: WHITE,
			},
		],
		angle_deg: 0.0,
		scope: GradientScope::default(),
	};
	let rendered = render(&document);
	let [r0, ..] = rendered.at(0, [0.12, -0.4]);
	let [r1, g1, ..] = rendered.at(0, [0.48, -0.4]);
	assert!(r0 < 0.2 && r1 > r0 + 0.2 && g1 == 0.0, "{r0} {r1} {g1}");
	// The text colored half multiplies white.
	let [r, g, b, a] = rendered.at(0, [0.88, -0.4]);
	assert!(r > 0.75 && r == g && g == b && a == 1.0);
}

#[test]
fn plain_glyphs_next_to_color_glyphs_keep_the_fill() {
	let mut document = document("colr.ttf", "AB");
	document.appearance.fill = FillStyle::Solid(YELLOW);
	for with_stroke in [false, true] {
		if with_stroke {
			document.appearance.add_stroke(stroke(WHITE, 2.0));
		}
		let rendered = render(&document);
		assert_eq!(rendered.at(0, LEFT), YELLOW);
		assert_eq!(rendered.at(1, LEFT), RED);
		assert_eq!(rendered.at(1, RIGHT), BLUE);
	}
}

#[test]
fn strokes_run_around_the_drawn_shape() {
	for (font, text) in [
		("colr.ttf", "B"),
		("colr.ttf", "C"),
		("svg.ttf", "B"),
		("sbix.ttf", "A"),
		("cbdt.ttf", "A"),
	] {
		let mut document = document(font, text);
		document.appearance.add_stroke(stroke(GREEN, 6.0));
		let rendered = render(&document);
		for em in [[0.07, -0.4], [0.93, -0.4], [0.5, 0.03], [0.5, -0.83]] {
			let pixel = rendered.at(0, em);
			assert!(
				pixel.iter().zip(GREEN).all(|(a, b)| (a - b).abs() < 0.03),
				"{font} {text} at {em:?}: {pixel:?}"
			);
		}
		assert_eq!(rendered.at(0, [0.02, -0.4]), CLEAR, "{font} {text}");
		// No stroke between the layers of the glyph.
		let [_, green, _, alpha] = rendered.at(0, [0.5, -0.4]);
		assert!(green < 0.1 && alpha > 0.95, "{font} {text}");
	}
}

#[test]
fn animators_fade_color_glyphs_and_recolor_only_their_text_color() {
	let mut document = document("colr.ttf", "G");
	document.add_animator(TextAnimator {
		properties: AnimatorProperties {
			opacity: Some(0.5),
			fill_color: Some(RED),
			..AnimatorProperties::default()
		},
		..TextAnimator::default()
	});
	let rendered = render(&document);
	rendered.expect(LEFT, [0.5, 0.0, 0.0, 0.5]);
	rendered.expect(RIGHT, [0.0, 0.0, 0.5, 0.5]);
}

#[test]
fn color_glyphs_follow_every_transform() {
	let mut document = document("cbdt.ttf", "A");
	document.default_style.horizontal_scale = 1.5;
	document.default_style.faux_italic = 10.0;
	document.default_style.faux_bold = 5.0;
	let turned = Affine::translate(200.0, 150.0).then_apply(Affine::rotate(0.7));
	for matrix in [Affine::translate(100.3, 100.6), turned] {
		for mode in [WritingMode::HorizontalTb, WritingMode::VerticalRl] {
			document.paragraph.writing_mode = mode;
			let rendered = render_with(&document, 0.0, matrix);
			rendered.expect(LEFT, RED);
			rendered.expect(RIGHT, BLUE);
			rendered.expect([0.04, -0.4], CLEAR);
		}
	}
}

#[test]
fn cached_color_glyphs_are_bit_identical() {
	for (font, text) in [
		("colr.ttf", "ABCDEFGHIJKLM"),
		("svg.ttf", "ABCDEFGH"),
		("sbix.ttf", "AA"),
		("cbdt.ttf", "AA"),
	] {
		let masks = GlyphMaskCache::default();
		// The last size is over the limit of the cached pictures.
		for size in [24.0, 60.0, 1400.0] {
			let mut document = document(font, text);
			document.default_style.font_size = size;
			document.appearance.add_stroke(stroke(GREEN, 3.0));
			for palette in [0.0, 1.0] {
				document.appearance.color_glyphs.palette = palette;
				let evaluated = document.evaluate(0.0);
				let layout = layout_text(&evaluated, catalog());
				for shift in [0.0, 0.3, 0.3, 7.9] {
					let matrix = Affine::translate(20.0 + shift, 40.0 - shift);
					let plain = render_text_layer(&layout, &evaluated, &matrix, CANVAS);
					let cached = render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks));
					match (plain, cached) {
						(Some(plain), Some(cached)) => {
							assert_eq!(plain.rect(), cached.rect());
							assert!(plain.pixels == cached.pixels, "{font} {size} {palette} {shift}");
						}
						(plain, cached) => assert!(plain.is_none() && cached.is_none()),
					}
				}
			}
		}
		let stats = masks.picture_stats();
		assert!(stats.hits > 0 && stats.entries > 0, "{stats:?}");
		masks.clear();
		assert_eq!(masks.picture_stats().entries, 0);
	}
}

/// Fonts whose glyphs only have a line for an outline are filled along the drawn shape.
#[test]
fn placeholder_outlines_do_not_hide_the_glyph() {
	let mut document = document("colr.ttf", "J");
	document.appearance.fill = FillStyle::Solid(GREEN);
	render(&document).expect(LEFT, RED);
	document.appearance.color_glyphs.paint = ColorGlyphPaint::Fill;
	render(&document).expect(LEFT, GREEN);
}

#[test]
fn gradients_with_all_stops_in_one_place_are_drawn() {
	let linear = render(&document("colr.ttf", "K"));
	linear.expect(LEFT, RED);
	linear.expect(RIGHT, RED);
	// Red up to half of the radius, blue beyond.
	let radial = render(&document("colr.ttf", "L"));
	radial.expect([0.45, -0.4], RED);
	radial.expect([0.8, -0.4], BLUE);
}

/// The edge of an outline is anti-aliased once, not once per layer painted inside.
#[test]
fn layers_inside_an_outline_share_its_edge() {
	let rendered = render_with(&document("colr.ttf", "M"), 0.0, Affine::translate(100.5, 100.5));
	let ink = rendered.layer.iter().flat_map(|layer| &layer.pixels);
	assert!(ink.map(|pixel| pixel[3]).fold(0.0, f32::max) < 0.01);
}

#[test]
fn svg_effects_on_a_shape_with_the_glyph_id_are_kept() {
	render(&document("svg.ttf", "D")).expect(LEFT, [0.5, 0.0, 0.0, 0.5]);
}

/// A translucent glyph hides the inner half of its strokes like a translucent fill does.
#[test]
fn strokes_do_not_show_through_translucent_glyphs() {
	for (font, text) in [("colr.ttf", "I"), ("svg.ttf", "D")] {
		for paint in [ColorGlyphPaint::Font, ColorGlyphPaint::Multiply] {
			// Below and above the size limit of the cached pictures.
			for size in [100.0, 700.0] {
				let mut document = document(font, text);
				document.default_style.font_size = size;
				document.appearance.color_glyphs.paint = paint;
				document.appearance.add_stroke(stroke(GREEN, 0.06 * size));
				let rendered = render_with(&document, 0.0, Affine::translate(10.3, 0.3 * size));
				let bottom = if size > 500.0 { -0.55 } else { -0.4 };
				for em in [[0.12, bottom], [0.15, bottom], [0.3, bottom]] {
					rendered.expect(em, [0.5, 0.0, 0.0, 0.5]);
				}
				rendered.expect([0.07, bottom], GREEN);
			}
		}
	}
}

/// Where glyphs overlap, strokes do not change which one shows.
#[test]
fn strokes_keep_the_fill_of_overlapping_glyphs() {
	// "I" is translucent red; "H" is green, on the right half only; "A" is a plain glyph.
	for (text, right) in [("IH", GREEN), ("HI", GREEN), ("IA", WHITE), ("AI", WHITE)] {
		let mut document = document("colr.ttf", text);
		document.default_style.tracking = -1000.0;
		// Between two pixels: the edges are partly covered.
		let matrix = Affine::translate(100.5, 100.5);
		let plain = render_with(&document, 0.0, matrix);
		plain.expect(RIGHT, right);
		// Drawn, but too faint to see.
		document.appearance.add_stroke(stroke([0.0, 0.0, 1.0, 0.01], 4.0));
		let stroked = render_with(&document, 0.0, matrix);
		for step in 0..=100 {
			let em = [step as f32 / 100.0, -0.4];
			let (a, b) = (plain.at(0, em), stroked.at(0, em));
			assert!(
				a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02),
				"{text} at {em:?}: {a:?}, {b:?}"
			);
		}
	}
}

/// Colors that change all the time neither keep old documents alive nor parse whole fonts.
#[test]
fn animated_palettes_stay_within_the_cache_budget() {
	let masks = GlyphMaskCache::new(4096, 1 << 20);
	let mut document = document("svg.ttf", "AB");
	document.appearance.add_stroke(stroke(GREEN, 3.0));
	for frame in 0..100 {
		document.appearance.color_glyphs.palette = frame as f32 / 100.0;
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, catalog());
		render_text_layer_cached(
			&layout,
			&evaluated,
			&Affine::translate(20.0, 100.0),
			CANVAS,
			Some(&masks),
		);
	}
	assert!(masks.picture_stats().bytes <= 1 << 20);
	assert!(masks.outline_stats().bytes <= 1 << 18);
}

/// `currentColor` is the `color` of the elements around it, and the text color without any.
#[test]
fn svg_colors_are_inherited() {
	let mut document = document("svg.ttf", "E");
	document.appearance.fill = FillStyle::Solid(GREEN);
	render(&document).expect(LEFT, BLUE);
	document.appearance.color_glyphs.palette = 1.0;
	render(&document).expect(LEFT, YELLOW);
}

#[test]
fn svg_glyphs_draw_the_glyphs_they_refer_to() {
	let mut document = document("svg.ttf", "H");
	document.appearance.fill = FillStyle::Solid(GREEN);
	let rendered = render(&document);
	rendered.expect(LEFT, RED);
	rendered.expect(RIGHT, GREEN);
}

/// Font data too big for the cache is only read to draw a picture, not to find it.
#[test]
fn cached_pictures_do_not_need_the_font_data() {
	// Half of it is for the data, about 34 KB for this glyph.
	let masks = GlyphMaskCache::new(4096, 32 << 10);
	let mut document = document("sbix.ttf", "A");
	document.default_style.font_size = 20.0;
	let evaluated = document.evaluate(0.0);
	let layout = layout_text(&evaluated, catalog());
	let matrix = Affine::translate(20.0, 100.0);
	let render = || render_text_layer_cached(&layout, &evaluated, &matrix, CANVAS, Some(&masks)).unwrap();
	let first = render();
	let reads = masks.color_source_stats().misses;
	assert!(reads > 0 && masks.color_source_stats().bytes == 0);
	assert!(render().pixels == first.pixels);
	assert_eq!(masks.color_source_stats().misses, reads);
}
