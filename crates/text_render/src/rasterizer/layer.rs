//! Layered offscreen compositing of a whole text layer.
//!
//! [`render_text_layer`] paints a [`TextLayout`] into **one** tight premultiplied RGBA buffer
//! (the part of the canvas the layer can touch), in this strict order:
//!
//! 1. **Background box** ([`TextBackground`], 座布団): `Block` (one box) or `PerLine` (one box
//!    per non-empty line) grown by `padding`, with superellipse (squircle-like) corners and an
//!    optional inner border. Overlapping per-line boxes are max-unioned, so they never darken
//!    each other. Not clipped by [`TextLayout::clip_rect`].
//! 2. **Strokes** (with [`PaintOrder::FillOverStroke`]) — see below.
//! 3. **Fill**: every glyph's coverage is max-unioned into one layer-wide mask and tinted once,
//!    per pixel, by the glyph's rich-text `fill_color` override or [`FillStyle`] (solid, linear
//!    or radial gradient over the [`GradientScope`] bounds, sampled at each pixel's layer-local
//!    position). Overlapping glyphs never double-composite.
//! 4. **Strokes** (with [`PaintOrder::StrokeOverFill`]).
//! 5. **Decorations**: underlines / strikethroughs, merged into continuous segments per line.
//!
//! Strokes stack like [`TextAppearance::strokes`] documents: earlier entries are on top, so the
//! loop paints from the **last (outermost / back)** to the **first (innermost / front)**. Every
//! stroke is one layer: all glyphs' stroke coverage is max-unioned first and composited once,
//! so adjacent glyphs' strokes merge cleanly. An `Outside` stroke has twice its width centered on
//! the outline and lives **outside** the glyph shapes only, so it never shows inside a glyph, even
//! under a semi-transparent fill or with `StrokeOverFill`.
//!
//! Passes 2–4 split every pixel into three disjoint parts, weighted by opacity:
//!
//! * the **glyph part** `p = max_g o_g · m_g`, the faded fill coverage of every glyph `g` with
//!   opacity `o_g` and un-faded fill coverage `m_g`;
//! * the **stroke part** `q ≤ 1 − p`;
//! * the untouched **backdrop part** `1 − p − q`.
//!
//! Two working buffers, `inside` (`I`, the glyph part: `Center` strokes and the fill at
//! conditional coverage `1`, since `p` already carries the opacity) and `outside` (`O`, the
//! stroke part: every stroke), are composited in paint order over **transparent**; the layer
//! below is the backdrop `D`, left untouched until the final mix
//! `p · I + q · O + (1 − p · I_a − q · O_a) · D` (premultiplied; through the area clip, which
//! cuts glyphs, strokes and fill together). This is the sum of `I` over `D` in the glyph part,
//! `O` over `D` in the stroke part and `D` alone in the rest, without copying the backdrop. Over
//! an opaque edge it is the additive `S · s · (1 − p) + F · p`: an opaque fill and an opaque
//! `Outside` stroke meet at full alpha (no 25 % halo where a source-over of `fill` onto
//! `stroke · (1 − fill)` would leave `1 − p · (1 − p)`), and nested strokes stack inside `O`.
//!
//! Without fading glyphs `q = 1 − p`, and a stroke goes into `O` at its coverage `s` and
//! (`Center`) into `I` at `s` as well. With fading glyphs each glyph's un-faded stroke coverage
//! `s_g` (its drop silhouette included) is split against the pixel's `p`: `s_g · (o_g − p)⁺` lies
//! in the stroke part and, for `Center` strokes, `s_g · min(o_g, p)` in the glyph part,
//! max-unioned over the glyphs and composited at `/q` and `/p`. Inside any fill as opaque as the
//! stroke's own glyph (its own fill, or a neighbour's under a uniform fade) nothing is left in
//! the stroke part, so strokes and drop silhouettes never show through a fading fill, while a
//! nearly invisible neighbour (`p ≈ 0`) leaves another glyph's stroke whole. One stroke keeps
//! `q = 1 − p`; several strokes share `q = max (o_g − p)⁺` over the glyphs whose strokes touch
//! the pixel, so nested strokes (a thin front stroke over a wide back one) composite inside `O`
//! at their un-faded coverage and fade as one group: no back stroke bleeds through a faded front
//! stroke.
//!
//! Only the glyph / stroke reach (clipped) is worked on: without strokes the fill is painted
//! straight onto the layer, and every working buffer covers that sub-rect, not the background
//! box around it.
//!
//! An `Outside` stroke with a non-zero `offset` is a **drop stroke** (hard shadow silhouette): the
//! union of the glyph fill and the double-width stroke, moved by the offset, still only in the
//! un-moved glyphs' rest. With a zero offset it is a plain outline around the glyphs.
//!
//! Glyphs are decoded once ([`PreparedGlyph`]) and rasterized one shape at a time: a whole mask
//! at the glyph's 1/4 px sub-pixel phase, blitted (clipped to the layer rect) into the layer's
//! coverage buffers. [`render_text_layer_cached`] keeps those outlines and masks in a
//! [`GlyphMaskCache`] across frames; glyphs too big to cache are rasterized directly, clipped. The caller composites
//! the finished layer onto its canvas once, with the layer opacity and blend mode.
//!
//! **Animators** ([`EvaluatedText::animators`], see [`nade_typography::animator`]) are evaluated once per
//! cluster; without any, nothing is evaluated and every glyph takes the static fast path. With
//! them, every glyph is drawn with its animated
//! [`GlyphEvalTransform::glyph_transform`] (the outline is re-baked at the animated scale, so
//! enlarged, rotated or skewed glyphs stay sharp) and the layer rect follows the animated
//! outlines, so glyphs moved or grown out of the layout box are never cut off. Per glyph:
//!
//! * `opacity` scales its fill and stroke coverage before the layer-wide max-union; a glyph at
//!   opacity 0 is skipped entirely. Its strokes are split against the faded glyph part (see
//!   above), so they never show through a semi-transparent fill;
//! * `fill_color` blends the glyph's straight fill (solid, rich-text override, or the gradient
//!   sample, un-premultiplied) towards the target before premultiplying; gradients are sampled
//!   at the glyph's rest position, so they move with it;
//! * `stroke_color` / `stroke_width` restyle the glyph's share of every stroke layer, keeping
//!   the layer-wide stroke order. A glyph whose animated width is zero has no stroke and no drop
//!   silhouette. Shrink-to-fit scales stroke widths (after the animators) and offsets.
//!
//! **Color glyphs** (color fonts, emoji) go through the same passes: the alpha of the drawn glyph
//! is its fill coverage, its strokes run around the outline traced from that alpha (and end there,
//! even where the glyph is translucent). Where glyphs overlap, the one with the most ink (coverage
//! times alpha) shows, with strokes or without. Their color
//! is chosen per pixel by [`ColorGlyphPaint`]: the font's own (with the opacity of the fill), the
//! font's multiplied by the fill, or the fill alone. An animated `fill_color` is part of the
//! fill, so it tints `Multiply` and `Fill` and leaves the font's own colors alone (except the
//! parts the font draws in the text color).
//!
//! Decorations follow their clusters (span and block offset through the animated matrix) and
//! fade with them; background boxes stay static, like the layout box the gizmos show.
//!
//! [`TextBackground`]: nade_typography::model::appearance::TextBackground
//! [`TextAppearance::strokes`]: nade_typography::model::appearance::TextAppearance::strokes

use nade_core::Affine;

use super::shader::{Shader, premultiply};
use super::shape::{ScreenMap, box_coverage, canvas_bounds};
use super::{GlyphShape, PreparedGlyph, RasterBuffers, intersect, pixel_rect};
use crate::cache::GlyphMaskCache;
use crate::color::ColorPaint;
use nade_typography::animator::{GlyphEvalTransform, evaluate_cluster_animators};
use nade_typography::layout::{LaidOutCluster, LaidOutGlyph, Rect, TextLayout};
use nade_typography::model::appearance::{
	BackgroundScope, ColorGlyphPaint, FillStyle, GradientScope, PaintOrder, StrokeJoin, StrokePosition, WHITE,
};
use nade_typography::model::document::EvaluatedText;
use nade_typography::model::paragraph::BoxMode;
use nade_typography::paint::{ClusterSelection, TextCoverage};

/// Underline center below the baseline, in em.
const UNDERLINE_OFFSET_EM: f32 = 0.12;
/// Strikethrough center above the baseline, in line ascents.
const STRIKETHROUGH_ASCENT: f32 = 0.35;

/// A rendered text layer: premultiplied RGBA (`0..=1`) covering canvas pixels
/// `[left, left + width) × [top, top + height)`, row major.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLayer {
	pub left: i32,
	pub top: i32,
	pub width: u32,
	pub height: u32,
	pub pixels: Vec<[f32; 4]>,
}

impl TextLayer {
	/// Covered canvas pixels `[left, top, right, bottom)`.
	pub fn rect(&self) -> [i32; 4] {
		[
			self.left,
			self.top,
			self.left + self.width as i32,
			self.top + self.height as i32,
		]
	}

	/// Premultiplied color at canvas pixel `(x, y)`; transparent outside the layer.
	pub fn pixel(&self, x: i32, y: i32) -> [f32; 4] {
		let (column, row) = (x - self.left, y - self.top);
		if column < 0 || row < 0 || column >= self.width as i32 || row >= self.height as i32 {
			return [0.0; 4];
		}
		self.pixels[row as usize * self.width as usize + column as usize]
	}

	/// Source-over onto premultiplied RGBA8 `pixels` (`width × height`), scaled by `opacity`.
	pub fn composite_onto_rgba8(&self, pixels: &mut [u8], width: u32, height: u32, opacity: f32) {
		let opacity = if opacity.is_finite() {
			opacity.clamp(0.0, 1.0)
		} else {
			0.0
		};
		let Some([x0, y0, x1, y1]) = intersect(self.rect(), [0, 0, width as i32, height as i32]) else {
			return;
		};
		for y in y0..y1 {
			for x in x0..x1 {
				let source = self.pixel(x, y).map(|value| value * opacity);
				if source[3] <= 0.0 {
					continue;
				}
				let offset = (y as usize * width as usize + x as usize) * 4;
				let keep = 1.0 - source[3];
				for channel in 0..4 {
					let destination = f32::from(pixels[offset + channel]) / 255.0;
					pixels[offset + channel] = to_byte(source[channel] + destination * keep);
				}
			}
		}
	}
}

#[inline]
fn to_byte(value: f32) -> u8 {
	(value * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// How a decoration segment is colored.
#[derive(Debug, Clone, Copy, PartialEq)]
enum DecorationPaint {
	/// Premultiplied.
	Solid([f32; 4]),
	/// The layer's gradient fill stretched across `bounds` (layer px).
	Fill { bounds: Rect },
}

/// One continuous underline / strikethrough rectangle in layer px.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DecorationSegment {
	rect: Rect,
	paint: DecorationPaint,
	/// Animated opacity of the clusters underneath, `0..=1`.
	opacity: f32,
}

/// Renders the text layer through `matrix` (layer px → canvas px), clipped to the canvas
/// `[0, canvas[0]) × [0, canvas[1])`. See the [module docs](self) for the pass order and the
/// animator support.
///
/// `None` when nothing can be drawn: singular transform, empty canvas, or nothing visible on it.
/// Same as [`render_text_layer_cached`] without a cache.
pub fn render_text_layer(
	layout: &TextLayout,
	evaluated: &EvaluatedText,
	matrix: &Affine,
	canvas: [u32; 2],
) -> Option<TextLayer> {
	render_text_layer_cached(layout, evaluated, matrix, canvas, None)
}

/// [`render_text_layer`] with glyph outlines and coverage masks taken from (and stored in)
/// `masks`. The result is bit-identical with or without a cache; a cache only skips outline
/// decoding and rasterization of glyphs seen before at the same size, linear transform, shape
/// and sub-pixel phase (e.g. every glyph of a layer that only moves).
pub fn render_text_layer_cached(
	layout: &TextLayout,
	evaluated: &EvaluatedText,
	matrix: &Affine,
	canvas: [u32; 2],
	masks: Option<&GlyphMaskCache>,
) -> Option<TextLayer> {
	render_text_coverage(layout, evaluated, &TextCoverage::all(), matrix, canvas, masks)
}

/// [`render_text_layer_cached`] restricted to `coverage`: only the glyphs, strokes and
/// decorations of its clusters, and the background boxes only when it includes them. Fills
/// and gradients are still laid over the whole text (a gradient runs on across nodes), and
/// animators are evaluated over every cluster, so the nodes of a [`TextPaintList`] add up to
/// the whole layer where they do not overlap.
///
/// [`TextPaintList`]: nade_typography::TextPaintList
pub fn render_text_coverage(
	layout: &TextLayout,
	evaluated: &EvaluatedText,
	coverage: &TextCoverage,
	matrix: &Affine,
	canvas: [u32; 2],
	masks: Option<&GlyphMaskCache>,
) -> Option<TextLayer> {
	let inverse = matrix.inverse()?;
	let map = ScreenMap::new(inverse);
	let canvas_rect = [
		0,
		0,
		canvas[0].min(i32::MAX as u32) as i32,
		canvas[1].min(i32::MAX as u32) as i32,
	];
	let appearance = &evaluated.appearance;
	let base = Shader::new(&appearance.fill);

	// Animators, one result per cluster (every glyph of a cluster shares it). Without animators
	// nothing is evaluated and every glyph uses the identity.
	let animation: Option<Vec<GlyphEvalTransform>> = (!evaluated.animators.is_empty())
		.then(|| evaluate_cluster_animators(layout, &evaluated.animators, evaluated.paragraph.alignment));
	let animation = animation.as_deref();
	let animated = |glyph: &LaidOutGlyph| animation_of(animation, glyph.cluster_index);
	let animates = |test: fn(&GlyphEvalTransform) -> bool| animation.is_some_and(|clusters| clusters.iter().any(test));
	let moves = animates(|animated| animated.matrix != Affine::IDENTITY);
	let animates_fill_color = animates(|animated| animated.fill_color.is_some());
	let animates_stroke_color = animates(|animated| animated.stroke_color.is_some());
	let animates_stroke_width = animates(|animated| animated.stroke_width.is_some());

	let glyphs: Vec<Option<PreparedGlyph<'_>>> = layout
		.glyphs
		.iter()
		.map(|glyph| {
			if !coverage.clusters.contains(glyph.cluster_index) {
				return None;
			}
			let animated = animated(glyph);
			if glyph_opacity(animated) <= 0.0 {
				// Fully transparent (e.g. not yet typed): neither fill nor strokes.
				return None;
			}
			let color = Some(ColorPaint {
				style: &appearance.color_glyphs,
				foreground: foreground_color(glyph, animated, evaluated),
			});
			if animated.matrix == Affine::IDENTITY {
				PreparedGlyph::new(glyph, matrix, color, masks)
			} else {
				PreparedGlyph::with_transform(glyph, matrix, &animated.glyph_transform(glyph), color, masks)
			}
		})
		.collect();
	let shrink = if layout.shrink_scale.is_finite() && layout.shrink_scale > 0.0 {
		layout.shrink_scale.min(1.0)
	} else {
		1.0
	};
	// Back (last, outermost) to front (first, innermost). A stroke that is invisible as styled is
	// kept when an animator can widen or tint it.
	let strokes: Vec<StrokePass> = appearance
		.strokes
		.iter()
		.rev()
		.filter(|stroke| {
			stroke.enabled
				&& stroke.width.is_finite()
				&& (stroke.width > 0.0 || animates_stroke_width)
				&& stroke.color[3].is_finite()
				&& (stroke.color[3] > 0.0 || animates_stroke_color)
		})
		.map(|stroke| {
			// Shrink-to-fit text shrinks its strokes (width and offset) with it.
			let offset = stroke
				.offset
				.map(|value| if value.is_finite() { value * shrink } else { 0.0 });
			StrokePass {
				position: stroke.position,
				color: stroke.color,
				width: stroke.width,
				shrink,
				join: stroke.join,
				miter_limit: stroke.miter_limit,
				shift: matrix.apply_vector(offset),
			}
		})
		.collect();
	let boxes = if coverage.background {
		background_boxes(layout, evaluated)
	} else {
		Vec::new()
	};
	let decorations = decoration_segments(layout, &base, animation, &coverage.clusters);

	// Tight canvas regions: glyph ink + stroke reach (both where the animators put them), and
	// that plus decorations (both clipped to the clip rect) plus the background boxes for the
	// whole layer. A glyph whose animated stroke width is zero has no stroke (nor drop silhouette).
	let mut glyph_ink: Option<Rect> = None;
	for (glyph, prepared) in layout.glyphs.iter().zip(&glyphs) {
		let Some(prepared) = prepared else {
			continue;
		};
		let animated = animated(glyph);
		grow(&mut glyph_ink, prepared.bounds.expand(prepared.reach(GlyphShape::Fill)));
		for stroke in strokes.iter().filter(|stroke| stroke.draws(animated)) {
			let reach = prepared.bounds.expand(prepared.reach(stroke.shape(animated)));
			grow(
				&mut glyph_ink,
				Rect::new(
					reach.min_x + stroke.shift[0],
					reach.min_y + stroke.shift[1],
					reach.max_x + stroke.shift[0],
					reach.max_y + stroke.shift[1],
				),
			);
		}
	}
	let mut ink = glyph_ink;
	for segment in &decorations {
		if let Some(bounds) = canvas_bounds(matrix, &segment.rect) {
			grow(&mut ink, bounds.expand(1.0));
		}
	}
	// `None` inside: the clip rect is not representable on the canvas (nothing is drawn).
	let clip_pixels = layout
		.clip_rect
		.map(|clip| canvas_bounds(matrix, &clip).map(|clip| pixel_rect(&clip.expand(1.0))));
	let clipped = |ink: Option<Rect>| {
		let region = ink.map(|ink| pixel_rect(&ink));
		match clip_pixels {
			Some(clip) => region.zip(clip).and_then(|(region, clip)| intersect(region, clip)),
			None => region,
		}
	};
	let mut region = clipped(ink);
	for rect in &boxes {
		if let Some(bounds) = canvas_bounds(matrix, rect) {
			let bounds = pixel_rect(&bounds.expand(1.0));
			region = Some(region.map_or(bounds, |region| union(region, bounds)));
		}
	}
	let rect = intersect(region?, canvas_rect)?;
	// Glyph and stroke passes work on this sub-rect of the layer only.
	let glyph_rect = clipped(glyph_ink).and_then(|glyph_rect| intersect(glyph_rect, rect));

	let (width, height) = ((rect[2] - rect[0]) as usize, (rect[3] - rect[1]) as usize);
	let size = width * height;
	let mut layer = TextLayer {
		left: rect[0],
		top: rect[1],
		width: width as u32,
		height: height as u32,
		pixels: vec![[0.0; 4]; size],
	};

	// Pass 1: background box.
	if !boxes.is_empty() {
		let background = &appearance.background;
		let radius = finite_or_zero(background.corner_radius).max(0.0);
		let border = finite_or_zero(background.border_width).max(0.0);
		let mut coverage = vec![0_u8; size];
		let mut inner = (border > 0.0 && background.border_color[3] > 0.0).then(|| vec![0_u8; size]);
		for plate in &boxes {
			let Some(bounds) = canvas_bounds(matrix, plate) else {
				continue;
			};
			let inner_rect = plate.expand(-border);
			let inner_radius = (radius - border).max(0.0);
			for_each_pixel(&map, rect, pixel_rect(&bounds.expand(1.0)), |index, local| {
				let outer = to_byte(box_coverage(&map, plate, radius, local));
				coverage[index] = coverage[index].max(outer);
				if let Some(inner) = inner.as_mut()
					&& outer > 0
				{
					let value = to_byte(box_coverage(&map, &inner_rect, inner_radius, local));
					inner[index] = inner[index].max(value);
				}
			});
		}
		let color = premultiply(background.color);
		paint(&mut layer, &coverage, None, |_, _| color);
		if let Some(mut inner) = inner {
			for (border, outer) in inner.iter_mut().zip(&coverage) {
				*border = outer.saturating_sub(*border);
			}
			let color = premultiply(background.border_color);
			paint(&mut layer, &inner, None, |_, _| color);
		}
	}

	// Anti-aliased clip of glyphs, strokes and decorations to the area box.
	let clip = layout.clip_rect.map(|clip| {
		let mut mask = vec![0_u8; size];
		if let Some(bounds) = canvas_bounds(matrix, &clip) {
			for_each_pixel(&map, rect, pixel_rect(&bounds.expand(1.0)), |index, local| {
				mask[index] = to_byte(box_coverage(&map, &clip, 0.0, local));
			});
		}
		mask
	});
	let clip = clip.as_deref();

	if let Some(glyph_rect) = glyph_rect.filter(|_| glyphs.iter().any(Option::is_some)) {
		let target = GlyphTarget::new(glyph_rect, rect);
		let context = GlyphPassContext {
			layout,
			evaluated,
			glyphs: &glyphs,
			animation,
			strokes: &strokes,
			base: &base,
			map: &map,
			masks,
			clip,
			moves,
			animates_fill_color,
			animates_stroke_color,
		};
		context.composite(&mut layer, target);
	}

	// Pass 5: decorations, one coverage layer per paint (abutting segments add up seamlessly).
	let mut painted: Vec<DecorationPaint> = Vec::new();
	let mut coverage = vec![0_u8; if decorations.is_empty() { 0 } else { size }];
	for segment in &decorations {
		if painted.contains(&segment.paint) {
			continue;
		}
		painted.push(segment.paint);
		coverage.fill(0);
		for other in decorations.iter().filter(|other| other.paint == segment.paint) {
			let Some(bounds) = canvas_bounds(matrix, &other.rect) else {
				continue;
			};
			for_each_pixel(&map, rect, pixel_rect(&bounds.expand(1.0)), |index, local| {
				let value = to_byte(box_coverage(&map, &other.rect, 0.0, local) * other.opacity);
				coverage[index] = coverage[index].saturating_add(value);
			});
		}
		match segment.paint {
			DecorationPaint::Solid(color) => paint(&mut layer, &coverage, clip, |_, _| color),
			DecorationPaint::Fill { bounds } => paint(&mut layer, &coverage, clip, |_, [x, y]| {
				base.sample(&bounds, map.local(x, y))
			}),
		}
	}

	Some(layer)
}

/// One stroke of [`TextAppearance::strokes`], ready for the stroke passes.
///
/// [`TextAppearance::strokes`]: nade_typography::model::appearance::TextAppearance::strokes
struct StrokePass {
	position: StrokePosition,
	/// Straight RGBA.
	color: [f32; 4],
	/// Styled width, layer px (before animators, shrink-to-fit and the `Outside` doubling).
	width: f32,
	/// Shrink-to-fit scale, applied after the animators.
	shrink: f32,
	join: StrokeJoin,
	miter_limit: f32,
	/// Canvas px offset (shrink-to-fit applied).
	shift: [f32; 2],
}

impl StrokePass {
	/// Stroke width of a glyph after the animators and shrink-to-fit, layer px.
	fn effective_width(&self, animated: &GlyphEvalTransform) -> f32 {
		animated.apply_stroke_width(self.width) * self.shrink
	}

	/// The glyph has this stroke: a zero effective width draws nothing, not even the drop
	/// silhouette of an offset `Outside` stroke.
	fn draws(&self, animated: &GlyphEvalTransform) -> bool {
		self.effective_width(animated) > 0.0
	}

	/// An offset `Outside` stroke is a solid silhouette (drop stroke / hard shadow): the moved
	/// glyph fill united with its stroke.
	fn silhouette(&self) -> bool {
		self.position == StrokePosition::Outside && self.shift != [0.0, 0.0]
	}

	/// Shapes rasterized (and max-unioned) for one glyph of this stroke.
	fn shapes(&self, animated: &GlyphEvalTransform) -> impl Iterator<Item = GlyphShape> {
		[
			Some(self.shape(animated)),
			self.silhouette().then_some(GlyphShape::Fill),
		]
		.into_iter()
		.flatten()
	}

	/// Shape of this stroke around a glyph with the animated stroke width. An `Outside` stroke is
	/// twice as wide, centered on the outline, its inner half punched out by the glyph shape.
	fn shape(&self, animated: &GlyphEvalTransform) -> GlyphShape {
		let width = self.effective_width(animated);
		GlyphShape::Stroke {
			width: match self.position {
				StrokePosition::Outside => width * 2.0,
				StrokePosition::Center => width,
			},
			join: self.join,
			miter_limit: self.miter_limit,
		}
	}
}

/// The glyph / stroke working rect inside the layer rect.
#[derive(Debug, Clone, Copy)]
struct GlyphTarget {
	/// Canvas pixels `[left, top, right, bottom)`.
	rect: [i32; 4],
	width: usize,
	height: usize,
	size: usize,
	/// Offset of `rect` inside the layer, pixels.
	offset: [usize; 2],
	layer_width: usize,
}

impl GlyphTarget {
	/// `rect` must lie inside `layer_rect`.
	fn new(rect: [i32; 4], layer_rect: [i32; 4]) -> Self {
		let width = (rect[2] - rect[0]) as usize;
		let height = (rect[3] - rect[1]) as usize;
		Self {
			rect,
			width,
			height,
			size: width * height,
			offset: [(rect[0] - layer_rect[0]) as usize, (rect[1] - layer_rect[1]) as usize],
			layer_width: (layer_rect[2] - layer_rect[0]) as usize,
		}
	}

	/// Calls `visit(target index, layer index, canvas pixel)` for every target pixel, row by row
	/// (no per-pixel division).
	#[inline]
	fn for_each(&self, mut visit: impl FnMut(usize, usize, [i32; 2])) {
		for y in 0..self.height {
			let row = y * self.width;
			let layer_row = (self.offset[1] + y) * self.layer_width + self.offset[0];
			let canvas_y = self.rect[1] + y as i32;
			for x in 0..self.width {
				visit(row + x, layer_row + x, [self.rect[0] + x as i32, canvas_y]);
			}
		}
	}

	/// Target pixel index of the canvas pixel `[x, y]` (inside `rect`).
	#[inline]
	fn index(&self, [x, y]: [i32; 2]) -> usize {
		(y - self.rect[1]) as usize * self.width + (x - self.rect[0]) as usize
	}
}

/// Everything passes 2–4 (strokes and fill) read.
struct GlyphPassContext<'a> {
	layout: &'a TextLayout,
	evaluated: &'a EvaluatedText,
	glyphs: &'a [Option<PreparedGlyph<'a>>],
	animation: Option<&'a [GlyphEvalTransform]>,
	strokes: &'a [StrokePass],
	base: &'a Shader,
	map: &'a ScreenMap,
	masks: Option<&'a GlyphMaskCache>,
	/// Anti-aliased clip over the whole layer.
	clip: Option<&'a [u8]>,
	moves: bool,
	animates_fill_color: bool,
	animates_stroke_color: bool,
}

impl GlyphPassContext<'_> {
	fn animated(&self, glyph: &LaidOutGlyph) -> &GlyphEvalTransform {
		animation_of(self.animation, glyph.cluster_index)
	}

	/// Visible glyphs: `(index, layout glyph, prepared glyph, animator result)`.
	fn visible(&self) -> impl Iterator<Item = (usize, &LaidOutGlyph, &PreparedGlyph<'_>, &GlyphEvalTransform)> {
		self.layout
			.glyphs
			.iter()
			.zip(self.glyphs)
			.enumerate()
			.filter_map(|(index, (glyph, prepared))| {
				prepared
					.as_ref()
					.map(|prepared| (index, glyph, prepared, self.animated(glyph)))
			})
	}

	/// Passes 2–4 onto `layer` inside `target` (see the module docs).
	fn composite(&self, layer: &mut TextLayer, target: GlyphTarget) {
		let layout = self.layout;
		let base = self.base;
		// Glyphs that differ in color or gradient placement need the glyph that contributed each
		// pixel's fill coverage. Gradients follow animated glyphs, so moving glyphs need owners too.
		let needs_owner = layout.glyphs.iter().any(|glyph| glyph.fill_color.is_some())
			|| (!base.is_solid() && (base.scope != GradientScope::Block || self.moves))
			|| self.animates_fill_color;
		let mut raster = RasterBuffers::default();
		let size = target.size;
		let mut owner = vec![u32::MAX; if needs_owner { size } else { 0 }];
		// Straight color of every pixel whose coverage comes from a color glyph (else alpha 0).
		let has_colors = self.glyphs.iter().flatten().any(PreparedGlyph::is_colored);
		let mut colors = vec![[0.0_f32; 4]; if has_colors { size } else { 0 }];

		if self.strokes.is_empty() {
			// Fast path: the faded fill alone (max-union), straight onto the layer (through the clip).
			let mut fill_coverage = vec![0_u8; size];
			for (index, _, prepared, animated) in self.visible() {
				let opacity = glyph_opacity(animated);
				prepared.rasterize_fill(target.rect, false, &mut raster, self.masks, |pixel, value, color| {
					let value = fade(value, opacity);
					if value > fill_coverage[pixel] {
						fill_coverage[pixel] = value;
						if needs_owner {
							owner[pixel] = index as u32;
						}
						if has_colors {
							colors[pixel] = color.unwrap_or_default();
						}
					}
				});
			}
			let shade_fill = self.glyph_shader(&owner, &colors);
			target.for_each(|index, pixel, position| {
				let value = fill_coverage[index];
				if value == 0 {
					return;
				}
				let mut amount = f32::from(value) / 255.0;
				if let Some(clip) = self.clip {
					if clip[pixel] == 0 {
						return;
					}
					amount *= f32::from(clip[pixel]) / 255.0;
				}
				blend(&mut layer.pixels[pixel], shade_fill(index, position), amount);
			});
			return;
		}

		// The glyph part `p = max_g o_g·m_g` of every pixel (see the module docs).
		let mut part = vec![0.0_f32; size];
		// Overlapping color glyphs: the one with the most ink shows, as it does without strokes,
		// even if a more translucent one covers more of the pixel. Its ink and its own `o_g·m_g`.
		let mut shown = vec![[0.0_f32; 2]; if has_colors { size } else { 0 }];
		for (index, _, prepared, animated) in self.visible() {
			let opacity = glyph_opacity(animated);
			prepared.rasterize_fill(target.rect, true, &mut raster, self.masks, |pixel, value, color| {
				let p = opacity * f32::from(value) / 255.0;
				let shows = match shown.get_mut(pixel) {
					Some(shown) => {
						let ink = p * color.map_or(1.0, |color| color[3]);
						let shows = ink > shown[0];
						if shows {
							*shown = [ink, p];
							colors[pixel] = color.unwrap_or_default();
						}
						shows
					}
					None => p > part[pixel],
				};
				if shows && needs_owner {
					owner[pixel] = index as u32;
				}
				part[pixel] = part[pixel].max(p);
			});
		}
		let shade_fill = self.glyph_shader(&owner, &colors);

		// A visible glyph fades: strokes are split by every glyph's own opacity against `p`.
		let fades = self.visible().any(|(_, _, _, animated)| glyph_opacity(animated) < 1.0);
		let owners = self.animates_stroke_color;
		// `Center` strokes of fading glyphs split their coverage into the glyph part too.
		let has_center = fades
			&& self
				.strokes
				.iter()
				.any(|stroke| stroke.position == StrokePosition::Center);
		// Several strokes of fading glyphs share the stroke part `q` (the largest group opacity
		// left outside `p`), which needs every stroke's reach before the first is composited: a
		// light pre-pass over the glyph masks, so the stroke layers themselves are built (and
		// their buffers reused) one at a time.
		let mut shared_q: Vec<f32> = Vec::new();
		if fades && self.strokes.len() > 1 {
			shared_q = vec![0.0; size];
			let mut scratch = Vec::new();
			self.accumulate_shared_q(target, &part, &mut shared_q, &mut scratch, &mut raster);
		}
		// One stroke, or no fading glyph: the whole rest `1 − p` is the stroke part.
		let q_at = |index: usize, p: f32| shared_q.get(index).copied().unwrap_or((1.0 - p).max(0.0));

		// `outside` (the stroke part: every stroke) and `inside` (the glyph part: `Center` strokes
		// and the fill) are composited over transparent; the layer below is the backdrop `D` of
		// the final mix, untouched until then.
		let mut outside = vec![[0.0_f32; 4]; size];
		let mut inside = vec![[0.0_f32; 4]; size];
		let passes = match self.evaluated.appearance.paint_order {
			PaintOrder::FillOverStroke => [Pass::Strokes, Pass::Fill],
			PaintOrder::StrokeOverFill => [Pass::Fill, Pass::Strokes],
		};
		for pass in passes {
			match pass {
				Pass::Strokes => {
					// One set of stroke buffers, reused by every stroke and dropped before any
					// later pass.
					let mut buffers = StrokeBuffers::new(size, fades, owners, has_center);
					for stroke in self.strokes {
						if fades {
							self.faded_stroke_layer(stroke, target, &part, &mut buffers, &mut raster);
						} else {
							self.stroke_layer(stroke, target, &mut buffers, &mut raster);
						}
						let center = stroke.position == StrokePosition::Center;
						for (index, p) in part.iter().enumerate() {
							let (outer, inner) = buffers.amounts(index, *p, q_at(index, *p));
							if outer > 0.0 {
								let color = self.stroke_shade(stroke, buffers.outside_owner(index));
								blend(&mut outside[index], color, outer);
							}
							if center && inner > 0.0 {
								let color = self.stroke_shade(stroke, buffers.inside_owner(index));
								blend(&mut inside[index], color, inner);
							}
						}
					}
				}
				Pass::Fill => target.for_each(|index, _, position| {
					let p = part[index];
					if p > 0.0 {
						let amount = shown.get(index).map_or(1.0, |[_, own]| own / p);
						blend(&mut inside[index], shade_fill(index, position), amount);
					}
				}),
			}
		}

		// `p·I + q·O + (1 − p·I_a − q·O_a)·D`, then through the clip.
		target.for_each(|index, pixel, _| {
			let (p, stroke) = (part[index], outside[index]);
			if p <= 0.0 && stroke[3] <= 0.0 {
				return;
			}
			let q = q_at(index, p);
			let glyph = inside[index];
			let backdrop = &mut layer.pixels[pixel];
			let keep = (1.0 - p * glyph[3] - q * stroke[3]).max(0.0);
			let clip = self.clip.map_or(1.0, |clip| f32::from(clip[pixel]) / 255.0);
			for channel in 0..4 {
				let mixed = p * glyph[channel] + q * stroke[channel] + keep * backdrop[channel];
				backdrop[channel] += (mixed - backdrop[channel]) * clip;
			}
		});
	}

	/// Static (no glyph fades) stroke layer: every glyph's stroke coverage max-unioned, composited
	/// at full coverage outside and (`Center`) inside the glyphs.
	fn stroke_layer(
		&self,
		stroke: &StrokePass,
		target: GlyphTarget,
		buffers: &mut StrokeBuffers,
		raster: &mut RasterBuffers,
	) {
		buffers.clear();
		let StrokeBuffers {
			coverage,
			outside_owner,
			..
		} = buffers;
		let track_owner = self.animates_stroke_color;
		for (index, _, prepared, animated) in self.visible() {
			if !stroke.draws(animated) {
				continue;
			}
			for shape in stroke.shapes(animated) {
				prepared.rasterize(
					shape,
					stroke.shift,
					target.rect,
					target.rect,
					raster,
					self.masks,
					|pixel, value| {
						if value > coverage[pixel] {
							coverage[pixel] = value;
							if track_owner {
								outside_owner[pixel] = index as u32;
							}
						}
					},
				);
			}
		}
	}

	/// Rasterizes the stroke (and drop silhouette) of one glyph into `scratch` over the glyph's
	/// stroke reach inside the target, returning that reach (`None`: nothing to draw).
	fn glyph_stroke_coverage(
		&self,
		stroke: &StrokePass,
		target: GlyphTarget,
		prepared: &PreparedGlyph<'_>,
		animated: &GlyphEvalTransform,
		scratch: &mut Vec<u8>,
		raster: &mut RasterBuffers,
	) -> Option<[i32; 4]> {
		if !stroke.draws(animated) {
			return None;
		}
		let area = stroke
			.shapes(animated)
			.map(|shape| prepared.reach_rect(shape, stroke.shift))
			.reduce(union)
			.and_then(|reach| intersect(reach, target.rect))?;
		scratch.clear();
		scratch.resize((area[2] - area[0]) as usize * (area[3] - area[1]) as usize, 0);
		for shape in stroke.shapes(animated) {
			prepared.rasterize(shape, stroke.shift, area, area, raster, self.masks, |pixel, value| {
				scratch[pixel] = scratch[pixel].max(value);
			});
		}
		Some(area)
	}

	/// Shared stroke part `q` of several strokes of fading glyphs: the largest `(o_g − p)⁺` of
	/// every glyph whose stroke (any of them) touches the pixel, clamped to the rest `1 − p`.
	/// Only one glyph's coverage (`scratch`) is held at a time.
	fn accumulate_shared_q(
		&self,
		target: GlyphTarget,
		part: &[f32],
		shared_q: &mut [f32],
		scratch: &mut Vec<u8>,
		raster: &mut RasterBuffers,
	) {
		for stroke in self.strokes {
			for (_, _, prepared, animated) in self.visible() {
				let Some(area) = self.glyph_stroke_coverage(stroke, target, prepared, animated, scratch, raster) else {
					continue;
				};
				let opacity = glyph_opacity(animated);
				let area_width = (area[2] - area[0]) as usize;
				for (row_index, row) in scratch.chunks_exact(area_width).enumerate() {
					let row_start = target.index([area[0], area[1] + row_index as i32]);
					for (column, value) in row.iter().enumerate() {
						if *value == 0 {
							continue;
						}
						let pixel = row_start + column;
						let rest = (opacity - part[pixel]).max(0.0);
						if rest > shared_q[pixel] {
							shared_q[pixel] = rest;
						}
					}
				}
			}
		}
		for (q, p) in shared_q.iter_mut().zip(part) {
			*q = q.min(1.0 - p).max(0.0);
		}
	}

	/// Stroke layer with fading glyphs. Each glyph `g` (opacity `o_g`) splits its un-faded stroke
	/// coverage `s` (with its drop silhouette) against the pixel's glyph part `p`: `s·(o_g − p)⁺`
	/// lies in the stroke part and, for `Center` strokes, `s·min(o_g, p)` in the glyph part. Inside
	/// any fill as opaque as the glyph itself (its own, or a neighbour's under a uniform fade)
	/// nothing is left outside, so a stroke never shows through a fading fill, while a nearly
	/// invisible neighbour (`p ≈ 0`) leaves the stroke whole.
	fn faded_stroke_layer(
		&self,
		stroke: &StrokePass,
		target: GlyphTarget,
		part: &[f32],
		buffers: &mut StrokeBuffers,
		raster: &mut RasterBuffers,
	) {
		buffers.clear();
		// The glyph part buffers exist only when some stroke is `Center`.
		let center = stroke.position == StrokePosition::Center && !buffers.inside_cov.is_empty();
		let track_owner = self.animates_stroke_color;
		let mut scratch = std::mem::take(&mut buffers.scratch);
		for (index, _, prepared, animated) in self.visible() {
			let Some(area) = self.glyph_stroke_coverage(stroke, target, prepared, animated, &mut scratch, raster)
			else {
				continue;
			};
			let area_width = (area[2] - area[0]) as usize;
			let opacity = glyph_opacity(animated);
			for (row_index, row) in scratch.chunks_exact(area_width).enumerate() {
				let row_start = target.index([area[0], area[1] + row_index as i32]);
				for (column, value) in row.iter().enumerate() {
					if *value == 0 {
						continue;
					}
					let pixel = row_start + column;
					let s = f32::from(*value) / 255.0;
					let p = part[pixel];
					let rest = (opacity - p).max(0.0);
					let outside = s * rest;
					if outside > buffers.outside_cov[pixel] {
						buffers.outside_cov[pixel] = outside;
						if track_owner {
							buffers.outside_owner[pixel] = index as u32;
						}
					}
					if center && p > 0.0 {
						let inside = s * opacity.min(p);
						if inside > buffers.inside_cov[pixel] {
							buffers.inside_cov[pixel] = inside;
							if track_owner {
								buffers.inside_owner[pixel] = index as u32;
							}
						}
					}
				}
			}
		}
		buffers.scratch = scratch;
	}

	/// Premultiplied stroke color of the glyph `owner` (animated stroke colors).
	fn stroke_shade(&self, stroke: &StrokePass, owner: Option<u32>) -> [f32; 4] {
		let glyph = owner.and_then(|owner| self.layout.glyphs.get(owner as usize));
		match glyph.map(|glyph| self.animated(glyph)) {
			Some(animated) if animated.stroke_color.is_some() => premultiply(animated.apply_stroke_color(stroke.color)),
			_ => premultiply(stroke.color),
		}
	}

	/// Premultiplied color of the glyph interior at target pixel `index`: the fill, or for a
	/// color glyph's pixel (`colors`, straight) what [`ColorGlyphPaint`] makes of both.
	fn glyph_shader<'s>(
		&'s self,
		owner: &'s [u32],
		colors: &'s [[f32; 4]],
	) -> impl Fn(usize, [i32; 2]) -> [f32; 4] + 's {
		let fill = self.fill_shader(owner);
		let paint = self.evaluated.appearance.color_glyphs.paint;
		move |index: usize, position: [i32; 2]| {
			let fill = fill(index, position);
			match colors.get(index) {
				Some([r, g, b, alpha]) if *alpha > 0.0 => {
					let [red, green, blue, opacity] = fill.map(|value| value * alpha);
					match paint {
						ColorGlyphPaint::Font => [r * opacity, g * opacity, b * opacity, opacity],
						ColorGlyphPaint::Multiply => [r * red, g * green, b * blue, opacity],
						ColorGlyphPaint::Fill => [red, green, blue, opacity],
					}
				}
				_ => fill,
			}
		}
	}

	/// Premultiplied fill color of target pixel `index` at canvas pixel `[x, y]`, from the glyph
	/// that owns the pixel's fill coverage.
	fn fill_shader<'s>(&'s self, owner: &'s [u32]) -> impl Fn(usize, [i32; 2]) -> [f32; 4] + 's {
		let layout = self.layout;
		let base = self.base;
		let appearance = &self.evaluated.appearance;
		let solid = base.is_solid().then(|| base.sample(&layout.layout_bounds, [0.0, 0.0]));
		let solid_straight = match &appearance.fill {
			FillStyle::Solid(color) => Some(*color),
			_ => None,
		};
		// Animated layer px → layer px of the glyph at rest, so gradients stick to moving glyphs.
		let rest: Vec<Affine> = match self.animation {
			Some(clusters) if self.moves && !base.is_solid() => clusters
				.iter()
				.map(|animated| animated.matrix.inverse().unwrap_or(Affine::IDENTITY))
				.collect(),
			_ => Vec::new(),
		};
		move |index: usize, [x, y]: [i32; 2]| {
			let glyph = owner.get(index).and_then(|owner| layout.glyphs.get(*owner as usize));
			let animated = glyph.map_or(&GlyphEvalTransform::IDENTITY, |glyph| self.animated(glyph));
			if let Some(color) = glyph.and_then(|glyph| glyph.fill_color) {
				return premultiply(animated.apply_fill_color(color));
			}
			if let Some(solid) = solid {
				return match (animated.fill_color, solid_straight) {
					(Some(_), Some(straight)) => premultiply(animated.apply_fill_color(straight)),
					_ => solid,
				};
			}
			let bounds = match (base.scope, glyph) {
				(GradientScope::PerLine, Some(glyph)) => layout
					.lines
					.get(glyph.line_index)
					.map_or(layout.layout_bounds, |line| line.bounds),
				(GradientScope::PerGlyph, Some(glyph)) => layout
					.clusters
					.get(glyph.cluster_index)
					.map_or(layout.layout_bounds, |cluster| cluster.bounds),
				_ => layout.layout_bounds,
			};
			let mut point = self.map.local(x, y);
			if let Some(rest) = glyph.and_then(|glyph| rest.get(glyph.cluster_index)) {
				point = rest.apply(point);
			}
			let color = base.sample(&bounds, point);
			if animated.fill_color.is_some() {
				premultiply(animated.apply_fill_color(unpremultiply(color)))
			} else {
				color
			}
		}
	}
}

/// Working memory of one stroke layer, over the glyph target rect.
struct StrokeBuffers {
	/// Fading glyphs: the buffers hold `outside_cov` / `inside_cov`, else `coverage`.
	faded: bool,
	/// Static strokes: max-unioned coverage.
	coverage: Vec<u8>,
	/// Fading glyphs: coverage in the stroke / glyph part, `0..=1`, group opacity included. The
	/// glyph part (`inside_*`) is allocated only when some stroke is `Center`.
	outside_cov: Vec<f32>,
	inside_cov: Vec<f32>,
	/// Glyph that contributed each pixel (animated stroke colors only).
	outside_owner: Vec<u32>,
	inside_owner: Vec<u32>,
	/// One glyph's stroke (and silhouette) coverage over its own reach.
	scratch: Vec<u8>,
	/// A stroke layer has been written since allocation (fresh buffers need no clearing).
	dirty: bool,
}

impl StrokeBuffers {
	/// `inside`: allocate the glyph part buffers (fading glyphs with a `Center` stroke).
	fn new(size: usize, faded: bool, owners: bool, inside: bool) -> Self {
		let inside = faded && inside;
		Self {
			faded,
			coverage: vec![0; if faded { 0 } else { size }],
			outside_cov: vec![0.0; if faded { size } else { 0 }],
			inside_cov: vec![0.0; if inside { size } else { 0 }],
			outside_owner: vec![u32::MAX; if owners { size } else { 0 }],
			inside_owner: vec![u32::MAX; if owners && inside { size } else { 0 }],
			scratch: Vec::new(),
			dirty: false,
		}
	}

	/// Resets the buffers for the next stroke layer (a no-op on fresh buffers).
	fn clear(&mut self) {
		if self.dirty {
			self.coverage.fill(0);
			self.outside_cov.fill(0.0);
			self.inside_cov.fill(0.0);
			self.outside_owner.fill(u32::MAX);
			self.inside_owner.fill(u32::MAX);
		}
		self.dirty = true;
	}

	/// Source-over amounts `(outside, inside)` of target pixel `index` whose glyph part is `p`
	/// and stroke part `q`: coverage conditional on its part.
	#[inline]
	fn amounts(&self, index: usize, p: f32, q: f32) -> (f32, f32) {
		if !self.faded {
			let amount = f32::from(self.coverage[index]) / 255.0;
			return (amount, if p > 0.0 { amount } else { 0.0 });
		}
		let outside = self.outside_cov[index];
		let inside = self.inside_cov.get(index).copied().unwrap_or(0.0);
		(
			if outside > 0.0 && q > PART_EPSILON {
				(outside / q).min(1.0)
			} else {
				0.0
			},
			if inside > 0.0 && p > PART_EPSILON {
				(inside / p).min(1.0)
			} else {
				0.0
			},
		)
	}

	fn outside_owner(&self, index: usize) -> Option<u32> {
		self.outside_owner.get(index).copied()
	}

	fn inside_owner(&self, index: usize) -> Option<u32> {
		if self.faded {
			self.inside_owner.get(index).copied()
		} else {
			self.outside_owner.get(index).copied()
		}
	}
}

/// Smallest glyph / stroke part a conditional stroke coverage is divided by.
const PART_EPSILON: f32 = 1e-6;

/// Grows `ink` to include `rect`.
fn grow(ink: &mut Option<Rect>, rect: Rect) {
	*ink = Some(ink.map_or(rect, |ink| ink.union(&rect)));
}

/// The animator result of `cluster`; the identity without animators.
fn animation_of(animation: Option<&[GlyphEvalTransform]>, cluster: usize) -> &GlyphEvalTransform {
	animation
		.and_then(|clusters| clusters.get(cluster))
		.unwrap_or(&GlyphEvalTransform::IDENTITY)
}

/// Text color for the parts a color font draws in it: the glyph's fill, opaque (its opacity
/// applies to the whole glyph) and at the middle of a gradient. Multiplied glyphs get the fill
/// afterwards, so theirs is white.
fn foreground_color(glyph: &LaidOutGlyph, animated: &GlyphEvalTransform, evaluated: &EvaluatedText) -> [f32; 4] {
	let appearance = &evaluated.appearance;
	if appearance.color_glyphs.paint != ColorGlyphPaint::Font {
		return WHITE;
	}
	let fill = glyph.fill_color.unwrap_or_else(|| appearance.fill.sample(0.5));
	let [r, g, b, _] = animated.apply_fill_color(fill);
	[r, g, b, 1.0]
}

/// Animated opacity factor, `0..=1`.
fn glyph_opacity(animated: &GlyphEvalTransform) -> f32 {
	if animated.opacity.is_finite() {
		animated.opacity.clamp(0.0, 1.0)
	} else {
		0.0
	}
}

/// `value` coverage scaled by `opacity` (`0..=1`).
#[inline]
fn fade(value: u8, opacity: f32) -> u8 {
	if opacity >= 1.0 {
		value
	} else {
		(f32::from(value) * opacity + 0.5) as u8
	}
}

/// Premultiplied → straight RGBA (transparent black for zero alpha).
fn unpremultiply(color: [f32; 4]) -> [f32; 4] {
	if color[3] <= 0.0 {
		return [0.0; 4];
	}
	[color[0] / color[3], color[1] / color[3], color[2] / color[3], color[3]]
}

#[derive(Debug, Clone, Copy)]
enum Pass {
	Strokes,
	Fill,
}

fn finite_or_zero(value: f32) -> f32 {
	if value.is_finite() { value } else { 0.0 }
}

/// Calls `visit(index, layer px)` for every pixel of `area` inside the layer `rect`.
fn for_each_pixel(map: &ScreenMap, rect: [i32; 4], area: [i32; 4], mut visit: impl FnMut(usize, [f32; 2])) {
	let Some([x0, y0, x1, y1]) = intersect(area, rect) else {
		return;
	};
	let width = (rect[2] - rect[0]) as usize;
	for y in y0..y1 {
		let row = (y - rect[1]) as usize * width;
		for x in x0..x1 {
			visit(row + (x - rect[0]) as usize, map.local(x, y));
		}
	}
}

fn union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
	[a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Source-over of the premultiplied `color` at `amount` (`0..=1`) coverage onto `pixel`.
#[inline]
fn blend(pixel: &mut [f32; 4], color: [f32; 4], amount: f32) {
	let keep = 1.0 - color[3] * amount;
	for channel in 0..4 {
		pixel[channel] = color[channel] * amount + pixel[channel] * keep;
	}
}

/// Source-over of `shade(index, canvas pixel)` (premultiplied) through `coverage` (and `clip`)
/// onto the layer.
fn paint(
	layer: &mut TextLayer,
	coverage: &[u8],
	clip: Option<&[u8]>,
	mut shade: impl FnMut(usize, [i32; 2]) -> [f32; 4],
) {
	let (left, top, width) = (layer.left, layer.top, layer.width as usize);
	for (index, (pixel, coverage)) in layer.pixels.iter_mut().zip(coverage).enumerate() {
		if *coverage == 0 {
			continue;
		}
		let mut amount = f32::from(*coverage) / 255.0;
		if let Some(clip) = clip {
			if clip[index] == 0 {
				continue;
			}
			amount *= f32::from(clip[index]) / 255.0;
		}
		let position = [left + (index % width) as i32, top + (index / width) as i32];
		let color = shade(index, position);
		let keep = 1.0 - color[3] * amount;
		for channel in 0..4 {
			pixel[channel] = color[channel] * amount + pixel[channel] * keep;
		}
	}
}

/// Clusters drawn with ink (not whitespace, at least one glyph).
fn has_ink(cluster: &LaidOutCluster) -> bool {
	!cluster.is_whitespace && !cluster.glyph_range.is_empty()
}

/// Background boxes in layer px, padding applied.
///
/// `Block`: the area box (area text) or the union of the non-empty lines (point text).
/// `PerLine`: every non-empty line box.
fn background_boxes(layout: &TextLayout, evaluated: &EvaluatedText) -> Vec<Rect> {
	let background = &evaluated.appearance.background;
	let visible = background.color[3] > 0.0 || (background.border_width > 0.0 && background.border_color[3] > 0.0);
	if !background.enabled || !visible {
		return Vec::new();
	}
	let content = layout.lines.iter().filter(|line| {
		layout
			.clusters
			.get(line.cluster_range.clone())
			.is_some_and(|clusters| clusters.iter().any(has_ink))
	});
	let boxes: Vec<Rect> = match background.scope {
		BackgroundScope::Block => {
			if matches!(evaluated.paragraph.box_mode, BoxMode::Area { .. }) {
				vec![layout.layout_bounds]
			} else {
				content
					.map(|line| line.bounds)
					.reduce(|a, b| a.union(&b))
					.into_iter()
					.collect()
			}
		}
		BackgroundScope::PerLine => content.map(|line| line.bounds).collect(),
	};
	let [top, right, bottom, left] = background.padding.map(finite_or_zero);
	boxes
		.into_iter()
		.map(|rect| {
			Rect::new(
				rect.min_x - left,
				rect.min_y - top,
				rect.max_x + right,
				rect.max_y + bottom,
			)
		})
		.filter(|rect| !rect.is_empty())
		.collect()
}

/// Underline / strikethrough segments in layer px.
///
/// Per line (leading / trailing whitespace excluded), contiguous clusters with the same
/// decoration kind, thickness and color merge into one segment. Positions use the line's
/// metrics so a segment stays straight across style changes:
///
/// * horizontal: underline centered `0.12 em` below the baseline, strikethrough
///   `0.35 · ascent` above it;
/// * vertical: underline as a side line (傍線) just right of the column, strikethrough on the
///   column's center axis.
///
/// Thickness is [`TextDecoration::thickness`] or `max(em / 14, 1)` px (`em`: the largest font
/// size on the line); color is [`TextDecoration::color`], else the cluster's fill override,
/// else the layer fill.
///
/// With `animation`, every cluster's slice of the line follows its animator: its inline extent
/// and block offset are those of its baseline / center axis span through the animated matrix,
/// and it is weighted by the cluster's opacity (whitespace by the smaller opacity of its
/// neighbors too, so a gap is only decorated between visible characters). Clusters merge only
/// with equal opacity and block offset; fully transparent clusters are not decorated. Only the
/// `selection` is decorated (the rest of the line belongs to other paint nodes).
///
/// [`TextDecoration::thickness`]: nade_typography::model::style::TextDecoration::thickness
/// [`TextDecoration::color`]: nade_typography::model::style::TextDecoration::color
fn decoration_segments(
	layout: &TextLayout,
	base: &Shader,
	animation: Option<&[GlyphEvalTransform]>,
	selection: &ClusterSelection,
) -> Vec<DecorationSegment> {
	#[derive(Clone, Copy, PartialEq)]
	enum Kind {
		Underline,
		Strikethrough,
	}
	/// A run of decorated clusters along the inline axis.
	#[derive(Clone, Copy, PartialEq)]
	struct Run {
		start: f32,
		end: f32,
		thickness: f32,
		paint: DecorationPaint,
		opacity: f32,
		/// Block axis offset, layer px.
		shift: f32,
	}
	impl Run {
		fn joins(&self, next: &Self) -> bool {
			self.thickness == next.thickness
				&& self.paint == next.paint
				&& self.opacity == next.opacity
				&& self.shift == next.shift
		}
	}
	let vertical = layout.writing_mode.is_vertical();
	let mut segments = Vec::new();
	let mut opacities: Vec<f32> = Vec::new();
	for line in &layout.lines {
		let Some(clusters) = layout.clusters.get(line.cluster_range.clone()) else {
			continue;
		};
		let (Some(first), Some(last)) = (
			clusters.iter().position(|cluster| !cluster.is_whitespace),
			clusters.iter().rposition(|cluster| !cluster.is_whitespace),
		) else {
			continue;
		};
		let visible = &clusters[first..=last];
		if !visible.iter().any(|cluster| cluster.decoration.is_visible()) {
			continue;
		}
		let em = visible.iter().map(|cluster| cluster.font_size).fold(0.0_f32, f32::max);
		if em <= 0.0 {
			continue;
		}
		let fill_bounds = match base.scope {
			GradientScope::Block => layout.layout_bounds,
			GradientScope::PerLine | GradientScope::PerGlyph => line.bounds,
		};
		let block = line.baseline_or_center;
		let first_index = line.cluster_range.start + first;
		let animated = |offset: usize| animation_of(animation, first_index + offset);
		if animation.is_some() {
			opacities.clear();
			opacities.extend((0..visible.len()).map(|offset| glyph_opacity(animated(offset))));
			// Whitespace: never more opaque than the ink on either side.
			let mut previous = 1.0_f32;
			for (offset, cluster) in visible.iter().enumerate() {
				if cluster.is_whitespace {
					opacities[offset] = opacities[offset].min(previous);
				} else {
					previous = opacities[offset];
				}
			}
			let mut next = 1.0_f32;
			for (offset, cluster) in visible.iter().enumerate().rev() {
				if cluster.is_whitespace {
					opacities[offset] = opacities[offset].min(next);
				} else {
					next = opacities[offset];
				}
			}
		}
		for kind in [Kind::Underline, Kind::Strikethrough] {
			let mut current: Option<Run> = None;
			let mut flush = |run: Option<Run>| {
				let Some(run) = run else {
					return;
				};
				let half = run.thickness * 0.5;
				let rect = match (vertical, kind) {
					(false, Kind::Underline) => {
						let center = block + em * UNDERLINE_OFFSET_EM + run.shift;
						Rect::new(run.start, center - half, run.end, center + half)
					}
					(false, Kind::Strikethrough) => {
						let center = block - line.ascent * STRIKETHROUGH_ASCENT + run.shift;
						Rect::new(run.start, center - half, run.end, center + half)
					}
					(true, Kind::Underline) => {
						let center = -block + line.ascent + run.thickness * 0.6 + run.shift;
						Rect::new(center - half, run.start, center + half, run.end)
					}
					(true, Kind::Strikethrough) => {
						let center = -block + run.shift;
						Rect::new(center - half, run.start, center + half, run.end)
					}
				};
				if !rect.is_empty() && run.opacity > 0.0 {
					segments.push(DecorationSegment {
						rect,
						paint: run.paint,
						opacity: run.opacity,
					});
				}
			};
			for (offset, cluster) in visible.iter().enumerate() {
				let decoration = cluster.decoration;
				let enabled = match kind {
					Kind::Underline => decoration.underline,
					Kind::Strikethrough => decoration.strikethrough,
				};
				let opacity = opacities.get(offset).copied().unwrap_or(1.0);
				let selected = selection.contains(first_index + offset);
				let item = (enabled && opacity > 0.0 && selected).then(|| {
					let thickness = if decoration.thickness.is_finite() && decoration.thickness > 0.0 {
						decoration.thickness
					} else {
						(em / 14.0).max(1.0)
					};
					let color = decoration.color.or_else(|| {
						layout
							.glyphs
							.get(cluster.glyph_range.start)
							.filter(|_| !cluster.glyph_range.is_empty())
							.and_then(|glyph| glyph.fill_color)
					});
					let paint = match color {
						Some(color) => DecorationPaint::Solid(premultiply(color)),
						None if base.is_solid() => DecorationPaint::Solid(base.sample(&fill_bounds, [0.0, 0.0])),
						None => DecorationPaint::Fill { bounds: fill_bounds },
					};
					let bounds = cluster.bounds;
					let (start, end, shift) = if animation.is_none() {
						if vertical {
							(bounds.min_y, bounds.max_y, 0.0)
						} else {
							(bounds.min_x, bounds.max_x, 0.0)
						}
					} else {
						// The cluster's span on the baseline / center axis, animated.
						let matrix = animated(offset).matrix;
						if vertical {
							let axis = -block;
							let [from, to] =
								[[axis, bounds.min_y], [axis, bounds.max_y]].map(|point| matrix.apply(point));
							(from[1].min(to[1]), from[1].max(to[1]), (from[0] + to[0]) * 0.5 - axis)
						} else {
							let [from, to] =
								[[bounds.min_x, block], [bounds.max_x, block]].map(|point| matrix.apply(point));
							(from[0].min(to[0]), from[0].max(to[0]), (from[1] + to[1]) * 0.5 - block)
						}
					};
					Run {
						start,
						end,
						thickness,
						paint,
						opacity,
						shift,
					}
				});
				current = match (current, item) {
					(Some(current), Some(next)) if current.joins(&next) => Some(Run {
						start: current.start.min(next.start),
						end: current.end.max(next.end),
						..current
					}),
					(current, next) => {
						flush(current);
						next
					}
				};
			}
			flush(current);
		}
	}
	segments
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_typography::font_catalog::FontCatalog;
	use nade_typography::layout::layout_text;
	use nade_typography::model::appearance::{
		BLACK, FillStyle, GradientStop, StrokeJoin, TextAppearance, TextBackground, TextStroke, WHITE,
	};
	use nade_typography::model::document::TextDocument;
	use nade_typography::model::paragraph::{LineHeightMode, OverflowMode, WritingMode};
	use nade_typography::model::style::TextDecoration;

	const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
	const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
	const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

	struct Rendered {
		layout: TextLayout,
		layer: TextLayer,
		matrix: Affine,
	}

	impl Rendered {
		fn at(&self, x: i32, y: i32) -> [f32; 4] {
			self.layer.pixel(x, y)
		}

		/// Canvas pixel whose center is the layer px `point`.
		fn canvas(&self, point: [f32; 2]) -> [i32; 2] {
			let [x, y] = self.matrix.apply(point);
			[x.floor() as i32, y.floor() as i32]
		}

		/// Pixels of the row `y` with at least `alpha`.
		fn row(&self, y: i32, alpha: f32) -> Vec<i32> {
			let [left, _, right, _] = self.layer.rect();
			(left..right).filter(|x| self.at(*x, y)[3] >= alpha).collect()
		}

		fn total_alpha(&self) -> f32 {
			self.layer.pixels.iter().map(|pixel| pixel[3]).sum()
		}
	}

	/// Renders `document` with the layout centered on a `size × size` canvas.
	fn render(document: &TextDocument, size: u32) -> Rendered {
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		let center = layout.layout_bounds.center();
		let matrix = Affine::translate(size as f32 * 0.5 - center[0], size as f32 * 0.5 - center[1]);
		let layer = render_text_layer(&layout, &evaluated, &matrix, [size, size]).expect("layer");
		Rendered { layout, layer, matrix }
	}

	fn document(text: &str, size: f32, appearance: TextAppearance) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.default_style.font_size = size;
		document.appearance = appearance;
		document
	}

	fn stroke(color: [f32; 4], width: f32) -> TextStroke {
		TextStroke {
			color,
			width,
			..TextStroke::default()
		}
	}

	/// Middle row of the first glyph's ink and the `[first, last]` opaque columns of its stem.
	fn stem(rendered: &Rendered) -> (i32, i32, i32) {
		let glyph = &rendered.layout.glyphs[0];
		let ink = nade_typography::layout::glyph_ink_bounds(glyph).unwrap();
		let [_, y] = rendered.canvas(ink.center());
		let row = rendered.row(y, 0.5);
		let first = row[0];
		let mut last = first;
		while row.contains(&(last + 1)) {
			last += 1;
		}
		(y, first, last)
	}

	fn is_close(pixel: [f32; 4], expected: [f32; 4]) -> bool {
		pixel
			.iter()
			.zip(expected)
			.all(|(value, expected)| (value - expected).abs() < 0.1)
	}

	/// Fading glyphs without a `Center` stroke never allocate the glyph part buffers, and reading
	/// them yields no inside coverage.
	#[test]
	fn stroke_buffers_allocate_the_glyph_part_only_for_center_strokes() {
		let mut buffers = StrokeBuffers::new(16, true, true, false);
		assert!(buffers.inside_cov.is_empty() && buffers.inside_owner.is_empty());
		assert_eq!(buffers.outside_cov.len(), 16);
		buffers.outside_cov[3] = 0.5;
		assert_eq!(buffers.amounts(3, 0.5, 0.5), (1.0, 0.0));
		assert_eq!(buffers.inside_owner(3), None);

		let buffers = StrokeBuffers::new(16, true, true, true);
		assert_eq!(buffers.inside_cov.len(), 16);
		assert_eq!(buffers.inside_owner.len(), 16);
		// Static strokes never use the faded buffers.
		let buffers = StrokeBuffers::new(16, false, false, true);
		assert!(buffers.outside_cov.is_empty() && buffers.inside_cov.is_empty());
		assert_eq!(buffers.coverage.len(), 16);
	}

	/// Fresh stroke buffers are not cleared again; reused ones are reset between stroke layers.
	#[test]
	fn stroke_buffers_clear_only_when_dirty() {
		let mut buffers = StrokeBuffers::new(4, true, true, true);
		assert!(!buffers.dirty);
		buffers.clear();
		assert!(buffers.dirty);
		buffers.outside_cov[1] = 0.25;
		buffers.inside_cov[2] = 0.75;
		buffers.outside_owner[1] = 7;
		buffers.inside_owner[2] = 9;
		buffers.clear();
		assert!(
			buffers
				.outside_cov
				.iter()
				.chain(&buffers.inside_cov)
				.all(|value| *value == 0.0)
		);
		assert!(
			buffers
				.outside_owner
				.iter()
				.chain(&buffers.inside_owner)
				.all(|owner| *owner == u32::MAX)
		);
	}

	#[test]
	fn multi_strokes_stack_outermost_at_the_back() {
		let plain = render(&document("I", 160.0, TextAppearance::default()), 320);
		let (y, edge, right) = stem(&plain);
		assert!(right - edge > 6, "stem too thin: {edge}..{right}");

		let appearance = TextAppearance {
			// Earlier strokes are on top: red is the inner ring, blue the outer one.
			strokes: vec![stroke(RED, 3.0), stroke(BLUE, 8.0)],
			..TextAppearance::default()
		};
		let stroked = render(&document("I", 160.0, appearance), 320);
		assert_eq!(stroked.matrix, plain.matrix);
		assert!(is_close(stroked.at((edge + right) / 2, y), WHITE), "center is the fill");
		assert!(is_close(stroked.at(edge - 2, y), RED), "{:?}", stroked.at(edge - 2, y));
		assert!(is_close(stroked.at(edge - 6, y), BLUE), "{:?}", stroked.at(edge - 6, y));
		assert!(is_close(stroked.at(right + 6, y), BLUE));
		assert_eq!(stroked.at(edge - 12, y), [0.0; 4]);
	}

	#[test]
	fn outside_stroke_never_tints_the_glyph_interior() {
		let plain = render(&document("I", 160.0, TextAppearance::default()), 320);
		let (y, edge, right) = stem(&plain);
		for paint_order in [PaintOrder::FillOverStroke, PaintOrder::StrokeOverFill] {
			let appearance = TextAppearance {
				fill: FillStyle::Solid([1.0, 1.0, 1.0, 0.5]),
				strokes: vec![stroke(RED, 6.0)],
				paint_order,
				..TextAppearance::default()
			};
			let rendered = render(&document("I", 160.0, appearance), 320);
			for x in edge + 1..right {
				let pixel = rendered.at(x, y);
				assert!(
					(pixel[0] - pixel[1]).abs() < 0.02 && (pixel[3] - 0.5).abs() < 0.02,
					"{paint_order:?} x={x}: {pixel:?}"
				);
			}
			assert!(is_close(rendered.at(edge - 4, y), RED));
		}
	}

	/// Pixels the plain (unstroked, opaque) glyphs touch, with their fill coverage.
	fn fill_pixels(plain: &Rendered) -> Vec<([i32; 2], f32)> {
		let [left, top, right, bottom] = plain.layer.rect();
		(top..bottom)
			.flat_map(|y| (left..right).map(move |x| [x, y]))
			.map(|[x, y]| ([x, y], plain.at(x, y)[3]))
			.filter(|(_, coverage)| *coverage > 0.0)
			.collect()
	}

	#[test]
	fn outside_stroke_meets_the_fill_edge_without_a_halo() {
		let plain = render(&document("O", 96.0, TextAppearance::default()), 240);
		let pixels = fill_pixels(&plain);
		let edge = pixels.iter().filter(|(_, coverage)| *coverage < 0.99).count();
		assert!(edge > 50, "the O has anti-aliased edges: {edge}");
		for paint_order in [PaintOrder::FillOverStroke, PaintOrder::StrokeOverFill] {
			// Opaque fill and stroke: alpha 1 everywhere inside fill ∪ stroke, edges included.
			let appearance = TextAppearance {
				strokes: vec![stroke(RED, 6.0)],
				paint_order,
				..TextAppearance::default()
			};
			let rendered = render(&document("O", 96.0, appearance), 240);
			assert_eq!(rendered.matrix, plain.matrix);
			let dropped: Vec<_> = pixels
				.iter()
				.filter(|([x, y], _)| rendered.at(*x, *y)[3] < 0.99)
				.map(|([x, y], coverage)| ([*x, *y], *coverage, rendered.at(*x, *y)))
				.collect();
			assert!(
				dropped.is_empty(),
				"{paint_order:?}: halo at {:?}",
				&dropped[..dropped.len().min(5)]
			);
			// Edge pixels are exactly fill · f + stroke · (1 − f).
			for ([x, y], coverage) in &pixels {
				let pixel = rendered.at(*x, *y);
				assert!(
					(pixel[1] - coverage).abs() < 0.03,
					"{paint_order:?}: {pixel:?} at fill {coverage}"
				);
			}

			// Multiple strokes: the outer (blue) one never shows at the fill edge, the inner (red)
			// one meets the fill at full alpha.
			let appearance = TextAppearance {
				strokes: vec![stroke(RED, 3.0), stroke(BLUE, 8.0)],
				paint_order,
				..TextAppearance::default()
			};
			let stacked = render(&document("O", 96.0, appearance), 240);
			for ([x, y], _) in &pixels {
				let pixel = stacked.at(*x, *y);
				assert!(pixel[3] > 0.99, "{paint_order:?} at {x},{y}: {pixel:?}");
				// White fill adds as much blue as green; a blue stroke would add more.
				assert!(
					pixel[2] <= pixel[1] + 0.01,
					"{paint_order:?}: blue bleeds to the fill edge {pixel:?}"
				);
			}

			// Semi-transparent fill: the edge is the disjoint sum `stroke · (1 − f) + fill · f`
			// and the stroke never shows behind the interior.
			let appearance = TextAppearance {
				fill: FillStyle::Solid([0.0, 1.0, 0.0, 0.5]),
				strokes: vec![stroke(RED, 6.0)],
				paint_order,
				..TextAppearance::default()
			};
			let translucent = render(&document("O", 96.0, appearance), 240);
			for ([x, y], coverage) in &pixels {
				let pixel = translucent.at(*x, *y);
				let expected = [1.0 - coverage, 0.5 * coverage, 0.0, 1.0 - 0.5 * coverage];
				assert!(
					pixel
						.iter()
						.zip(expected)
						.all(|(value, expected)| (value - expected).abs() < 0.03),
					"{paint_order:?} at {x},{y} (fill {coverage}): {pixel:?} != {expected:?}"
				);
			}
		}
	}

	#[test]
	fn offset_outside_stroke_is_a_solid_silhouette() {
		let plain = render(&document("I", 160.0, TextAppearance::default()), 320);
		let (y, left, right) = stem(&plain);
		let appearance = TextAppearance {
			strokes: vec![TextStroke {
				offset: [12.0, 0.0],
				..stroke(RED, 3.0)
			}],
			..TextAppearance::default()
		};
		let rendered = render(&document("I", 160.0, appearance), 320);
		// The un-moved glyph stays pure fill: the silhouette is punched out behind it.
		for x in left + 1..right {
			assert!(is_close(rendered.at(x, y), WHITE), "x={x}: {:?}", rendered.at(x, y));
		}
		// The moved glyph is solid (fill ∪ stroke), not a hollow double ring.
		for x in right + 1..=right + 13 {
			assert!(is_close(rendered.at(x, y), RED), "x={x}: {:?}", rendered.at(x, y));
		}
		assert_eq!(rendered.at(right + 20, y), [0.0; 4]);
		// Left of the glyph: the moved silhouette starts 12 px right of its stroke, i.e. 9 px right
		// of the glyph's left edge, which is hidden behind the fill.
		assert_eq!(rendered.at(left - 2, y), [0.0; 4]);

		// Without an offset it is a plain outline: nothing beyond the stroke width.
		let appearance = TextAppearance {
			strokes: vec![stroke(RED, 3.0)],
			..TextAppearance::default()
		};
		let outline = render(&document("I", 160.0, appearance), 320);
		assert!(is_close(outline.at(right + 1, y), RED));
		assert_eq!(outline.at(right + 6, y), [0.0; 4]);
	}

	/// Stroke pixels (red, not the white fill) met walking from `from` by `step` until the fill.
	fn stroke_run(rendered: &Rendered, from: [i32; 2], step: [i32; 2]) -> usize {
		let mut point = from;
		let mut count = 0;
		for _ in 0..400 {
			let pixel = rendered.at(point[0], point[1]);
			if pixel[1] > 0.5 {
				return count;
			}
			if pixel[3] > 0.5 {
				count += 1;
			}
			point = [point[0] + step[0], point[1] + step[1]];
		}
		count
	}

	#[test]
	fn stroke_width_is_uniform_under_horizontal_scale() {
		for horizontal_scale in [1.0, 0.5, 2.0] {
			let mut document = document(
				"I",
				160.0,
				TextAppearance {
					strokes: vec![stroke(RED, 6.0)],
					..TextAppearance::default()
				},
			);
			document.default_style.horizontal_scale = horizontal_scale;
			document.default_style.faux_bold = 1.0;
			let rendered = render(&document, 400);
			let glyph = &rendered.layout.glyphs[0];
			let ink = nade_typography::layout::glyph_ink_bounds(glyph).unwrap();
			let [center_x, center_y] = rendered.canvas(ink.center());
			let [left, top, _, _] = rendered.layer.rect();
			let across = stroke_run(&rendered, [left, center_y], [1, 0]);
			let down = stroke_run(&rendered, [center_x, top], [0, 1]);
			assert!(
				(across as i32 - down as i32).abs() <= 1 && (5..=7).contains(&across),
				"scale {horizontal_scale}: {across} px across vs {down} px down"
			);
		}
	}

	#[test]
	fn shrink_to_fit_shrinks_strokes_with_the_text() {
		let lay = |overflow: OverflowMode| {
			let mut document = document(
				"I I I I I I",
				160.0,
				TextAppearance {
					strokes: vec![stroke(RED, 12.0)],
					..TextAppearance::default()
				},
			);
			document.paragraph.box_mode = BoxMode::Area {
				width: 200.0,
				height: 200.0,
				overflow,
			};
			render(&document, 400)
		};
		let shrunk = lay(OverflowMode::ShrinkToFit);
		let scale = shrunk.layout.shrink_scale;
		assert!(scale < 0.75, "{scale}");
		let glyph = &shrunk.layout.glyphs[0];
		let ink = nade_typography::layout::glyph_ink_bounds(glyph).unwrap();
		let [_, y] = shrunk.canvas(ink.center());
		let [x, _] = shrunk.canvas([ink.min_x - 20.0, 0.0]);
		let across = stroke_run(&shrunk, [x, y], [1, 0]) as f32;
		assert!((across - 12.0 * scale).abs() <= 1.0, "{across} px for {}", 12.0 * scale);
	}

	#[test]
	fn adjacent_strokes_never_cover_the_previous_fill() {
		let mut plain = document("II", 160.0, TextAppearance::default());
		plain.default_style.tracking = -150.0;
		let rendered_plain = render(&plain, 400);
		let (y, _, first_right) = stem(&rendered_plain);
		let second = rendered_plain
			.row(y, 0.5)
			.into_iter()
			.find(|x| *x > first_right + 1)
			.unwrap();
		let gap = second - first_right;
		assert!(gap < 20, "the stroke must reach the first glyph: gap {gap}");

		let mut stroked = plain.clone();
		stroked.appearance.strokes = vec![stroke(RED, 20.0)];
		let rendered = render(&stroked, 400);
		// The right edge of the first stem stays white although the second glyph's stroke
		// reaches across it.
		for x in first_right - 3..=first_right {
			assert!(is_close(rendered.at(x, y), WHITE), "x={x}: {:?}", rendered.at(x, y));
		}
		// The gap between them is red.
		assert!(is_close(rendered.at(first_right + gap / 2, y), RED));
	}

	#[test]
	fn stroke_offset_moves_the_stroke() {
		let plain = render(&document("I", 160.0, TextAppearance::default()), 320);
		let (y, left, right) = stem(&plain);
		for (offset, side) in [(12.0, 1), (-12.0, -1)] {
			let appearance = TextAppearance {
				strokes: vec![TextStroke {
					offset: [offset, 0.0],
					..stroke(RED, 3.0)
				}],
				..TextAppearance::default()
			};
			let rendered = render(&document("I", 160.0, appearance), 320);
			let red: Vec<i32> = rendered
				.row(y, 0.9)
				.into_iter()
				.filter(|x| is_close(rendered.at(*x, y), RED))
				.collect();
			if side > 0 {
				assert!(*red.last().unwrap() >= right + 12, "{red:?}");
				assert!(red[0] > left, "nothing on the left: {red:?}");
			} else {
				assert!(red[0] <= left - 12, "{red:?}");
				assert!(*red.last().unwrap() < right, "nothing on the right: {red:?}");
			}
		}
	}

	#[test]
	fn stroke_joins_render() {
		// The bundled font rounds its convex corners; its sharp corners are concave, where the
		// join lies inside the glyph. Show it with a transparent fill and a centered stroke.
		let coverage = |join: StrokeJoin| {
			let appearance = TextAppearance {
				fill: FillStyle::Solid([0.0; 4]),
				strokes: vec![TextStroke {
					join,
					miter_limit: 8.0,
					position: StrokePosition::Center,
					..stroke(RED, 12.0)
				}],
				..TextAppearance::default()
			};
			render(&document("AVW", 96.0, appearance), 400).total_alpha()
		};
		let [round, miter, bevel] = [StrokeJoin::Round, StrokeJoin::Miter, StrokeJoin::Bevel].map(coverage);
		assert!(bevel > 0.0);
		assert!(
			miter > bevel && round > bevel,
			"round {round}, miter {miter}, bevel {bevel}"
		);
	}

	fn two_lines(scope: BackgroundScope, writing_mode: WritingMode) -> Rendered {
		let mut document = document(
			"WWWW\nI",
			48.0,
			TextAppearance {
				background: TextBackground {
					enabled: true,
					scope,
					color: GREEN,
					padding: [2.0; 4],
					..TextBackground::default()
				},
				..TextAppearance::default()
			},
		);
		document.paragraph.line_height = LineHeightMode::Auto(2.5);
		document.paragraph.writing_mode = writing_mode;
		render(&document, 480)
	}

	#[test]
	fn background_block_and_per_line() {
		for mode in [WritingMode::HorizontalTb, WritingMode::VerticalRl] {
			let block = two_lines(BackgroundScope::Block, mode);
			let per_line = two_lines(BackgroundScope::PerLine, mode);
			let [first, second] = [&block.layout.lines[0].bounds, &block.layout.lines[1].bounds];
			// Between the two lines, and beside the short second line within the long first one.
			let (gap, beside) = if mode.is_vertical() {
				(
					[(first.min_x + second.max_x) * 0.5, first.center()[1]],
					[second.center()[0], (second.max_y + first.max_y) * 0.5],
				)
			} else {
				(
					[first.center()[0], (first.max_y + second.min_y) * 0.5],
					[(second.max_x + first.max_x) * 0.5, second.center()[1]],
				)
			};
			for point in [gap, beside] {
				let [x, y] = block.canvas(point);
				assert!(is_close(block.at(x, y), GREEN), "{mode:?} block at {point:?}");
				assert_eq!(per_line.at(x, y), [0.0; 4], "{mode:?} per line at {point:?}");
			}
			// Both boxes are drawn per line.
			for line in [first, second] {
				let [x, y] = per_line.canvas([line.min_x - 1.0, line.center()[1]]);
				assert!(is_close(per_line.at(x, y), GREEN), "{mode:?} padding");
				let [x, y] = per_line.canvas([line.min_x - 4.0, line.center()[1]]);
				assert_eq!(per_line.at(x, y), [0.0; 4], "{mode:?} outside the padding");
			}
		}
	}

	#[test]
	fn background_padding_corners_and_border() {
		let appearance = TextAppearance {
			background: TextBackground {
				enabled: true,
				color: GREEN,
				padding: [10.0, 20.0, 10.0, 20.0],
				corner_radius: 16.0,
				border_width: 3.0,
				border_color: RED,
				..TextBackground::default()
			},
			..TextAppearance::default()
		};
		let rendered = render(&document("Hi", 64.0, appearance), 320);
		let bounds = rendered.layout.lines[0].bounds;
		let plate = Rect::new(
			bounds.min_x - 20.0,
			bounds.min_y - 10.0,
			bounds.max_x + 20.0,
			bounds.max_y + 10.0,
		);
		let middle = plate.center()[1];
		let probe = |point: [f32; 2]| {
			let [x, y] = rendered.canvas(point);
			rendered.at(x, y)
		};
		assert!(is_close(probe([plate.min_x + 1.0, middle]), RED), "border");
		assert!(is_close(probe([plate.max_x - 1.5, middle]), RED), "border");
		assert!(is_close(probe([plate.min_x + 8.0, middle]), GREEN), "padding");
		assert_eq!(probe([plate.min_x - 2.0, middle]), [0.0; 4], "outside");
		// Rounded corner: the corner tip is transparent, the straight edge is not.
		assert_eq!(probe([plate.min_x + 1.0, plate.min_y + 1.0]), [0.0; 4], "corner");
		assert!(
			is_close(probe([plate.center()[0], plate.min_y + 1.0]), RED),
			"top border"
		);
	}

	fn gradient(scope: GradientScope) -> FillStyle {
		FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: vec![GradientStop::new(0.0, RED), GradientStop::new(1.0, BLUE)],
			scope,
		}
	}

	/// Opaque fill pixels of glyph `index` on its ink's middle row, left to right.
	fn glyph_row(rendered: &Rendered, index: usize) -> Vec<[f32; 4]> {
		let ink = nade_typography::layout::glyph_ink_bounds(&rendered.layout.glyphs[index]).unwrap();
		let [x0, y] = rendered.canvas([ink.min_x, ink.center()[1]]);
		let [x1, _] = rendered.canvas([ink.max_x, ink.center()[1]]);
		(x0..=x1)
			.map(|x| rendered.at(x, y))
			.filter(|pixel| pixel[3] > 0.99)
			.collect()
	}

	#[test]
	fn linear_gradient_varies_per_pixel_inside_one_glyph() {
		let appearance = TextAppearance {
			fill: gradient(GradientScope::Block),
			..TextAppearance::default()
		};
		let rendered = render(&document("W", 160.0, appearance), 320);
		let row = glyph_row(&rendered, 0);
		let (left, right) = (row[0], row[row.len() - 1]);
		assert!(left[0] > left[2] + 0.4, "left is red: {left:?}");
		assert!(right[2] > right[0] + 0.4, "right is blue: {right:?}");
	}

	#[test]
	fn gradient_scopes_differ() {
		let render_scope = |text: &str, scope: GradientScope| {
			let appearance = TextAppearance {
				fill: gradient(scope),
				..TextAppearance::default()
			};
			render(&document(text, 96.0, appearance), 480)
		};
		// PerGlyph restarts the gradient at every glyph: the second W starts red.
		let block = render_scope("WW", GradientScope::Block);
		let per_glyph = render_scope("WW", GradientScope::PerGlyph);
		let start = |rendered: &Rendered| glyph_row(rendered, 1)[0];
		assert!(
			start(&per_glyph)[0] > start(&per_glyph)[2] + 0.4,
			"{:?}",
			start(&per_glyph)
		);
		assert!(start(&block)[0] < start(&per_glyph)[0] - 0.2);

		// PerLine stretches across each line: the short first line ends blue.
		let block = render_scope("W\nWWW", GradientScope::Block);
		let per_line = render_scope("W\nWWW", GradientScope::PerLine);
		let end = |rendered: &Rendered| *glyph_row(rendered, 0).last().unwrap();
		assert!(end(&per_line)[2] > end(&per_line)[0] + 0.4, "{:?}", end(&per_line));
		assert!(end(&block)[0] > end(&block)[2], "{:?}", end(&block));
	}

	#[test]
	fn radial_gradient_varies_from_the_center() {
		let appearance = TextAppearance {
			fill: FillStyle::RadialGradient {
				center: [0.5, 0.5],
				radius: 0.5,
				stops: vec![GradientStop::new(0.0, WHITE), GradientStop::new(1.0, BLACK)],
				scope: GradientScope::Block,
			},
			..TextAppearance::default()
		};
		let rendered = render(&document("WWW", 96.0, appearance), 480);
		let center = rendered.matrix.apply(rendered.layout.layout_bounds.center());
		let mut opaque: Vec<(f32, f32)> = Vec::new();
		let [left, top, right, bottom] = rendered.layer.rect();
		for y in top..bottom {
			for x in left..right {
				let pixel = rendered.at(x, y);
				if pixel[3] > 0.99 {
					let distance = (x as f32 + 0.5 - center[0]).hypot(y as f32 + 0.5 - center[1]);
					opaque.push((distance, pixel[0]));
				}
			}
		}
		opaque.sort_by(|a, b| a.0.total_cmp(&b.0));
		let (near, far) = (opaque[0], opaque[opaque.len() - 1]);
		assert!(near.1 > far.1 + 0.5, "near {near:?}, far {far:?}");
	}

	#[test]
	fn rich_text_fill_override_wins_over_the_gradient() {
		let mut document = document(
			"WW",
			96.0,
			TextAppearance {
				fill: gradient(GradientScope::PerGlyph),
				..TextAppearance::default()
			},
		);
		document.spans.push(nade_typography::model::rich_text::StyleSpan::new(
			1,
			2,
			nade_typography::model::style::CharacterStylePatch {
				fill_color: Some(GREEN),
				..Default::default()
			},
		));
		let rendered = render(&document, 400);
		assert!(glyph_row(&rendered, 1).iter().all(|pixel| is_close(*pixel, GREEN)));
		assert!(!glyph_row(&rendered, 0).iter().any(|pixel| is_close(*pixel, GREEN)));
	}

	fn decorated(writing_mode: WritingMode, decoration: TextDecoration) -> Rendered {
		let mut document = document("縦書き 縦", 48.0, TextAppearance::default());
		if writing_mode == WritingMode::HorizontalTb {
			document.text = "Hello world".into();
		}
		document.paragraph.writing_mode = writing_mode;
		document.default_style.decoration = decoration;
		render(&document, 480)
	}

	/// Pixels with ink along the decoration line through layer px `[from, to]`.
	fn lit_along(rendered: &Rendered, from: [f32; 2], to: [f32; 2]) -> (usize, usize) {
		let steps = 64;
		let lit = (0..=steps)
			.filter(|step| {
				let t = *step as f32 / steps as f32;
				let point = [from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t];
				let [x, y] = rendered.canvas(point);
				rendered.at(x, y)[3] > 0.5
			})
			.count();
		(lit, steps + 1)
	}

	#[test]
	fn decorations_are_continuous_lines() {
		let underline = TextDecoration {
			underline: true,
			..TextDecoration::default()
		};
		let strikethrough = TextDecoration {
			strikethrough: true,
			..TextDecoration::default()
		};
		for mode in [WritingMode::HorizontalTb, WritingMode::VerticalRl] {
			let plain = decorated(mode, TextDecoration::default());
			let line = &plain.layout.lines[0];
			let clusters = &plain.layout.clusters[line.cluster_range.clone()];
			let (start, end) = (clusters[0].bounds, clusters[clusters.len() - 1].bounds);
			let block = line.baseline_or_center;
			let thickness = (48.0_f32 / 14.0).max(1.0);
			let (under, strike) = if mode.is_vertical() {
				let x = -block + line.ascent + thickness * 0.6;
				(
					([x, start.min_y + 1.0], [x, end.max_y - 1.0]),
					([-block, start.min_y + 1.0], [-block, end.max_y - 1.0]),
				)
			} else {
				let under = block + 48.0 * UNDERLINE_OFFSET_EM;
				let strike = block - line.ascent * STRIKETHROUGH_ASCENT;
				(
					([start.min_x + 1.0, under], [end.max_x - 1.0, under]),
					([start.min_x + 1.0, strike], [end.max_x - 1.0, strike]),
				)
			};
			for (decoration, (from, to)) in [(underline, under), (strikethrough, strike)] {
				let (plain_lit, total) = lit_along(&plain, from, to);
				assert!(
					plain_lit < total,
					"{mode:?}: the plain text already lights the whole line"
				);
				let rendered = decorated(mode, decoration);
				let (lit, total) = lit_along(&rendered, from, to);
				assert_eq!(lit, total, "{mode:?} {decoration:?}");
			}
		}
	}

	#[test]
	fn clipped_overflow_stays_inside_the_area_box() {
		let mut document = document(
			"WWW WWW",
			96.0,
			TextAppearance {
				strokes: vec![stroke(RED, 6.0)],
				..TextAppearance::default()
			},
		);
		document.default_style.decoration.underline = true;
		let lay = |overflow: OverflowMode| {
			let mut document = document.clone();
			document.paragraph.box_mode = BoxMode::Area {
				width: 100.0,
				height: 40.0,
				overflow,
			};
			render(&document, 480)
		};
		let visible = lay(OverflowMode::Visible);
		let clipped = lay(OverflowMode::Clip);
		let clip = clipped.layout.clip_rect.expect("clip rect");
		assert!(clipped.total_alpha() > 0.0 && clipped.total_alpha() < visible.total_alpha());
		let inverse = clipped.matrix.inverse().unwrap();
		let [left, top, right, bottom] = clipped.layer.rect();
		for y in top..bottom {
			for x in left..right {
				let local = inverse.apply([x as f32 + 0.5, y as f32 + 0.5]);
				if !clip.expand(0.5).contains(local) {
					assert_eq!(clipped.at(x, y)[3], 0.0, "{local:?} outside {clip:?}");
				}
			}
		}
	}

	#[test]
	fn semi_transparent_parts_never_exceed_their_alpha() {
		let half = [1.0, 1.0, 1.0, 0.5];
		let mut document = document(
			"OOO",
			96.0,
			TextAppearance {
				fill: FillStyle::Solid(half),
				strokes: vec![stroke(half, 8.0), stroke(half, 16.0)],
				..TextAppearance::default()
			},
		);
		document.default_style.tracking = -400.0;
		let rendered = render(&document, 480);
		let peak = rendered.layer.pixels.iter().map(|pixel| pixel[3]).fold(0.0, f32::max);
		// Fill over two strokes: 1 − 0.5³ at most, never more (no per-glyph double compositing).
		assert!(peak <= 0.875 + 1e-3, "{peak}");
		assert!(peak >= 0.5);
	}

	#[test]
	fn layer_is_tight_and_clipped_to_the_canvas() {
		let rendered = render(&document("Hi", 32.0, TextAppearance::default()), 480);
		let [left, top, right, bottom] = rendered.layer.rect();
		assert!(right - left < 120 && bottom - top < 80, "{:?}", rendered.layer.rect());
		// Mostly off canvas: the layer only covers the visible part.
		let evaluated = TextDocument::new("Hello").evaluate(0.0);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		let layer = render_text_layer(&layout, &evaluated, &Affine::translate(0.0, 0.0), [32, 32]).unwrap();
		assert!(layer.left >= 0 && layer.top >= 0);
		assert!(layer.width <= 32 && layer.height <= 32);
		assert!(render_text_layer(&layout, &evaluated, &Affine::translate(-1.0e5, 0.0), [32, 32]).is_none());
		assert!(render_text_layer(&layout, &evaluated, &Affine::scale(0.0, 1.0), [32, 32]).is_none());
	}

	#[test]
	fn glyph_target_maps_into_the_layer() {
		let target = GlyphTarget::new([12, 7, 15, 9], [10, 5, 20, 10]);
		assert_eq!((target.width, target.height, target.size), (3, 2, 6));
		let mut visited = Vec::new();
		target.for_each(|index, layer_index, position| visited.push((index, layer_index, position)));
		assert_eq!(visited.len(), 6);
		assert_eq!(visited[0], (0, 2 * 10 + 2, [12, 7]));
		assert_eq!(visited[4], (4, 3 * 10 + 3, [13, 8]));
		assert_eq!(visited[5], (5, 3 * 10 + 4, [14, 8]));
		assert!(visited.iter().enumerate().all(|(order, (index, ..))| order == *index));
		assert_eq!(target.index([13, 8]), 4);
	}

	#[test]
	fn glyph_passes_ignore_the_background_box_around_them() {
		// A large plate with strokes: the plate outside the glyphs' reach is untouched by the
		// glyph passes, and the glyphs are the same as on a small plate.
		let appearance = |padding: f32| TextAppearance {
			fill: FillStyle::Solid(WHITE),
			strokes: vec![stroke(RED, 4.0)],
			background: TextBackground {
				enabled: true,
				color: BLUE,
				padding: [padding; 4],
				corner_radius: 0.0,
				..TextBackground::default()
			},
			..TextAppearance::default()
		};
		let small = render(&document("Hi", 48.0, appearance(16.0)), 480);
		let large = render(&document("Hi", 48.0, appearance(120.0)), 480);
		assert_eq!(small.matrix, large.matrix);
		// Everything the strokes reach lies on the opaque part of both plates.
		let bounds = small.layout.layout_bounds.expand(10.0);
		let [left, top] = small.canvas([bounds.min_x, bounds.min_y]);
		let [right, bottom] = small.canvas([bounds.max_x, bounds.max_y]);
		let mut red = 0;
		for y in top..bottom {
			for x in left..right {
				assert_eq!(small.at(x, y), large.at(x, y), "({x}, {y})");
				red += usize::from(small.at(x, y)[0] > 0.5);
			}
		}
		assert!(red > 50, "strokes drawn");
		let [left, top, ..] = large.layer.rect();
		assert_eq!(large.at(left + 2, top + 2), BLUE);
	}

	#[test]
	fn fully_clipped_glyphs_still_draw_their_background() {
		let mut document = document(
			"\n\n\n\n\nA",
			32.0,
			TextAppearance {
				strokes: vec![stroke(RED, 3.0)],
				background: TextBackground {
					enabled: true,
					color: BLUE,
					padding: [0.0; 4],
					corner_radius: 0.0,
					..TextBackground::default()
				},
				..TextAppearance::default()
			},
		);
		document.paragraph.box_mode = BoxMode::Area {
			width: 100.0,
			height: 40.0,
			overflow: OverflowMode::Clip,
		};
		let rendered = render(&document, 480);
		let ink = rendered.layout.glyphs.last().unwrap();
		let [x, y] = rendered.canvas([ink.x + 4.0, ink.y - 8.0]);
		assert_eq!(rendered.at(x, y), [0.0; 4], "the clipped A is not drawn");
		let center = rendered.layout.layout_bounds.center();
		let [x, y] = rendered.canvas(center);
		assert_eq!(rendered.at(x, y), BLUE);
	}

	#[test]
	fn split_coverage_adds_up_to_the_whole_layer() {
		let mut text = document("AB CD", 48.0, TextAppearance::default());
		text.default_style.tracking = 400.0;
		text.default_style.decoration.underline = true;
		text.appearance.add_stroke(stroke(BLUE, 2.0));
		text.appearance.background.enabled = true;
		text.appearance.background.color = [0.0, 0.0, 0.0, 0.5];
		let whole = render(&text, 512);
		let evaluated = text.evaluate(0.0);
		let canvas = [512, 512];
		let count = whole.layout.clusters.len();
		let front = TextCoverage {
			clusters: ClusterSelection::Only((0..2).collect()),
			background: true,
		};
		let back = TextCoverage {
			clusters: ClusterSelection::Only((2..count).collect()),
			background: false,
		};
		let parts = [front, back].map(|coverage| {
			render_text_coverage(&whole.layout, &evaluated, &coverage, &whole.matrix, canvas, None).expect("part")
		});
		// "AB" and " CD" never touch, so painting one over the other is the whole layer, except
		// where the underline segments abut (one merged segment vs. two anti-aliased ends).
		let mut differing = 0;
		let [left, top, right, bottom] = whole.layer.rect();
		for y in top..bottom {
			for x in left..right {
				let [front, back] = [parts[0].pixel(x, y), parts[1].pixel(x, y)];
				let sum: [f32; 4] = std::array::from_fn(|channel| back[channel] + front[channel] * (1.0 - back[3]));
				let expected = whole.at(x, y);
				if (0..4).any(|channel| (sum[channel] - expected[channel]).abs() > 1e-3) {
					differing += 1;
				}
			}
		}
		assert!(differing <= 8, "{differing} pixels differ");
		// The back part has no background box and only its own glyphs.
		let alpha: f32 = parts[1].pixels.iter().map(|pixel| pixel[3]).sum();
		assert!(alpha < whole.total_alpha());
		let first = &whole.layout.glyphs[0];
		let ink = nade_typography::layout::glyph_ink_bounds(first).unwrap();
		let [x, y] = whole.canvas(ink.center());
		assert_eq!(parts[1].pixel(x, y)[3], 0.0, "A belongs to the front part only");
		assert!(parts[0].pixel(x, y)[3] > 0.0);
	}
}
