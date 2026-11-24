//! Pixel tests of [`render_text_layer`] with text animators.

use nade_core::Affine;

use super::layer::{TextLayer, render_text_layer};
use nade_typography::animator::TextAnimatorPreset;
use nade_typography::font_catalog::FontCatalog;
use nade_typography::layout::{Rect, TextLayout, glyph_ink_bounds, layout_text};
use nade_typography::model::animation::TextAnimator;
use nade_typography::model::appearance::{
	BackgroundScope, FillStyle, GradientScope, GradientStop, PaintOrder, StrokeJoin, StrokePosition, TextAppearance,
	TextBackground, TextStroke, WHITE,
};
use nade_typography::model::document::TextDocument;
use nade_typography::model::paragraph::WritingMode;

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const CANVAS: u32 = 640;

/// One rendered frame; the static layout box is centered on a `CANVAS²` canvas.
struct Frame {
	layout: TextLayout,
	layer: Option<TextLayer>,
	matrix: Affine,
}

impl Frame {
	fn at(&self, x: i32, y: i32) -> [f32; 4] {
		self.layer.as_ref().map_or([0.0; 4], |layer| layer.pixel(x, y))
	}

	/// Canvas pixel whose center is the layer px `point`.
	fn canvas(&self, point: [f32; 2]) -> [i32; 2] {
		let [x, y] = self.matrix.apply(point);
		[x.floor() as i32, y.floor() as i32]
	}

	fn pixels(&self) -> impl Iterator<Item = ([i32; 2], [f32; 4])> + '_ {
		self.layer.iter().flat_map(|layer| {
			let [left, top, right, bottom] = layer.rect();
			(top..bottom).flat_map(move |y| (left..right).map(move |x| ([x, y], layer.pixel(x, y))))
		})
	}

	/// Canvas pixels with ink (alpha above `0.01`) whose column is inside `columns`.
	fn lit(&self, columns: std::ops::Range<i32>) -> Vec<([i32; 2], [f32; 4])> {
		self.pixels()
			.filter(|([x, _], pixel)| columns.contains(x) && pixel[3] > 0.01)
			.collect()
	}

	fn lit_all(&self) -> Vec<([i32; 2], [f32; 4])> {
		self.lit(i32::MIN..i32::MAX)
	}

	fn total_alpha(&self) -> f32 {
		self.pixels().map(|(_, pixel)| pixel[3]).sum()
	}

	/// Canvas columns of cluster `index`'s layout slice (static).
	fn columns(&self, index: usize) -> std::ops::Range<i32> {
		let bounds = self.layout.clusters[index].bounds;
		let [x0, _] = self.canvas([bounds.min_x, bounds.center()[1]]);
		let [x1, _] = self.canvas([bounds.max_x, bounds.center()[1]]);
		x0..x1
	}

	/// Canvas rect of the static layout box.
	fn layout_canvas_bounds(&self) -> Rect {
		let bounds = self.layout.layout_bounds;
		Rect::from_points([[bounds.min_x, bounds.min_y], [bounds.max_x, bounds.max_y]].map(|p| self.matrix.apply(p)))
			.unwrap()
	}
}

fn render_at(document: &TextDocument, time: f32) -> Frame {
	let evaluated = document.evaluate(time);
	let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
	let center = layout.layout_bounds.center();
	let half = CANVAS as f32 * 0.5;
	let matrix = Affine::translate((half - center[0]).round(), (half - center[1]).round());
	let layer = render_text_layer(&layout, &evaluated, &matrix, [CANVAS, CANVAS]);
	Frame { layout, layer, matrix }
}

fn document(text: &str, size: f32) -> TextDocument {
	let mut document = TextDocument::new(text);
	document.default_style.font_size = size;
	document
}

fn with_animator(mut document: TextDocument, edit: impl FnOnce(&mut TextAnimator)) -> TextDocument {
	let mut animator = TextAnimator::default();
	edit(&mut animator);
	document.add_animator(animator);
	document
}

fn with_preset(mut document: TextDocument, preset: TextAnimatorPreset) -> TextDocument {
	document.add_animator(preset.build(0));
	document
}

fn is_close(pixel: [f32; 4], expected: [f32; 4]) -> bool {
	pixel
		.iter()
		.zip(expected)
		.all(|(value, expected)| (value - expected).abs() < 0.1)
}

fn nothing_drawn(frame: &Frame) -> bool {
	frame.lit_all().is_empty()
}

fn same_pixels(a: &Frame, b: &Frame) -> bool {
	a.layer == b.layer
}

/// Canvas bounding box `[min_x, min_y, max_x, max_y]` of `lit` pixels.
fn bbox(lit: &[([i32; 2], [f32; 4])]) -> [i32; 4] {
	lit.iter()
		.fold([i32::MAX, i32::MAX, i32::MIN, i32::MIN], |[a, b, c, d], ([x, y], _)| {
			[a.min(*x), b.min(*y), c.max(*x), d.max(*y)]
		})
}

/// The offscreen buffer never cuts ink: its outermost rows and columns are empty.
fn assert_unclipped(frame: &Frame) {
	let layer = frame.layer.as_ref().expect("layer");
	let [left, top, right, bottom] = layer.rect();
	assert!(
		left > 0 && top > 0 && right < CANVAS as i32 && bottom < CANVAS as i32,
		"on canvas"
	);
	for x in left..right {
		assert_eq!(layer.pixel(x, top)[3], 0.0, "ink on the top edge at x={x}");
		assert_eq!(layer.pixel(x, bottom - 1)[3], 0.0, "ink on the bottom edge at x={x}");
	}
	for y in top..bottom {
		assert_eq!(layer.pixel(left, y)[3], 0.0, "ink on the left edge at y={y}");
		assert_eq!(layer.pixel(right - 1, y)[3], 0.0, "ink on the right edge at y={y}");
	}
}

/// Every row and column between the first and last lit one has ink: no screen-door holes.
fn assert_solid(lit: &[([i32; 2], [f32; 4])]) {
	let [x0, y0, x1, y1] = bbox(lit);
	for y in y0..=y1 {
		assert!(lit.iter().any(|([_, row], _)| *row == y), "empty row {y}");
	}
	for x in x0..=x1 {
		assert!(lit.iter().any(|([column, _], _)| *column == x), "empty column {x}");
	}
}

/// Layered documents covering gradients, strokes, decorations, backgrounds, vertical text and
/// faux styles, each with a canvas matrix.
fn rich_documents() -> Vec<(TextDocument, Affine)> {
	let mut rich = document("Hello WAVE\nI am", 48.0);
	rich.default_style.decoration.underline = true;
	rich.appearance = TextAppearance {
		fill: FillStyle::LinearGradient {
			angle_deg: 20.0,
			stops: vec![
				GradientStop::new(0.0, RED),
				GradientStop::new(1.0, [0.0, 0.0, 1.0, 0.7]),
			],
			scope: GradientScope::PerGlyph,
		},
		strokes: vec![
			TextStroke {
				color: GREEN,
				width: 3.0,
				..TextStroke::default()
			},
			TextStroke {
				color: [0.0, 0.0, 1.0, 0.5],
				width: 8.0,
				position: StrokePosition::Center,
				offset: [2.0, 3.0],
				..TextStroke::default()
			},
		],
		background: TextBackground {
			enabled: true,
			scope: BackgroundScope::PerLine,
			color: [0.2, 0.2, 0.2, 0.8],
			corner_radius: 6.0,
			border_width: 2.0,
			border_color: [1.0, 1.0, 0.0, 1.0],
			..TextBackground::default()
		},
		..TextAppearance::default()
	};
	let mut vertical = TextDocument::new("ab 12 cd");
	vertical.paragraph.writing_mode = WritingMode::VerticalRl;
	vertical.paragraph.auto_tate_chu_yoko_digits = 2;
	vertical.default_style.decoration.strikethrough = true;
	vertical.appearance.strokes = vec![TextStroke {
		color: RED,
		width: 4.0,
		..TextStroke::default()
	}];
	let mut faux = document("Bold it", 40.0);
	faux.default_style.faux_bold = 1.5;
	faux.default_style.faux_italic = 12.0;
	faux.appearance.paint_order = PaintOrder::StrokeOverFill;
	faux.appearance.strokes = vec![TextStroke {
		color: [1.0, 0.5, 0.0, 0.6],
		width: 5.0,
		join: StrokeJoin::Miter,
		..TextStroke::default()
	}];
	vec![
		(rich.clone(), Affine::translate(200.0, 150.0)),
		(
			rich,
			Affine::translate(200.0, 150.0)
				.then_apply(Affine::rotate(17.0))
				.then_apply(Affine::scale(1.3, 0.8)),
		),
		(vertical, Affine::translate(200.0, 60.0)),
		(
			faux,
			Affine::translate(200.0, 150.0).then_apply(Affine::scale(2.0, 2.0)),
		),
	]
}

#[test]
fn identity_animator_renders_like_the_fast_path() {
	let catalog = FontCatalog::with_bundled_only();
	for (document, matrix) in rich_documents() {
		let plain = document.evaluate(0.0);
		assert!(plain.animators.is_empty());
		// An animator that changes nothing goes through the animated path.
		let animated = with_animator(document.clone(), |_| {}).evaluate(0.0);
		assert_eq!(animated.animators.len(), 1);
		let layout = layout_text(&plain, &catalog);
		let fast = render_text_layer(&layout, &plain, &matrix, [400, 300]).expect("layer");
		let slow = render_text_layer(&layout, &animated, &matrix, [400, 300]).expect("layer");
		assert!(
			fast == slow,
			"the animated path must match the fast path pixel for pixel"
		);
	}
}

#[test]
fn typewriter_reveals_left_to_right() {
	let plain = document("HHHH", 64.0);
	let text = with_preset(plain.clone(), TextAnimatorPreset::Typewriter);
	let start = render_at(&text, 0.0);
	assert!(start.layer.is_none() && nothing_drawn(&start), "nothing typed yet");

	let middle = render_at(&text, 0.5);
	let split = middle.columns(2).start;
	assert!(middle.lit(i32::MIN..split).len() > 200, "left half typed");
	assert!(middle.lit(split + 1..i32::MAX).is_empty(), "right half blank");

	let end = render_at(&text, 1.0);
	assert!(!end.lit(middle.columns(3)).is_empty());
	assert!(
		same_pixels(&end, &render_at(&plain, 1.0)),
		"settled text is the static text"
	);
}

#[test]
fn fade_up_rises_into_place() {
	let plain = document("HHHH", 64.0);
	let text = with_preset(plain.clone(), TextAnimatorPreset::FadeUp);
	assert!(nothing_drawn(&render_at(&text, 0.0)), "hidden at the start");

	let rest = render_at(&plain, 0.0);
	let middle = render_at(&text, 0.5);
	let peak = |lit: &[([i32; 2], [f32; 4])]| lit.iter().map(|(_, pixel)| pixel[3]).fold(0.0, f32::max);
	// The first glyph has landed: opaque and where it rests.
	let landed = middle.lit(middle.columns(0));
	assert!(peak(&landed) > 0.99);
	assert_eq!(bbox(&landed), bbox(&rest.lit(rest.columns(0))));
	// The second one is half way: translucent and lower than at rest.
	let rising = middle.lit(middle.columns(1));
	let alpha = peak(&rising);
	assert!(alpha > 0.05 && alpha < 0.95, "partially visible: {alpha}");
	let [_, rising_top, _, rising_bottom] = bbox(&rising);
	let [_, rest_top, _, rest_bottom] = bbox(&rest.lit(rest.columns(1)));
	assert!(rising_top > rest_top && rising_bottom > rest_bottom, "shifted down");
	// The last one has not started.
	assert!(middle.lit(middle.columns(3)).is_empty());

	assert!(same_pixels(&render_at(&text, 1.0), &render_at(&plain, 1.0)));
}

#[test]
fn fade_up_glyphs_below_the_layout_box_are_not_clipped() {
	let mut text = document("HHHH", 64.0);
	text.add_animator(TextAnimator {
		properties: nade_typography::model::animation::AnimatorProperties {
			position: [0.0, 40.0],
			opacity: Some(0.6),
			..Default::default()
		},
		..TextAnimator::default()
	});
	let frame = render_at(&text, 0.0);
	assert_unclipped(&frame);
	let [_, _, _, bottom] = bbox(&frame.lit_all());
	assert!(
		bottom as f32 > frame.layout_canvas_bounds().max_y + 10.0,
		"moved below the box"
	);
}

#[test]
fn scaled_up_glyphs_are_sharp_and_not_clipped() {
	let plain = document("HH", 64.0);
	let mut pop = TextAnimatorPreset::ScalePop.build(0);
	pop.properties.scale = [2.0, 2.0];
	pop.properties.opacity = None;
	let mut text = plain.clone();
	text.add_animator(pop);
	// At 0 s every unit is fully selected: 2×.
	let frame = render_at(&text, 0.0);
	let rest = render_at(&plain, 0.0);
	assert_unclipped(&frame);
	let lit = frame.lit_all();
	assert_solid(&lit);
	let [x0, y0, x1, y1] = bbox(&lit);
	let [rx0, ry0, rx1, ry1] = bbox(&rest.lit_all());
	assert!((y1 - y0) as f32 > (ry1 - ry0) as f32 * 1.8, "twice as tall");
	assert!(x1 - x0 > rx1 - rx0, "wider");
	let bounds = frame.layout_canvas_bounds();
	assert!((y0 as f32) < bounds.min_y, "grows out of the layout box");
	// Four times the area, rendered from the outline (crisp edges: only a thin rim of partial
	// coverage).
	let ratio = frame.total_alpha() / rest.total_alpha();
	assert!((ratio - 4.0).abs() < 0.3, "area ratio {ratio}");
	let partial = lit.iter().filter(|(_, pixel)| pixel[3] < 0.99).count();
	assert!(
		(partial as f32) < lit.len() as f32 * 0.25,
		"{partial} of {} soft",
		lit.len()
	);
}

#[test]
fn tracking_expand_widens_along_the_inline_axis() {
	for mode in [WritingMode::HorizontalTb, WritingMode::VerticalRl] {
		let mut plain = document("HHHH", 64.0);
		plain.paragraph.writing_mode = mode;
		let text = with_preset(plain.clone(), TextAnimatorPreset::TrackingExpand);
		let rest = render_at(&plain, 1.0);
		let frame = render_at(&text, 1.0);
		assert_unclipped(&frame);
		let [x0, y0, x1, y1] = bbox(&frame.lit_all());
		let [rx0, ry0, rx1, ry1] = bbox(&rest.lit_all());
		// Three gaps of 200 / 1000 em.
		let extra = 3.0 * 0.2 * 64.0 - 2.0;
		let bounds = frame.layout_canvas_bounds();
		if mode.is_vertical() {
			assert!(((y1 - y0) - (ry1 - ry0)) as f32 >= extra, "{mode:?} taller");
			assert!((x1 - x0).abs_diff(rx1 - rx0) <= 1, "{mode:?} same column width");
			assert!(y1 as f32 > bounds.max_y + 10.0, "{mode:?} beyond the layout box");
		} else {
			assert!(((x1 - x0) - (rx1 - rx0)) as f32 >= extra, "{mode:?} wider");
			assert!((y1 - y0).abs_diff(ry1 - ry0) <= 1, "{mode:?} same line height");
			assert!(x1 as f32 > bounds.max_x + 10.0, "{mode:?} beyond the layout box");
		}
	}
}

#[test]
fn rotated_and_skewed_glyphs_have_no_holes() {
	let plain = document("H", 96.0);
	let text = with_animator(plain.clone(), |animator| {
		animator.properties.rotation = 30.0;
		animator.properties.skew = 20.0;
	});
	let rest = render_at(&plain, 0.0);
	let frame = render_at(&text, 0.0);
	assert_unclipped(&frame);
	let lit = frame.lit_all();
	assert_solid(&lit);
	// Rotation and shear keep the area.
	let ratio = frame.total_alpha() / rest.total_alpha();
	assert!((ratio - 1.0).abs() < 0.05, "area ratio {ratio}");
	let differing = frame
		.pixels()
		.filter(|([x, y], pixel)| (pixel[3] - rest.at(*x, *y)[3]).abs() > 0.5)
		.count();
	assert!(differing > 500, "{differing} pixels changed");
}

/// Middle row of the first glyph's ink and its first opaque columns.
fn stem(frame: &Frame, glyph: usize) -> (i32, i32, i32) {
	let ink = glyph_ink_bounds(&frame.layout.glyphs[glyph]).unwrap();
	let [x, y] = frame.canvas([ink.min_x, ink.center()[1]]);
	let mut first = x - 2;
	while frame.at(first, y)[3] < 0.5 {
		first += 1;
	}
	let mut last = first;
	while frame.at(last + 1, y)[3] >= 0.5 {
		last += 1;
	}
	(y, first, last)
}

#[test]
fn outside_stroke_never_tints_a_fading_glyph() {
	let plain = render_at(&document("I", 160.0), 0.0);
	let (y, edge, right) = stem(&plain, 0);
	assert!(right - edge > 6);
	for paint_order in [PaintOrder::FillOverStroke, PaintOrder::StrokeOverFill] {
		let mut text = document("I", 160.0);
		text.appearance.strokes = vec![TextStroke {
			color: RED,
			width: 6.0,
			..TextStroke::default()
		}];
		text.appearance.paint_order = paint_order;
		let text = with_animator(text, |animator| animator.properties.opacity = Some(0.5));
		let frame = render_at(&text, 0.0);
		for x in edge + 1..right {
			let pixel = frame.at(x, y);
			assert!(
				(pixel[0] - pixel[1]).abs() < 0.02 && (pixel[3] - 0.5).abs() < 0.02,
				"{paint_order:?} x={x}: {pixel:?}"
			);
		}
		assert!(
			is_close(frame.at(edge - 4, y), [0.5, 0.0, 0.0, 0.5]),
			"{:?}",
			frame.at(edge - 4, y)
		);
	}
}

#[test]
fn fill_and_stroke_overrides_tint_only_the_selection() {
	let mut plain = document("HHHH", 64.0);
	// Stems located without strokes (same layout and placement).
	let bare = render_at(&plain, 0.0);
	plain.appearance.strokes = vec![TextStroke {
		color: GREEN,
		width: 3.0,
		..TextStroke::default()
	}];
	let text = with_animator(plain, |animator| {
		animator.selector.end = 50.0;
		animator.properties.fill_color = Some(RED);
		animator.properties.stroke_color = Some(BLUE);
		animator.properties.stroke_width = Some(10.0);
	});
	let frame = render_at(&text, 0.0);
	assert_eq!(frame.matrix, bare.matrix);
	assert_unclipped(&frame);
	for glyph in 0..4 {
		let (y, first, last) = stem(&bare, glyph);
		let fill = if glyph < 2 { RED } else { WHITE };
		let pixel = frame.at((first + last) / 2, y);
		assert!(is_close(pixel, fill), "glyph {glyph} fill {pixel:?}");
	}
	// The selected glyph's stroke is blue and wider, the others keep their thin green one.
	let (y, first, _) = stem(&bare, 0);
	assert!(is_close(frame.at(first - 2, y), BLUE), "{:?}", frame.at(first - 2, y));
	assert!(is_close(frame.at(first - 7, y), BLUE), "{:?}", frame.at(first - 7, y));
	let ink = glyph_ink_bounds(&bare.layout.glyphs[3]).unwrap();
	let [mut last, y] = bare.canvas([ink.max_x, ink.center()[1]]);
	while bare.at(last, y)[3] < 0.5 {
		last -= 1;
	}
	assert!(is_close(frame.at(last + 2, y), GREEN), "{:?}", frame.at(last + 2, y));
	assert_eq!(frame.at(last + 7, y), [0.0; 4]);
}

#[test]
fn animated_stroke_width_reveals_a_zero_width_stroke() {
	let mut plain = document("I", 160.0);
	plain.appearance.strokes = vec![TextStroke {
		color: RED,
		width: 0.0,
		..TextStroke::default()
	}];
	let rest = render_at(&plain, 0.0);
	let (y, edge, _) = stem(&rest, 0);
	assert_eq!(rest.at(edge - 3, y), [0.0; 4]);
	let text = with_animator(plain, |animator| animator.properties.stroke_width = Some(6.0));
	assert!(is_close(render_at(&text, 0.0).at(edge - 3, y), RED));
}

#[test]
fn animated_fill_color_blends_straight_colors() {
	// Over a gradient: half way from the sampled color to green.
	let mut gradient = document("HHHH", 64.0);
	gradient.appearance.fill = FillStyle::LinearGradient {
		angle_deg: 0.0,
		stops: vec![GradientStop::new(0.0, RED), GradientStop::new(1.0, BLUE)],
		scope: GradientScope::Block,
	};
	let text = with_animator(gradient, |animator| {
		animator.selector.end = 25.0;
		animator.selector.amount = 50.0;
		animator.properties.fill_color = Some(GREEN);
	});
	let frame = render_at(&text, 0.0);
	let (y, first, last) = stem(&frame, 0);
	let tinted = frame.at((first + last) / 2, y);
	assert!(
		(tinted[1] - 0.5).abs() < 0.03 && tinted[0] > 0.4 && tinted[2] < 0.1,
		"{tinted:?}"
	);
	let (y, first, last) = stem(&frame, 3);
	let untouched = frame.at((first + last) / 2, y);
	assert!(untouched[1] < 0.01 && untouched[2] > untouched[0], "{untouched:?}");

	// A translucent target is premultiplied once.
	let text = with_animator(document("I", 160.0), |animator| {
		animator.properties.fill_color = Some([0.0, 1.0, 0.0, 0.5]);
	});
	let frame = render_at(&text, 0.0);
	let (y, first, last) = stem(&frame, 0);
	let pixel = frame.at((first + last) / 2, y);
	assert!(
		is_close(pixel, [0.0, 0.5, 0.0, 0.5]) && (pixel[1] - 0.5).abs() < 0.01,
		"{pixel:?}"
	);
}

#[test]
fn decorations_appear_with_their_characters() {
	let mut plain = document("HH HH", 64.0);
	plain.default_style.decoration.underline = true;
	let text = with_preset(plain.clone(), TextAnimatorPreset::Typewriter);
	assert!(render_at(&text, 0.0).layer.is_none(), "no underline under untyped text");

	let middle = render_at(&text, 0.5);
	let line = &middle.layout.lines[0];
	let under = line.baseline_or_center + 64.0 * 0.12;
	let lit_under = |cluster: usize| {
		let center = middle.layout.clusters[cluster].bounds.center()[0];
		let [x, y] = middle.canvas([center, under]);
		middle.at(x, y)[3] > 0.5
	};
	assert!(lit_under(0) && lit_under(1), "typed characters are underlined");
	assert!(!lit_under(2), "the space before untyped characters is not");
	assert!(!lit_under(3) && !lit_under(4));

	assert!(same_pixels(&render_at(&text, 1.0), &render_at(&plain, 1.0)));
}

#[test]
fn decorations_follow_moving_characters() {
	let mut plain = document("HHHH", 64.0);
	plain.default_style.decoration.underline = true;
	let text = with_animator(plain.clone(), |animator| animator.properties.position = [0.0, 30.0]);
	let rest = render_at(&plain, 0.0);
	let frame = render_at(&text, 0.0);
	let under = frame.layout.lines[0].baseline_or_center + 64.0 * 0.12;
	let center = frame.layout.layout_bounds.center()[0];
	let [x, y] = frame.canvas([center, under]);
	assert!(rest.at(x, y)[3] > 0.5);
	assert!(frame.at(x, y)[3] < 0.01, "the underline moved away");
	assert!(frame.at(x, y + 30)[3] > 0.5, "it moved with the text");
}

/// Canvas row just below glyph `glyph`'s ink and the middle column of its stem.
fn below_stem(frame: &Frame, glyph: usize) -> (i32, i32) {
	let ink = glyph_ink_bounds(&frame.layout.glyphs[glyph]).unwrap();
	let [_, bottom] = frame.canvas([ink.min_x, ink.max_y]);
	let (_, first, last) = stem(frame, glyph);
	((first + last) / 2, bottom)
}

#[test]
fn nearly_invisible_neighbour_leaves_no_hole_in_a_drop_stroke() {
	let bare = render_at(&document("HH", 96.0), 0.0);
	let shift = bare.layout.glyphs[1].x - bare.layout.glyphs[0].x;
	let (y, first, last) = stem(&bare, 1);
	let mut text = document("HH", 96.0);
	text.appearance.fill = FillStyle::Solid(WHITE);
	// The first H's hard shadow lands exactly on the second H.
	text.appearance.strokes = vec![TextStroke {
		color: RED,
		width: 2.0,
		position: StrokePosition::Outside,
		offset: [shift, 0.0],
		..TextStroke::default()
	}];
	let text = with_animator(text, |animator| {
		animator.selector.start = 50.0;
		animator.properties.opacity = Some(0.001);
	});
	let frame = render_at(&text, 0.0);
	assert_eq!(frame.matrix, bare.matrix);
	for x in first + 1..last {
		let pixel = frame.at(x, y);
		assert!(
			is_close(pixel, RED),
			"x={x}: {pixel:?} (hole under the invisible glyph?)"
		);
	}
}

#[test]
fn center_stroke_never_bleeds_through_a_fading_fill() {
	let plain = render_at(&document("I", 160.0), 0.0);
	let (y, edge, right) = stem(&plain, 0);
	assert!(right - edge > 6);
	for paint_order in [PaintOrder::FillOverStroke, PaintOrder::StrokeOverFill] {
		let mut text = document("I", 160.0);
		text.appearance.strokes = vec![TextStroke {
			color: RED,
			width: 8.0,
			position: StrokePosition::Center,
			..TextStroke::default()
		}];
		text.appearance.paint_order = paint_order;
		let text = with_animator(text, |animator| animator.properties.opacity = Some(0.5));
		let frame = render_at(&text, 0.0);
		// Inside the stroke's inner half: the fill covers it (fill over stroke) or the stroke
		// covers the fill (stroke over fill), both at the group opacity.
		let pixel = frame.at(edge + 1, y);
		let expected = match paint_order {
			PaintOrder::FillOverStroke => [0.5, 0.5, 0.5, 0.5],
			PaintOrder::StrokeOverFill => [0.5, 0.0, 0.0, 0.5],
		};
		assert!(
			pixel
				.iter()
				.zip(expected)
				.all(|(value, expected)| (value - expected).abs() < 0.02),
			"{paint_order:?}: {pixel:?}"
		);
		// Deep inside the glyph only the fill shows.
		let middle = frame.at((edge + right) / 2, y);
		assert!(
			middle.iter().all(|value| (value - 0.5).abs() < 0.02),
			"{paint_order:?}: {middle:?}"
		);
	}
}

#[test]
fn fading_glyphs_composite_with_exact_group_opacity() {
	for (position, paint_order) in [
		(StrokePosition::Outside, PaintOrder::FillOverStroke),
		(StrokePosition::Outside, PaintOrder::StrokeOverFill),
		(StrokePosition::Center, PaintOrder::FillOverStroke),
		(StrokePosition::Center, PaintOrder::StrokeOverFill),
	] {
		let mut text = document("Ag", 96.0);
		text.appearance.fill = FillStyle::Solid(GREEN);
		text.appearance.paint_order = paint_order;
		text.appearance.strokes = vec![TextStroke {
			color: RED,
			width: 5.0,
			position,
			..TextStroke::default()
		}];
		text.appearance.background = TextBackground {
			enabled: true,
			color: [0.0, 0.0, 1.0, 0.5],
			padding: [12.0; 4],
			..TextBackground::default()
		};
		let opaque = render_at(&text, 0.0);
		let backdrop = render_at(&with_animator(text.clone(), |a| a.properties.opacity = Some(0.0)), 0.0);
		let opacity = 0.5;
		let faded = render_at(&with_animator(text, |a| a.properties.opacity = Some(opacity)), 0.0);
		assert_eq!(opaque.matrix, faded.matrix);
		// The glyph group (fill, strokes and their anti-aliased edges) composited at `o` over
		// the backdrop: `o · group + (1 − o · group alpha) · B = o · opaque + (1 − o) · B`.
		let mut checked = 0;
		for ([x, y], pixel) in faded.pixels() {
			let expected: Vec<f32> = (0..4)
				.map(|channel| opacity * opaque.at(x, y)[channel] + (1.0 - opacity) * backdrop.at(x, y)[channel])
				.collect();
			for channel in 0..4 {
				assert!(
					(pixel[channel] - expected[channel]).abs() < 0.012,
					"{position:?} {paint_order:?} ({x}, {y}): {pixel:?} vs {expected:?}"
				);
			}
			checked += 1;
		}
		assert!(checked > 1000);
	}
}

#[test]
fn zero_width_drop_stroke_draws_no_silhouette_for_unwidened_glyphs() {
	let bare = render_at(&document("II", 160.0), 0.0);
	let mut text = document("II", 160.0);
	text.appearance.strokes = vec![TextStroke {
		color: RED,
		width: 0.0,
		position: StrokePosition::Outside,
		offset: [0.0, 40.0],
		..TextStroke::default()
	}];
	// Only the first I gets a stroke width, so only it casts a drop silhouette.
	let text = with_animator(text, |animator| {
		animator.selector.end = 50.0;
		animator.properties.stroke_width = Some(2.0);
	});
	let frame = render_at(&text, 0.0);
	assert_eq!(frame.matrix, bare.matrix);
	let (x, bottom) = below_stem(&bare, 0);
	assert!(
		is_close(frame.at(x, bottom + 20), RED),
		"{:?}",
		frame.at(x, bottom + 20)
	);
	let (x, bottom) = below_stem(&bare, 1);
	assert_eq!(frame.at(x, bottom + 20), [0.0; 4], "second I has no stroke");
}

#[test]
fn shrink_to_fit_scales_stroke_offsets_and_animated_widths() {
	use nade_typography::model::paragraph::{BoxMode, OverflowMode};
	let shrunk = |text: &str| {
		let mut document = document(text, 160.0);
		document.paragraph.box_mode = BoxMode::Area {
			width: 200.0,
			height: 80.0,
			overflow: OverflowMode::ShrinkToFit,
		};
		document
	};
	let bare = render_at(&shrunk("IIII"), 0.0);
	let scale = bare.layout.shrink_scale;
	assert!(scale < 0.6, "shrinks: {scale}");

	// Drop stroke offset: 40 px at full size, `40 · scale` once shrunk.
	let mut text = shrunk("IIII");
	text.appearance.strokes = vec![TextStroke {
		color: RED,
		width: 1.0,
		position: StrokePosition::Outside,
		offset: [0.0, 40.0],
		..TextStroke::default()
	}];
	let frame = render_at(&text, 0.0);
	let (x, bottom) = below_stem(&bare, 0);
	let reach = (40.0 * scale).round() as i32;
	assert!(
		is_close(frame.at(x, bottom + reach - 3), RED),
		"{:?}",
		frame.at(x, bottom + reach - 3)
	);
	assert_eq!(frame.at(x, bottom + reach + 4)[3], 0.0, "offset not scaled");

	// Animated width: 12 px at full size, `12 · scale` once shrunk (outside the outline).
	let mut text = shrunk("IIII");
	text.appearance.strokes = vec![TextStroke {
		color: RED,
		width: 0.0,
		position: StrokePosition::Outside,
		..TextStroke::default()
	}];
	let text = with_animator(text, |animator| animator.properties.stroke_width = Some(12.0));
	let frame = render_at(&text, 0.0);
	let (y, edge, _) = stem(&bare, 0);
	let width = 12.0 * scale;
	assert!(
		is_close(frame.at(edge - (width * 0.5) as i32 - 1, y), RED),
		"{:?}",
		frame.at(edge - (width * 0.5) as i32 - 1, y)
	);
	assert_eq!(
		frame.at(edge - width.ceil() as i32 - 3, y)[3],
		0.0,
		"animated width not scaled"
	);
}

/// A uniform fade at `opacity` is the un-faded group at `opacity` (no backdrop): every pixel is
/// `opacity · opaque` within `0.005`, wherever strokes and fills of neighbouring glyphs overlap.
fn assert_uniform_fade(text: &TextDocument, label: &str) {
	let opacity = 0.5;
	let opaque = render_at(text, 0.0);
	let faded = render_at(
		&with_animator(text.clone(), |animator| animator.properties.opacity = Some(opacity)),
		0.0,
	);
	assert_eq!(opaque.matrix, faded.matrix, "{label}");
	let mut checked = 0;
	for ([x, y], _) in opaque.pixels().chain(faded.pixels()) {
		let (expected, pixel) = (opaque.at(x, y), faded.at(x, y));
		for channel in 0..4 {
			assert!(
				(pixel[channel] - opacity * expected[channel]).abs() < 0.005,
				"{label} ({x}, {y}): {pixel:?} vs {opacity} · {expected:?}"
			);
		}
		checked += 1;
	}
	assert!(checked > 1000, "{label}: {checked}");
}

fn outside(color: [f32; 4], width: f32) -> TextStroke {
	TextStroke {
		color,
		width,
		position: StrokePosition::Outside,
		..TextStroke::default()
	}
}

fn center(color: [f32; 4], width: f32) -> TextStroke {
	TextStroke {
		position: StrokePosition::Center,
		..outside(color, width)
	}
}

/// A drop stroke cast onto the neighbouring glyphs fades with them: it never shows through
/// their half-transparent fills (the neighbour's fill is as opaque as the stroke's glyph).
#[test]
fn uniform_fade_of_a_drop_stroke_matches_the_faded_group() {
	let mut text = document("Subtitle text", 72.0);
	text.appearance.fill = FillStyle::Solid(WHITE);
	text.appearance.strokes = vec![TextStroke {
		offset: [14.0, 10.0],
		..outside(RED, 3.0)
	}];
	assert_uniform_fade(&text, "drop stroke");
}

/// Tightly overlapping glyphs: every glyph's stroke lies under its neighbours' fills.
#[test]
fn uniform_fade_of_overlapping_glyphs_matches_the_faded_group() {
	for word in ["HHH", "Hello World"] {
		for (stroke, paint_orders) in [
			(
				outside(RED, 6.0),
				&[PaintOrder::FillOverStroke, PaintOrder::StrokeOverFill][..],
			),
			(
				center(RED, 6.0),
				&[PaintOrder::FillOverStroke, PaintOrder::StrokeOverFill][..],
			),
		] {
			for paint_order in paint_orders {
				let mut text = document(word, 96.0);
				text.default_style.tracking = -250.0;
				text.appearance.fill = FillStyle::Solid(GREEN);
				text.appearance.paint_order = *paint_order;
				text.appearance.strokes = vec![stroke];
				assert_uniform_fade(&text, &format!("{word} {:?} {paint_order:?}", stroke.position));
			}
		}
	}
}

/// A double-stroke telop (a thin front stroke over a wide back stroke) fades as one group: the
/// back stroke never bleeds through the faded front stroke.
#[test]
fn uniform_fade_of_nested_strokes_matches_the_faded_group() {
	for (front, paint_order) in [
		(outside(RED, 4.0), PaintOrder::FillOverStroke),
		(outside(RED, 4.0), PaintOrder::StrokeOverFill),
		(center(RED, 4.0), PaintOrder::FillOverStroke),
		(center(RED, 4.0), PaintOrder::StrokeOverFill),
	] {
		for tracking in [0.0, -250.0] {
			let mut text = document("Telop", 96.0);
			text.default_style.tracking = tracking;
			text.appearance.fill = FillStyle::Solid(WHITE);
			text.appearance.paint_order = paint_order;
			text.appearance.strokes = vec![front, outside(BLUE, 10.0)];
			assert_uniform_fade(
				&text,
				&format!("{:?} front, {paint_order:?}, tracking {tracking}", front.position),
			);
		}
	}
}
