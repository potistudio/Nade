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
//! Passes 2–4 treat every pixel as two disjoint parts: the layer-wide glyph shape (coverage `p`,
//! un-faded) and the rest (`1 − p`). The rest gets the backdrop plus every stroke at its full
//! coverage; the glyph part gets the backdrop, the `Center` strokes and the fill (at coverage
//! `fill / p`), in paint order. The parts are then mixed, `rest · (1 − p) + glyph · p`, which is
//! the additive premultiplied sum `S·s·(1 − p) + F·p` over an opaque edge: an opaque fill and
//! an opaque `Outside` stroke meet at full alpha (no 25 % halo where a source-over of
//! `fill` onto `stroke · (1 − fill)` would leave `1 − p·(1 − p)`), and nested `Outside` strokes
//! stack inside the rest. Glyphs, strokes and fill are clipped together by the area clip.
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
//! **Animators** ([`EvaluatedText::animators`], see [`crate::animator`]) are evaluated once per
//! cluster; without any, nothing is evaluated and every glyph takes the static fast path. With
//! them, every glyph is drawn with its animated
//! [`GlyphEvalTransform::glyph_transform`] (the outline is re-baked at the animated scale, so
//! enlarged, rotated or skewed glyphs stay sharp) and the layer rect follows the animated
//! outlines, so glyphs moved or grown out of the layout box are never cut off. Per glyph:
//!
//! * `opacity` scales its fill and stroke coverage before the layer-wide max-union; a glyph at
//!   opacity 0 is skipped entirely. `Outside` strokes are punched by the **un-faded** glyph
//!   shapes, so they never show through a semi-transparent glyph;
//! * `fill_color` blends the glyph's straight fill (solid, rich-text override, or the gradient
//!   sample, un-premultiplied) towards the target before premultiplying; gradients are sampled
//!   at the glyph's rest position, so they move with it;
//! * `stroke_color` / `stroke_width` restyle the glyph's share of every stroke layer, keeping
//!   the layer-wide stroke order.
//!
//! Decorations follow their clusters (span and block offset through the animated matrix) and
//! fade with them; background boxes stay static, like the layout box the gizmos show.
//!
//! [`TextBackground`]: crate::model::appearance::TextBackground
//! [`TextAppearance::strokes`]: crate::model::appearance::TextAppearance::strokes

use nade_core::Affine;

use super::shader::{Shader, premultiply};
use super::shape::{ScreenMap, box_coverage, canvas_bounds};
use super::{GlyphShape, PreparedGlyph, RasterBuffers, intersect, pixel_rect};
use crate::animator::{GlyphEvalTransform, evaluate_cluster_animators};
use crate::cache::GlyphMaskCache;
use crate::layout::{LaidOutCluster, LaidOutGlyph, Rect, TextLayout};
use crate::model::appearance::{BackgroundScope, FillStyle, GradientScope, PaintOrder, StrokeJoin, StrokePosition};
use crate::model::document::EvaluatedText;
use crate::model::paragraph::BoxMode;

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
	let fades = animates(|animated| glyph_opacity(animated) < 1.0);
	let moves = animates(|animated| animated.matrix != Affine::IDENTITY);
	let animates_fill_color = animates(|animated| animated.fill_color.is_some());
	let animates_stroke_color = animates(|animated| animated.stroke_color.is_some());
	let animates_stroke_width = animates(|animated| animated.stroke_width.is_some());

	let glyphs: Vec<Option<PreparedGlyph>> = layout
		.glyphs
		.iter()
		.map(|glyph| {
			let animated = animated(glyph);
			if glyph_opacity(animated) <= 0.0 {
				// Fully transparent (e.g. not yet typed): neither fill nor strokes.
				return None;
			}
			if animated.matrix == Affine::IDENTITY {
				PreparedGlyph::new(glyph, matrix, masks)
			} else {
				PreparedGlyph::with_transform(glyph, matrix, &animated.glyph_transform(glyph), masks)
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
			let offset = stroke.offset.map(|value| if value.is_finite() { value } else { 0.0 });
			StrokePass {
				position: stroke.position,
				color: stroke.color,
				// Shrink-to-fit text shrinks its strokes with it.
				width: stroke.width * shrink,
				join: stroke.join,
				miter_limit: stroke.miter_limit,
				shift: matrix.apply_vector(offset),
			}
		})
		.collect();
	let boxes = background_boxes(layout, evaluated);
	let decorations = decoration_segments(layout, &base, animation);

	// Tight canvas region: glyph ink + stroke reach (both where the animators put them) +
	// decorations (clipped to the clip rect), plus the background boxes.
	let mut ink: Option<Rect> = None;
	let mut grow = |rect: Rect| ink = Some(ink.map_or(rect, |ink| ink.union(&rect)));
	for (glyph, prepared) in layout.glyphs.iter().zip(&glyphs) {
		let Some(prepared) = prepared else {
			continue;
		};
		grow(prepared.bounds.expand(prepared.reach(GlyphShape::Fill)));
		for stroke in &strokes {
			let reach = prepared.bounds.expand(prepared.reach(stroke.shape(animated(glyph))));
			grow(Rect::new(
				reach.min_x + stroke.shift[0],
				reach.min_y + stroke.shift[1],
				reach.max_x + stroke.shift[0],
				reach.max_y + stroke.shift[1],
			));
		}
	}
	for segment in &decorations {
		if let Some(bounds) = canvas_bounds(matrix, &segment.rect) {
			grow(bounds.expand(1.0));
		}
	}
	let mut region = ink.map(|ink| pixel_rect(&ink));
	if let Some(clip) = layout.clip_rect {
		let clip = canvas_bounds(matrix, &clip).map(|clip| pixel_rect(&clip.expand(1.0)));
		region = region.zip(clip).and_then(|(region, clip)| intersect(region, clip));
	}
	for rect in &boxes {
		if let Some(bounds) = canvas_bounds(matrix, rect) {
			let bounds = pixel_rect(&bounds.expand(1.0));
			region = Some(region.map_or(bounds, |region| union(region, bounds)));
		}
	}
	let rect = intersect(region?, canvas_rect)?;

	let (width, height) = ((rect[2] - rect[0]) as usize, (rect[3] - rect[1]) as usize);
	let size = width * height;
	let mut layer = TextLayer {
		left: rect[0],
		top: rect[1],
		width: width as u32,
		height: height as u32,
		pixels: vec![[0.0; 4]; size],
	};
	let mut coverage = vec![0_u8; size];

	// Pass 1: background box.
	if !boxes.is_empty() {
		let background = &appearance.background;
		let radius = finite_or_zero(background.corner_radius).max(0.0);
		let border = finite_or_zero(background.border_width).max(0.0);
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

	let has_glyphs = glyphs.iter().any(Option::is_some);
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

	// Layer-wide fill coverage (each glyph's coverage scaled by its animated opacity) and, when
	// glyphs differ in color or gradient placement, the glyph that contributed each pixel's
	// coverage. Gradients follow animated glyphs, so moving glyphs need owners too.
	let needs_owner = layout.glyphs.iter().any(|glyph| glyph.fill_color.is_some())
		|| (!base.is_solid() && (base.scope != GradientScope::Block || moves))
		|| animates_fill_color;
	let mut raster = RasterBuffers::default();
	let mut fill_coverage = vec![0_u8; if has_glyphs { size } else { 0 }];
	// Un-faded glyph shapes, punching `Outside` strokes: a stroke never shows inside a
	// semi-transparent glyph. Without fading glyphs this is the fill coverage itself.
	let mut shape_coverage = vec![0_u8; if has_glyphs && fades { size } else { 0 }];
	let mut owner = vec![u32::MAX; if has_glyphs && needs_owner { size } else { 0 }];
	for (index, (glyph, prepared)) in layout.glyphs.iter().zip(&glyphs).enumerate() {
		let Some(prepared) = prepared else {
			continue;
		};
		let opacity = glyph_opacity(animated(glyph));
		let fill = GlyphShape::Fill;
		prepared.rasterize(fill, [0.0, 0.0], rect, rect, &mut raster, masks, |pixel, value| {
			if fades {
				shape_coverage[pixel] = shape_coverage[pixel].max(value);
			}
			let value = fade(value, opacity);
			if value > fill_coverage[pixel] {
				fill_coverage[pixel] = value;
				if needs_owner {
					owner[pixel] = index as u32;
				}
			}
		});
	}
	let shape_coverage: &[u8] = if fades { &shape_coverage } else { &fill_coverage };

	// Glyphs and strokes split every pixel into two disjoint parts (see the module docs): the
	// glyph shape (`shape_coverage`, fraction `p`) and the rest. `outside` composites the rest
	// (every stroke, at its full coverage), `inside` the glyph part (backdrop, `Center` strokes
	// and the fill at its conditional coverage `fill / p`). They are mixed by `p` at the end, so
	// an `Outside` stroke meets the fill edge without a seam and never shows inside a glyph.
	let backdrop = if has_glyphs { layer.pixels.clone() } else { Vec::new() };
	let mut outside = backdrop.clone();
	let mut inside = backdrop.clone();
	let passes = match appearance.paint_order {
		PaintOrder::FillOverStroke => [Pass::Strokes, Pass::Fill],
		PaintOrder::StrokeOverFill => [Pass::Fill, Pass::Strokes],
	};
	// Glyph that contributed each pixel of the current stroke layer (animated stroke colors).
	let mut stroke_owner = vec![u32::MAX; if has_glyphs && animates_stroke_color { size } else { 0 }];
	for pass in passes.into_iter().filter(|_| has_glyphs) {
		match pass {
			Pass::Strokes => {
				for stroke in &strokes {
					coverage.fill(0);
					stroke_owner.fill(u32::MAX);
					// An offset `Outside` stroke is a solid silhouette (drop stroke / hard shadow):
					// the moved glyph fill united with its stroke.
					let silhouette = stroke.position == StrokePosition::Outside && stroke.shift != [0.0, 0.0];
					for (index, (glyph, prepared)) in layout.glyphs.iter().zip(&glyphs).enumerate() {
						let Some(prepared) = prepared else {
							continue;
						};
						let animated = animated(glyph);
						let opacity = glyph_opacity(animated);
						let shapes = [Some(stroke.shape(animated)), silhouette.then_some(GlyphShape::Fill)];
						for shape in shapes.into_iter().flatten() {
							prepared.rasterize(shape, stroke.shift, rect, rect, &mut raster, masks, |pixel, value| {
								let value = fade(value, opacity);
								if value > coverage[pixel] {
									coverage[pixel] = value;
									if animates_stroke_color {
										stroke_owner[pixel] = index as u32;
									}
								}
							});
						}
					}
					let color = premultiply(stroke.color);
					let shade = |index: usize| {
						let glyph = stroke_owner
							.get(index)
							.and_then(|owner| layout.glyphs.get(*owner as usize));
						match glyph.map(animated) {
							Some(animated) if animated.stroke_color.is_some() => {
								premultiply(animated.apply_stroke_color(stroke.color))
							}
							_ => color,
						}
					};
					let center = stroke.position == StrokePosition::Center;
					for (index, value) in coverage.iter().enumerate() {
						if *value == 0 {
							continue;
						}
						let amount = f32::from(*value) / 255.0;
						let color = shade(index);
						blend(&mut outside[index], color, amount);
						if center && shape_coverage[index] > 0 {
							blend(&mut inside[index], color, amount);
						}
					}
				}
			}
			Pass::Fill => {
				let solid = base.is_solid().then(|| base.sample(&layout.layout_bounds, [0.0, 0.0]));
				let solid_straight = match &appearance.fill {
					FillStyle::Solid(color) => Some(*color),
					_ => None,
				};
				// Animated layer px → layer px of the glyph at rest, so gradients stick to moving
				// glyphs.
				let rest: Vec<Affine> = match animation {
					Some(clusters) if moves && !base.is_solid() => clusters
						.iter()
						.map(|animated| animated.matrix.inverse().unwrap_or(Affine::IDENTITY))
						.collect(),
					_ => Vec::new(),
				};
				let shade = |index: usize, [x, y]: [i32; 2]| {
					let glyph = owner.get(index).and_then(|owner| layout.glyphs.get(*owner as usize));
					let animated = glyph.map_or(&GlyphEvalTransform::IDENTITY, animated);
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
					let mut point = map.local(x, y);
					if let Some(rest) = glyph.and_then(|glyph| rest.get(glyph.cluster_index)) {
						point = rest.apply(point);
					}
					let color = base.sample(&bounds, point);
					if animated.fill_color.is_some() {
						premultiply(animated.apply_fill_color(unpremultiply(color)))
					} else {
						color
					}
				};
				for (index, (value, shape)) in fill_coverage.iter().zip(shape_coverage).enumerate() {
					if *value == 0 || *shape == 0 {
						continue;
					}
					// Coverage of the fill inside the glyph part of the pixel (1 unless faded).
					let amount = (f32::from(*value) / f32::from(*shape)).min(1.0);
					let position = [rect[0] + (index % width) as i32, rect[1] + (index / width) as i32];
					blend(&mut inside[index], shade(index, position), amount);
				}
			}
		}
	}
	if has_glyphs {
		for (index, pixel) in layer.pixels.iter_mut().enumerate() {
			let part = f32::from(shape_coverage[index]) / 255.0;
			let clip = clip.map_or(1.0, |clip| f32::from(clip[index]) / 255.0);
			if clip <= 0.0 {
				continue;
			}
			let (outer, inner, under) = (outside[index], inside[index], backdrop[index]);
			for channel in 0..4 {
				let mixed = outer[channel] * (1.0 - part) + inner[channel] * part;
				pixel[channel] = under[channel] + (mixed - under[channel]) * clip;
			}
		}
	}

	// Pass 5: decorations, one coverage layer per paint (abutting segments add up seamlessly).
	let mut painted: Vec<DecorationPaint> = Vec::new();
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
/// [`TextAppearance::strokes`]: crate::model::appearance::TextAppearance::strokes
struct StrokePass {
	position: StrokePosition,
	/// Straight RGBA.
	color: [f32; 4],
	/// Styled width, layer px (shrink-to-fit applied; before animators and the `Outside`
	/// doubling).
	width: f32,
	join: StrokeJoin,
	miter_limit: f32,
	/// Canvas px offset.
	shift: [f32; 2],
}

impl StrokePass {
	/// Shape of this stroke around a glyph with the animated stroke width. An `Outside` stroke is
	/// twice as wide, centered on the outline, its inner half punched out by the glyph shape.
	fn shape(&self, animated: &GlyphEvalTransform) -> GlyphShape {
		let width = animated.apply_stroke_width(self.width);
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

/// The animator result of `cluster`; the identity without animators.
fn animation_of(animation: Option<&[GlyphEvalTransform]>, cluster: usize) -> &GlyphEvalTransform {
	animation
		.and_then(|clusters| clusters.get(cluster))
		.unwrap_or(&GlyphEvalTransform::IDENTITY)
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
/// with equal opacity and block offset; fully transparent clusters are not decorated.
///
/// [`TextDecoration::thickness`]: crate::model::style::TextDecoration::thickness
/// [`TextDecoration::color`]: crate::model::style::TextDecoration::color
fn decoration_segments(
	layout: &TextLayout,
	base: &Shader,
	animation: Option<&[GlyphEvalTransform]>,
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
				let item = (enabled && opacity > 0.0).then(|| {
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
	use crate::font_catalog::FontCatalog;
	use crate::layout::layout_text;
	use crate::model::appearance::{
		BLACK, FillStyle, GradientStop, StrokeJoin, TextAppearance, TextBackground, TextStroke, WHITE,
	};
	use crate::model::document::TextDocument;
	use crate::model::paragraph::{LineHeightMode, OverflowMode, WritingMode};
	use crate::model::style::TextDecoration;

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
		let ink = crate::layout::glyph_ink_bounds(glyph).unwrap();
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
			let ink = crate::layout::glyph_ink_bounds(glyph).unwrap();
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
		let ink = crate::layout::glyph_ink_bounds(glyph).unwrap();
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
		let ink = crate::layout::glyph_ink_bounds(&rendered.layout.glyphs[index]).unwrap();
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
		document.spans.push(crate::model::rich_text::StyleSpan::new(
			1,
			2,
			crate::model::style::CharacterStylePatch {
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
}
