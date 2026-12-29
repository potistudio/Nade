//! Glyph outline rasterization with `skrifa` outlines and `zeno` coverage masks, and the layered
//! offscreen compositor of whole text layers ([`render_text_layer`]).
//!
//! Coordinate conventions:
//! * `skrifa` outlines are +Y up; layer-local and canvas space are +Y down. The outline pen flips
//!   Y, so every `zeno` path below is +Y down and `zeno` renders with its default top-left origin.
//! * `matrix` ([`Affine`]) maps layer-local px to canvas px.
//!
//! The glyph's own linear transform ([`LaidOutGlyph::linear_transform`]: rotation, horizontal /
//! vertical scale including tate-chu-yoko compression, faux italic skew) is baked into the
//! outline coordinates, so strokes and faux bold are expanded **after** it: their width is the
//! same in every direction however the glyph is squeezed or slanted. The largest scale of the
//! rest of the transform (layer matrix · animator matrix) is baked into the outline size
//! (`render_size = font_size * max_scale`), and only that residual (divided by `max_scale`) plus
//! the translation is handed to `zeno`, which scales stroke widths with it (a layer or animator
//! scale scales strokes too). Transforming the vector outline (never the rasterized pixels) means
//! rotated, enlarged or anisotropically scaled glyphs have no screen-door gaps.
//!
//! Glyphs of color fonts are placed the same way, but their interior is a picture
//! (`crate::color`) whose alpha is the fill coverage; their strokes follow the outline traced
//! from it.

use std::sync::{Arc, OnceLock};

use skrifa::instance::Size;
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{GlyphId, MetadataProvider};
use zeno::{Command, Fill, Join, Mask, Point, Stroke, Style, Transform};

use nade_core::Affine;

use crate::cache::{ColorPictureKey, GlyphMaskCache, GlyphMaskKey, MAX_CACHED_MASK_BYTES, MaskStyleKey, OutlineKey};
use crate::color::{ColorGlyph, ColorPaint, ColorPicture};
use nade_typography::layout::{LaidOutGlyph, Rect, TextLayout};
use nade_typography::lru::canonical_bits;
use nade_typography::model::appearance::{ColorGlyphPaint, StrokeJoin};
use nade_typography::model::document::EvaluatedText;
use nade_typography::shaper::skrifa_location;

#[cfg(test)]
mod animation_tests;
#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod color_tests;
mod layer;
mod shader;
mod shape;

pub use layer::{TextLayer, render_text_coverage, render_text_layer, render_text_layer_cached};

/// Alpha coverage (`0..=255`) of one glyph, positioned on the canvas.
///
/// `data` is row major, `width * height` bytes; `data[0]` covers canvas pixel `(left, top)`
/// (+Y down).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GlyphMask {
	pub width: u32,
	pub height: u32,
	pub left: i32,
	pub top: i32,
	pub data: Vec<u8>,
}

impl GlyphMask {
	pub fn is_empty(&self) -> bool {
		self.width == 0 || self.height == 0
	}

	/// Coverage at canvas pixel `(x, y)`; `0` outside the mask.
	pub fn coverage_at(&self, x: i32, y: i32) -> u8 {
		let (column, row) = (x - self.left, y - self.top);
		if column < 0 || row < 0 || column >= self.width as i32 || row >= self.height as i32 {
			return 0;
		}
		self.data[row as usize * self.width as usize + column as usize]
	}

	/// Canvas pixel rect covered by the mask.
	pub fn bounds(&self) -> Rect {
		Rect::new(
			self.left as f32,
			self.top as f32,
			(self.left + self.width as i32) as f32,
			(self.top + self.height as i32) as f32,
		)
	}

	/// Sum of coverage (for tests and diagnostics).
	pub fn total_coverage(&self) -> u64 {
		self.data.iter().map(|value| u64::from(*value)).sum()
	}

	/// Per-pixel maximum of both masks over their union.
	pub fn union_max(&self, other: &Self) -> Self {
		if self.is_empty() {
			return other.clone();
		}
		if other.is_empty() {
			return self.clone();
		}
		let left = self.left.min(other.left);
		let top = self.top.min(other.top);
		let right = (self.left + self.width as i32).max(other.left + other.width as i32);
		let bottom = (self.top + self.height as i32).max(other.top + other.height as i32);
		let mut merged = Self {
			width: (right - left) as u32,
			height: (bottom - top) as u32,
			left,
			top,
			data: vec![0; ((right - left) * (bottom - top)) as usize],
		};
		for mask in [self, other] {
			for row in 0..mask.height as i32 {
				let source = row as usize * mask.width as usize;
				let target = (mask.top + row - top) as usize * merged.width as usize + (mask.left - left) as usize;
				for column in 0..mask.width as usize {
					let value = &mut merged.data[target + column];
					*value = (*value).max(mask.data[source + column]);
				}
			}
		}
		merged
	}
}

/// What coverage to rasterize.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MaskStyle {
	/// Glyph interior (non-zero winding), expanded by the glyph's faux bold.
	Fill,
	/// Outline stroke of `width` layer px, centered on the (faux bold expanded) outline.
	Stroke {
		width: f32,
		join: StrokeJoin,
		miter_limit: f32,
	},
}

/// Glyph outline as `zeno` commands at `size` px, +Y down, origin at the glyph origin.
pub fn glyph_outline(glyph: &LaidOutGlyph, size: f32) -> Option<Vec<Command>> {
	if !(size.is_finite() && size > 0.0) {
		return None;
	}
	let font = glyph.font_ref()?;
	let location = skrifa_location(&font, &glyph.variations);
	let outline = font.outline_glyphs().get(GlyphId::new(glyph.glyph_id))?;
	let mut pen = CommandPen::default();
	outline
		.draw(DrawSettings::unhinted(Size::new(size), &location), &mut pen)
		.ok()?;
	(!pen.commands.is_empty()).then_some(pen.commands)
}

/// A glyph outline decoded once and placed on the canvas, ready to be rasterized any number of
/// times (fill, every stroke) without reading the font again.
///
/// The outline is stored at `render_size = font_size · bake` through the glyph's own linear
/// transform (render px, +Y down) and mapped to canvas px by `residual` (linear, max column
/// scale 1) plus `origin`.
#[derive(Debug, Clone)]
pub(crate) struct PreparedGlyph<'a> {
	shape: PreparedShape<'a>,
	/// Cache identity of the outline; `Some` only when rendering through a [`GlyphMaskCache`].
	outline_key: Option<OutlineKey>,
	residual: Affine,
	origin: [f32; 2],
	/// Layer px → render px for stroke widths (the bake: uniform in every direction).
	to_render: f32,
	/// Layer px of faux bold outline expansion.
	faux_bold: f32,
	/// Upper bound of the residual transform's magnification (Frobenius norm).
	residual_norm: f32,
	/// Canvas px control box of the outline (faux bold and strokes excluded).
	pub(crate) bounds: Rect,
}

#[derive(Debug, Clone)]
enum PreparedShape<'a> {
	Outline(Arc<GlyphOutline>),
	/// The glyph draws in colors of its own.
	Color(ColorShape<'a>),
}

/// A color glyph at one size through the glyph's own linear transform.
#[derive(Debug, Clone)]
struct ColorShape<'a> {
	glyph: ColorGlyph<'a>,
	/// Em units → render px.
	to_outline: Affine,
	/// Outline of the drawn glyph, traced when a stroke first needs it.
	silhouette: OnceLock<Option<Arc<GlyphOutline>>>,
}

impl<'a> ColorShape<'a> {
	/// `glyph` at `size` px, mapped through `linear` like [`GlyphOutline::decode`].
	fn new(glyph: ColorGlyph<'a>, size: f32, linear: &Affine) -> Self {
		Self {
			glyph,
			to_outline: linear.then_apply(Affine::scale(size, size)),
			silhouette: OnceLock::new(),
		}
	}

	fn control(&self) -> Option<Rect> {
		let bounds = self.glyph.bounds();
		Rect::from_points(
			[
				[bounds.min_x, bounds.min_y],
				[bounds.max_x, bounds.min_y],
				[bounds.max_x, bounds.max_y],
				[bounds.min_x, bounds.max_y],
			]
			.map(|corner| self.to_outline.apply(corner)),
		)
	}
}

/// A glyph outline (render px, +Y down, origin at the glyph origin) and its control box.
#[derive(Debug, Clone)]
pub(crate) struct GlyphOutline {
	commands: Vec<Command>,
	control: Rect,
	/// The outline encloses something. Color fonts often leave a point or a line in place of an
	/// outline, just to give the glyph a box.
	has_area: bool,
}

impl GlyphOutline {
	/// Reads the outline of `glyph` at `size` px, mapped through `linear` (the glyph's own
	/// rotation / scale / skew). `None` for empty glyphs and bad sizes.
	fn decode(glyph: &LaidOutGlyph, size: f32, linear: &Affine) -> Option<Self> {
		let mut commands = glyph_outline(glyph, size)?;
		if *linear != Affine::IDENTITY {
			map_commands(&mut commands, linear);
		}
		Self::new(commands)
	}

	/// `None` without any point.
	fn new(commands: Vec<Command>) -> Option<Self> {
		let control = Rect::from_points(commands.iter().flat_map(command_points))?;
		Some(Self {
			has_area: encloses_area(&commands, &control),
			commands,
			control,
		})
	}

	/// Approximate heap bytes.
	pub(crate) fn bytes(&self) -> usize {
		size_of::<Self>() + self.commands.capacity() * size_of::<Command>()
	}
}

/// Whether any contour encloses more than a sliver of the square around `control`.
fn encloses_area(commands: &[Command], control: &Rect) -> bool {
	let side = control.width().max(control.height());
	let threshold = side * side * 1e-5;
	let cross = |a: [f32; 2], b: [f32; 2]| a[0] * b[1] - a[1] * b[0];
	let (mut start, mut last, mut doubled) = ([0.0; 2], [0.0; 2], 0.0);
	for command in commands {
		if let Command::MoveTo(point) = command {
			if f32::abs(doubled + cross(last, start)) > threshold {
				return true;
			}
			(start, last, doubled) = ([point.x, point.y], [point.x, point.y], 0.0);
			continue;
		}
		for point in command_points(command) {
			doubled += cross(last, point);
			last = point;
		}
	}
	f32::abs(doubled + cross(last, start)) > threshold
}

/// Steps per px of the sub-pixel phase glyph masks are rasterized at (and cached by). A quarter
/// pixel keeps positions within 1/8 px while smooth sub-pixel motion reuses at most 4 × 4 masks
/// per glyph and shape.
pub(crate) const PHASE_STEPS: f32 = 4.0;

/// Splits a canvas coordinate into whole pixels and a sub-pixel phase in `1 / PHASE_STEPS` px.
fn snap_phase(value: f32) -> (i32, u8) {
	let cell = value.floor();
	let step = ((value - cell) * PHASE_STEPS).round();
	let cell = cell.clamp(-1.0e9, 1.0e9) as i32;
	if step >= PHASE_STEPS {
		(cell + 1, 0)
	} else {
		(cell, step.max(0.0) as u8)
	}
}

/// Exact `zeno` parameters (render px) of a [`GlyphShape`] on one glyph.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ShapeSpec {
	/// Non-zero fill, plus a round stroke of this width (faux bold).
	Fill { bold: Option<f32> },
	Stroke {
		width: f32,
		join: StrokeJoin,
		miter_limit: f32,
	},
}

impl ShapeSpec {
	/// `zeno` styles: the shape and, for a faux bold fill, the bold stroke.
	fn styles(self) -> (Style<'static>, Option<Style<'static>>) {
		match self {
			Self::Fill { bold } => {
				let bold = bold.map(|width| {
					let mut stroke = Stroke::new(width);
					stroke.join(Join::Round);
					Style::Stroke(stroke)
				});
				(Style::Fill(Fill::NonZero), bold)
			}
			Self::Stroke {
				width,
				join,
				miter_limit,
			} => {
				let mut stroke = Stroke::new(width);
				stroke.join(zeno_join(join)).miter_limit(miter_limit);
				(Style::Stroke(stroke), None)
			}
		}
	}

	fn key(self) -> MaskStyleKey {
		match self {
			Self::Fill { bold } => MaskStyleKey::Fill {
				faux_bold: bold.map(canonical_bits),
			},
			Self::Stroke {
				width,
				join,
				miter_limit,
			} => MaskStyleKey::Stroke {
				width: canonical_bits(width),
				join,
				miter_limit: canonical_bits(miter_limit),
			},
		}
	}
}

/// Shape rasterized from a [`PreparedGlyph`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum GlyphShape {
	/// Interior, expanded by faux bold.
	Fill,
	/// Centered stroke of `width` layer px around the faux bold expanded outline.
	Stroke {
		width: f32,
		join: StrokeJoin,
		miter_limit: f32,
	},
}

impl<'a> PreparedGlyph<'a> {
	/// `None` for empty glyphs (spaces), non-positive font sizes and singular transforms. With a
	/// `cache`, the outline comes from (and goes to) it. Without `color`, only the plain outline
	/// is drawn, even for color glyphs.
	pub(crate) fn new(
		glyph: &'a LaidOutGlyph,
		matrix: &Affine,
		color: Option<ColorPaint<'_>>,
		cache: Option<&'a GlyphMaskCache>,
	) -> Option<Self> {
		Self::placed(
			glyph,
			matrix,
			glyph.linear_transform(),
			[glyph.x, glyph.y],
			color,
			cache,
		)
	}

	/// Like [`Self::new`], drawn with `transform` (glyph outline → layer px, e.g. an animated
	/// [`nade_typography::GlyphEvalTransform::glyph_transform`]) instead of the glyph's own
	/// [`LaidOutGlyph::local_transform`]. Stroke widths and faux bold scale with whatever
	/// `transform` adds to the glyph's own scale.
	pub(crate) fn with_transform(
		glyph: &'a LaidOutGlyph,
		matrix: &Affine,
		transform: &Affine,
		color: Option<ColorPaint<'_>>,
		cache: Option<&'a GlyphMaskCache>,
	) -> Option<Self> {
		let linear = Affine {
			tx: 0.0,
			ty: 0.0,
			..*transform
		};
		Self::placed(glyph, matrix, linear, [transform.tx, transform.ty], color, cache)
	}

	/// `glyph_linear` (outline → layer px, linear) placed at the layer px `position`.
	fn placed(
		glyph: &'a LaidOutGlyph,
		matrix: &Affine,
		glyph_linear: Affine,
		position: [f32; 2],
		color: Option<ColorPaint<'_>>,
		cache: Option<&'a GlyphMaskCache>,
	) -> Option<Self> {
		if !(glyph.font_size.is_finite() && glyph.font_size > 0.0) {
			return None;
		}
		let linear = Affine {
			tx: 0.0,
			ty: 0.0,
			..*matrix
		}
		.then_apply(glyph_linear);
		let determinant = linear.determinant();
		if !determinant.is_finite() || determinant.abs() < 1e-12 {
			return None;
		}
		// The glyph's own transform goes into the outline (strokes expand after it); the rest
		// (layer and animator matrices) is baked into the size plus the residual.
		let own = glyph.linear_transform();
		let rest = linear.then_apply(own.inverse()?);
		let bake = rest.max_scale();
		if !(bake.is_finite() && bake > 1e-6) {
			return None;
		}
		let render_size = glyph.font_size * bake;
		let residual = rest.then_apply(Affine::scale(1.0 / bake, 1.0 / bake));
		let origin = matrix.apply(position);
		if !(origin[0].is_finite() && origin[1].is_finite()) {
			return None;
		}
		let plain = || match cache {
			Some(cache) => {
				let key = OutlineKey::new(glyph, render_size, &own, None);
				let outline = cache.outline(&key, || GlyphOutline::decode(glyph, render_size, &own))?;
				Some((outline, Some(key)))
			}
			None => Some((Arc::new(GlyphOutline::decode(glyph, render_size, &own)?), None)),
		};
		let colored = || {
			let glyph_colors = ColorGlyph::new(glyph, &color?, cache)?;
			let key = cache.map(|_| OutlineKey::new(glyph, render_size, &own, Some(glyph_colors.colors())));
			Some((ColorShape::new(glyph_colors, render_size, &own), key))
		};
		// Painted with the fill alone, a color glyph is its outline, or without one its silhouette.
		let is_filled = color.is_some_and(|color| color.style.paint == ColorGlyphPaint::Fill);
		let outline = if is_filled { plain() } else { None };
		let has_area = outline.as_ref().is_some_and(|(outline, _)| outline.has_area);
		let (shape, outline_key) = match (!has_area).then(colored).flatten() {
			Some((shape, key)) => (PreparedShape::Color(shape), key),
			None => {
				let (outline, key) = outline.or_else(plain)?;
				(PreparedShape::Outline(outline), key)
			}
		};
		let control = match &shape {
			PreparedShape::Outline(outline) => outline.control,
			PreparedShape::Color(color) => color.control()?,
		};
		// A picture has no outline to grow.
		let faux_bold = match &shape {
			PreparedShape::Outline(_) => glyph.faux_bold.max(0.0),
			PreparedShape::Color(_) => 0.0,
		};
		let placed = Affine {
			tx: origin[0],
			ty: origin[1],
			..residual
		};
		let bounds = Rect::from_points(
			[
				[control.min_x, control.min_y],
				[control.max_x, control.min_y],
				[control.max_x, control.max_y],
				[control.min_x, control.max_y],
			]
			.map(|corner| placed.apply(corner)),
		)?;
		// Layer px → render (outline) px for widths: the outline is in layer px (glyph transform
		// applied) times the bake; the residual then scales widths like the layer / animator
		// matrices (`Stroke::scale`), so animated glyphs scale their strokes.
		Some(Self {
			shape,
			outline_key,
			residual,
			origin,
			to_render: bake,
			faux_bold,
			residual_norm: (residual.a * residual.a
				+ residual.b * residual.b
				+ residual.c * residual.c
				+ residual.d * residual.d)
				.sqrt(),
			bounds,
		})
	}

	/// The outline to fill and stroke: for a color glyph, that of its picture.
	fn commands(&self, cache: Option<&GlyphMaskCache>) -> &[Command] {
		let outline = match &self.shape {
			PreparedShape::Outline(outline) => Some(outline),
			PreparedShape::Color(color) => color
				.silhouette
				.get_or_init(|| {
					let trace = || GlyphOutline::new(color.glyph.silhouette(&color.to_outline));
					match (cache, &self.outline_key) {
						(Some(cache), Some(key)) => cache.outline(key, trace),
						_ => trace().map(Arc::new),
					}
				})
				.as_ref(),
		};
		outline.map_or(&[], |outline| &outline.commands)
	}

	/// Canvas px the shape can reach beyond [`Self::bounds`] (stroke half width, miter spikes,
	/// faux bold, anti-aliasing).
	pub(crate) fn reach(&self, shape: GlyphShape) -> f32 {
		let (half_width, spike) = match shape {
			GlyphShape::Fill => (self.faux_bold, 1.0),
			GlyphShape::Stroke {
				width,
				join,
				miter_limit,
			} => (
				0.5 * width.max(0.0) + self.faux_bold,
				if join == StrokeJoin::Miter {
					miter_limit.max(1.0)
				} else {
					1.0
				},
			),
		};
		half_width * self.to_render * self.residual_norm * spike + 2.0
	}

	/// Exact `zeno` parameters of `shape` (a faux bold fill is the fill plus a round stroke).
	/// `None` when nothing would be drawn.
	fn spec(&self, shape: GlyphShape) -> Option<ShapeSpec> {
		match shape {
			GlyphShape::Fill => Some(ShapeSpec::Fill {
				bold: (self.faux_bold > 0.0).then_some(2.0 * self.faux_bold * self.to_render),
			}),
			GlyphShape::Stroke {
				width,
				join,
				miter_limit,
			} => {
				let width = width.max(0.0) + 2.0 * self.faux_bold;
				if !(width.is_finite() && width > 0.0) {
					return None;
				}
				Some(ShapeSpec::Stroke {
					width: width * self.to_render,
					join,
					miter_limit: miter_limit.max(1.0),
				})
			}
		}
	}

	/// `zeno` stroke / fill styles of `shape`.
	fn styles(&self, shape: GlyphShape) -> Option<(Style<'static>, Option<Style<'static>>)> {
		self.spec(shape).map(ShapeSpec::styles)
	}

	fn transform(&self, shift: [f32; 2]) -> Transform {
		// zeno: out.x = x·xx + y·yx + x0, out.y = x·xy + y·yy + y0. Both spaces are +Y down here.
		Transform::new(
			self.residual.a,
			self.residual.b,
			self.residual.c,
			self.residual.d,
			self.origin[0] + shift[0],
			self.origin[1] + shift[1],
		)
	}

	/// Rasterizes `shape` with its own tight placement.
	fn render_mask(&self, shape: GlyphShape) -> Option<GlyphMask> {
		let (style, extra) = self.styles(shape)?;
		let transform = Some(self.transform([0.0, 0.0]));
		let render = |style: Style<'_>| -> GlyphMask {
			let (data, placement) = Mask::new(self.commands(None))
				.style(style)
				.transform(transform)
				.render();
			GlyphMask {
				width: placement.width,
				height: placement.height,
				left: placement.left,
				top: placement.top,
				data,
			}
		};
		let mask = render(style);
		let mask = match extra {
			Some(extra) => mask.union_max(&render(extra)),
			None => mask,
		};
		(!mask.is_empty()).then_some(mask)
	}

	/// Canvas pixels `shape` (moved by `shift`) can touch.
	fn reach_rect(&self, shape: GlyphShape, shift: [f32; 2]) -> [i32; 4] {
		let reach = self.reach(shape);
		pixel_rect(&Rect::new(
			self.bounds.min_x + shift[0] - reach,
			self.bounds.min_y + shift[1] - reach,
			self.bounds.max_x + shift[0] + reach,
			self.bounds.max_y + shift[1] + reach,
		))
	}

	/// The glyph draws in colors of its own.
	pub(crate) fn is_colored(&self) -> bool {
		matches!(self.shape, PreparedShape::Color(_))
	}

	/// Rasterizes the glyph's interior into the canvas pixels `target_rect`:
	/// `merge(index, coverage, color)` is called for every pixel with ink. `color` is the straight
	/// sRGB color of a color glyph, `None` for plain glyphs. The two alphas multiply to that of the
	/// glyph's picture: all of it is coverage, unless the picture shall be `solid`. Then a
	/// translucent interior is fully covered by a translucent color, like a plain glyph with a
	/// translucent fill, so that strokes end at its edge instead of showing through.
	pub(crate) fn rasterize_fill(
		&self,
		target_rect: [i32; 4],
		solid: bool,
		buffers: &mut RasterBuffers,
		cache: Option<&GlyphMaskCache>,
		mut merge: impl FnMut(usize, u8, Option<[f32; 4]>),
	) {
		let PreparedShape::Color(color) = &self.shape else {
			self.rasterize(
				GlyphShape::Fill,
				[0.0, 0.0],
				target_rect,
				target_rect,
				buffers,
				cache,
				|index, value| merge(index, value, None),
			);
			return;
		};
		let place = |x: f32, y: f32| {
			let placed = Affine {
				tx: x,
				ty: y,
				..self.residual
			};
			placed.then_apply(color.to_outline)
		};
		let [left, top, right, bottom] = target_rect;
		// One pixel more: `solid` looks at the neighbors.
		let around = [left - 1, top - 1, right + 1, bottom + 1];
		let Some(reach) = intersect(self.reach_rect(GlyphShape::Fill, [0.0, 0.0]), around) else {
			return;
		};
		// Same rules as the masks: glyphs of a cacheable size are drawn whole at a 1/4 px phase,
		// bigger ones where they are, clipped.
		let whole = self.reach_rect(GlyphShape::Fill, [0.0, 0.0]);
		let estimate = (whole[2] - whole[0]) as usize * (whole[3] - whole[1]) as usize;
		let (cell_x, phase_x) = snap_phase(self.origin[0]);
		let (cell_y, phase_y) = snap_phase(self.origin[1]);
		let draw_phase = || {
			let matrix = place(f32::from(phase_x) / PHASE_STEPS, f32::from(phase_y) / PHASE_STEPS);
			color.glyph.draw(&matrix, color.glyph.pixel_bounds(&matrix)?)
		};
		let cached;
		let owned;
		let (picture, offset): (Option<&ColorPicture>, [i32; 2]) = if estimate > MAX_CACHED_MASK_BYTES {
			owned = color.glyph.draw(&place(self.origin[0], self.origin[1]), reach);
			(owned.as_ref(), [0, 0])
		} else if let (Some(cache), Some(outline)) = (cache, &self.outline_key) {
			let key = ColorPictureKey {
				outline: outline.clone(),
				linear: [self.residual.a, self.residual.b, self.residual.c, self.residual.d].map(canonical_bits),
				phase: [phase_x, phase_y],
			};
			cached = cache.picture(&key, draw_phase);
			(cached.as_deref(), [cell_x, cell_y])
		} else {
			owned = draw_phase();
			(owned.as_ref(), [cell_x, cell_y])
		};
		let Some(picture) = picture else {
			return;
		};
		let (left, top) = (offset[0] + picture.left, offset[1] + picture.top);
		let placed = [left, top, left + picture.width as i32, top + picture.height as i32];
		let Some([x0, y0, x1, y1]) = intersect(placed, target_rect) else {
			return;
		};
		let interior = solid.then(|| {
			let area = [x0 - 1, y0 - 1, x1 + 1, y1 + 1];
			let width = (area[2] - area[0]) as usize;
			let mut mask = vec![0_u8; width * (area[3] - area[1]) as usize];
			self.rasterize(
				GlyphShape::Fill,
				[0.0, 0.0],
				area,
				area,
				buffers,
				cache,
				|index, value| {
					mask[index] = mask[index].max(value);
				},
			);
			(mask, width)
		});
		let target_width = (target_rect[2] - target_rect[0]) as usize;
		for y in y0..y1 {
			let source = (y - top) as usize * picture.width as usize;
			let target = (y - target_rect[1]) as usize * target_width;
			for x in x0..x1 {
				let [r, g, b, alpha] = picture.data[source + (x - left) as usize];
				if alpha == 0 {
					continue;
				}
				let coverage = match &interior {
					Some((mask, width)) if alpha < 255 => {
						let index = (y - y0 + 1) as usize * width + (x - x0 + 1) as usize;
						solid_coverage(picture, [x - left, y - top], mask, *width, index)
					}
					_ => alpha,
				};
				let [r, g, b] = [r, g, b].map(|value| f32::from(value) / f32::from(alpha));
				let color = [r, g, b, f32::from(alpha) / f32::from(coverage)];
				merge(target + (x - target_rect[0]) as usize, coverage, Some(color));
			}
		}
	}

	/// Rasterizes `shape`, moved by `shift` canvas px, into the pixels `area` of a row major
	/// buffer over `target_rect`, like [`Self::rasterize_into`].
	///
	/// Glyphs whose mask fits in [`MAX_CACHED_MASK_BYTES`] are rasterized whole at their
	/// sub-pixel phase (1/4 px) and blitted at their whole-pixel position, through `cache` when
	/// given: the result is the same with or without a cache, and a layer that only translates
	/// reuses its masks. Bigger glyphs are rasterized directly, clipped to `area`.
	#[allow(clippy::too_many_arguments)]
	pub(crate) fn rasterize(
		&self,
		shape: GlyphShape,
		shift: [f32; 2],
		area: [i32; 4],
		target_rect: [i32; 4],
		buffers: &mut RasterBuffers,
		cache: Option<&GlyphMaskCache>,
		mut merge: impl FnMut(usize, u8),
	) {
		let Some(spec) = self.spec(shape) else {
			return;
		};
		let reach = self.reach_rect(shape, shift);
		if intersect(reach, area).is_none() {
			return;
		}
		let estimate = (reach[2] - reach[0]) as usize * (reach[3] - reach[1]) as usize;
		if estimate > MAX_CACHED_MASK_BYTES {
			self.rasterize_into(shape, shift, area, target_rect, buffers, cache, merge);
			return;
		}
		let (cell_x, phase_x) = snap_phase(self.origin[0] + shift[0]);
		let (cell_y, phase_y) = snap_phase(self.origin[1] + shift[1]);
		let phase = [phase_x, phase_y];
		let mut render = || self.render_phase_mask(spec, phase, &mut buffers.scratch, cache);
		let cached;
		let owned;
		let mask = match (cache, &self.outline_key) {
			(Some(cache), Some(outline)) => {
				let key = GlyphMaskKey {
					outline: outline.clone(),
					linear: [self.residual.a, self.residual.b, self.residual.c, self.residual.d].map(canonical_bits),
					style: spec.key(),
					phase,
				};
				cached = cache.mask(&key, render);
				cached.as_deref()
			}
			_ => {
				owned = render();
				owned.as_ref()
			}
		};
		let Some(mask) = mask else {
			return;
		};
		let (left, top) = (cell_x + mask.left, cell_y + mask.top);
		let placed = [left, top, left + mask.width as i32, top + mask.height as i32];
		let Some([x0, y0, x1, y1]) = intersect(placed, area) else {
			return;
		};
		let target_width = (target_rect[2] - target_rect[0]) as usize;
		for y in y0..y1 {
			let source = (y - top) as usize * mask.width as usize;
			let target = (y - target_rect[1]) as usize * target_width;
			for x in x0..x1 {
				let value = mask.data[source + (x - left) as usize];
				if value > 0 {
					merge(target + (x - target_rect[0]) as usize, value);
				}
			}
		}
	}

	/// The whole mask of `spec` placed at the sub-pixel `phase` (1 / [`PHASE_STEPS`] px) of the canvas pixel
	/// grid: `left` / `top` are relative to the glyph's whole-pixel cell. Faux bold fills are
	/// max-unioned with their bold stroke.
	fn render_phase_mask(
		&self,
		spec: ShapeSpec,
		phase: [u8; 2],
		scratch: &mut zeno::Scratch,
		cache: Option<&GlyphMaskCache>,
	) -> Option<GlyphMask> {
		let (style, extra) = spec.styles();
		let transform = Transform::new(
			self.residual.a,
			self.residual.b,
			self.residual.c,
			self.residual.d,
			f32::from(phase[0]) / PHASE_STEPS,
			f32::from(phase[1]) / PHASE_STEPS,
		);
		let mut render = |style: Style<'_>| -> GlyphMask {
			let (data, placement) = Mask::with_scratch(self.commands(cache), scratch)
				.style(style)
				.transform(Some(transform))
				.render();
			GlyphMask {
				width: placement.width,
				height: placement.height,
				left: placement.left,
				top: placement.top,
				data,
			}
		};
		let mask = render(style);
		let mask = match extra {
			Some(extra) => mask.union_max(&render(extra)),
			None => mask,
		};
		(!mask.is_empty()).then_some(mask)
	}

	/// Rasterizes `shape`, moved by `shift` canvas px, into the canvas pixels `[x0, x1) × [y0, y1)`
	/// only (`area`) of a row major buffer over `target_rect`: `merge(index, coverage)` is called
	/// for every non-zero coverage value (once per `zeno` style: a faux bold fill visits a pixel
	/// twice), `index` being the pixel's index in the target buffer.
	#[allow(clippy::too_many_arguments)]
	fn rasterize_into(
		&self,
		shape: GlyphShape,
		shift: [f32; 2],
		area: [i32; 4],
		target_rect: [i32; 4],
		buffers: &mut RasterBuffers,
		cache: Option<&GlyphMaskCache>,
		mut merge: impl FnMut(usize, u8),
	) {
		let Some((style, extra)) = self.styles(shape) else {
			return;
		};
		let Some([x0, y0, x1, y1]) = intersect(self.reach_rect(shape, shift), area) else {
			return;
		};
		let (width, height) = ((x1 - x0) as usize, (y1 - y0) as usize);
		let target_width = (target_rect[2] - target_rect[0]) as usize;
		let local = [shift[0] - x0 as f32, shift[1] - y0 as f32];
		for style in std::iter::once(style).chain(extra) {
			buffers.mask.clear();
			buffers.mask.resize(width * height, 0);
			Mask::with_scratch(self.commands(cache), &mut buffers.scratch)
				.style(style)
				.transform(Some(self.transform(local)))
				.size(width as u32, height as u32)
				.render_into(&mut buffers.mask, None);
			for row in 0..height {
				let source = &buffers.mask[row * width..(row + 1) * width];
				let start = (y0 - target_rect[1]) as usize + row;
				let start = start * target_width + (x0 - target_rect[0]) as usize;
				for (column, value) in source.iter().enumerate() {
					if *value > 0 {
						merge(start + column, *value);
					}
				}
			}
		}
	}
}

/// How much of pixel `at` of `picture` the drawn shape covers, whatever its opacity: all of it
/// inside the silhouette (`mask`, `width` wide, the pixel at `index`), and on its edge the alpha
/// relative to the most opaque pixel around. Outside, everything is as faint as it looks.
fn solid_coverage(picture: &ColorPicture, at: [i32; 2], mask: &[u8], width: usize, index: usize) -> u8 {
	let rows = [index - width, index, index + width];
	let around = rows.iter().flat_map(|row| &mask[row - 1..=row + 1]);
	let (least, most) = around.fold((255_u8, 0_u8), |(least, most), value| {
		(least.min(*value), most.max(*value))
	});
	let alpha = |x: i32, y: i32| {
		let is_inside = (0..picture.width as i32).contains(&x) && (0..picture.height as i32).contains(&y);
		if is_inside {
			picture.data[y as usize * picture.width as usize + x as usize][3]
		} else {
			0
		}
	};
	let own = alpha(at[0], at[1]);
	if least == 255 {
		return 255;
	}
	if most == 0 {
		return own;
	}
	let peak = (-1..=1)
		.flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
		.map(|(dx, dy)| alpha(at[0] + dx, at[1] + dy))
		.fold(own, u8::max);
	(u32::from(own) * 255 / u32::from(peak)) as u8
}

/// Reusable per-glyph mask memory.
#[derive(Default)]
pub(crate) struct RasterBuffers {
	mask: Vec<u8>,
	scratch: zeno::Scratch,
}

pub(crate) fn command_points(command: &Command) -> impl Iterator<Item = [f32; 2]> {
	let points: [Option<Point>; 3] = match *command {
		Command::MoveTo(point) | Command::LineTo(point) => [Some(point), None, None],
		Command::QuadTo(control, point) => [Some(control), Some(point), None],
		Command::CurveTo(first, second, point) => [Some(first), Some(second), Some(point)],
		Command::Close => [None, None, None],
	};
	points.into_iter().flatten().map(|point| [point.x, point.y])
}

/// Maps every point of `commands` through `matrix`.
fn map_commands(commands: &mut [Command], matrix: &Affine) {
	let map = |point: &mut Point| {
		let [x, y] = matrix.apply([point.x, point.y]);
		*point = Point::new(x, y);
	};
	for command in commands {
		match command {
			Command::MoveTo(point) | Command::LineTo(point) => map(point),
			Command::QuadTo(control, point) => {
				map(control);
				map(point);
			}
			Command::CurveTo(first, second, point) => {
				map(first);
				map(second);
				map(point);
			}
			Command::Close => {}
		}
	}
}

/// Canvas pixels `[left, top, right, bottom)` touched by `rect` (rounded outward).
pub(crate) fn pixel_rect(rect: &Rect) -> [i32; 4] {
	let clamp = |value: f32| value.clamp(-1.0e9, 1.0e9) as i32;
	[
		clamp(rect.min_x.floor()),
		clamp(rect.min_y.floor()),
		clamp(rect.max_x.ceil()),
		clamp(rect.max_y.ceil()),
	]
}

/// Overlap of two pixel rects, `None` when empty.
pub(crate) fn intersect(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
	let rect = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
	(rect[0] < rect[2] && rect[1] < rect[3]).then_some(rect)
}

/// Rasterizes one glyph through `matrix` (layer px → canvas px). `None` for empty glyphs
/// (spaces), non-positive font sizes and singular transforms.
pub fn rasterize_glyph_mask(glyph: &LaidOutGlyph, matrix: &Affine, style: MaskStyle) -> Option<GlyphMask> {
	let prepared = PreparedGlyph::new(glyph, matrix, None, None)?;
	let shape = match style {
		MaskStyle::Fill => GlyphShape::Fill,
		MaskStyle::Stroke {
			width,
			join,
			miter_limit,
		} => GlyphShape::Stroke {
			width,
			join,
			miter_limit,
		},
	};
	prepared.render_mask(shape)
}

fn zeno_join(join: StrokeJoin) -> Join {
	match join {
		StrokeJoin::Round => Join::Round,
		StrokeJoin::Miter => Join::Miter,
		StrokeJoin::Bevel => Join::Bevel,
	}
}

/// Renders `layout` into a new premultiplied RGBA8 buffer of `width × height` with the full
/// layered pipeline of [`render_text_layer`] (opacity 1, source-over).
pub fn rasterize_text_to_rgba(
	layout: &TextLayout,
	evaluated: &EvaluatedText,
	matrix: &Affine,
	width: u32,
	height: u32,
) -> Vec<u8> {
	let mut pixels = vec![0_u8; width as usize * height as usize * 4];
	if let Some(layer) = render_text_layer(layout, evaluated, matrix, [width, height]) {
		layer.composite_onto_rgba8(&mut pixels, width, height, 1.0);
	}
	pixels
}

/// Source-over of `color` (straight RGBA) through `mask` into premultiplied RGBA8 `pixels`.
pub fn composite_mask(pixels: &mut [u8], width: u32, height: u32, mask: &GlyphMask, color: [f32; 4]) {
	let alpha = color[3].clamp(0.0, 1.0);
	let premultiplied = [
		color[0].clamp(0.0, 1.0) * alpha,
		color[1].clamp(0.0, 1.0) * alpha,
		color[2].clamp(0.0, 1.0) * alpha,
		alpha,
	];
	let x_start = mask.left.max(0);
	let y_start = mask.top.max(0);
	let x_end = (mask.left + mask.width as i32).min(width as i32);
	let y_end = (mask.top + mask.height as i32).min(height as i32);
	for y in y_start..y_end {
		let mask_row = (y - mask.top) as usize * mask.width as usize;
		let pixel_row = y as usize * width as usize;
		for x in x_start..x_end {
			let coverage = mask.data[mask_row + (x - mask.left) as usize];
			if coverage == 0 {
				continue;
			}
			let coverage = f32::from(coverage) / 255.0;
			let offset = (pixel_row + x as usize) * 4;
			let source_alpha = premultiplied[3] * coverage;
			for channel in 0..4 {
				let destination = f32::from(pixels[offset + channel]) / 255.0;
				let value = premultiplied[channel] * coverage + destination * (1.0 - source_alpha);
				pixels[offset + channel] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
			}
		}
	}
}

/// Collects outline commands, flipping `skrifa`'s +Y up to +Y down.
#[derive(Default)]
pub(crate) struct CommandPen {
	commands: Vec<Command>,
}

impl CommandPen {
	/// The collected outline through `matrix`.
	pub(crate) fn mapped(mut self, matrix: &Affine) -> Vec<Command> {
		map_commands(&mut self.commands, matrix);
		self.commands
	}
}

impl OutlinePen for CommandPen {
	fn move_to(&mut self, x: f32, y: f32) {
		self.commands.push(Command::MoveTo(Point::new(x, -y)));
	}

	fn line_to(&mut self, x: f32, y: f32) {
		self.commands.push(Command::LineTo(Point::new(x, -y)));
	}

	fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
		self.commands
			.push(Command::QuadTo(Point::new(cx0, -cy0), Point::new(x, -y)));
	}

	fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
		self.commands.push(Command::CurveTo(
			Point::new(cx0, -cy0),
			Point::new(cx1, -cy1),
			Point::new(x, -y),
		));
	}

	fn close(&mut self) {
		self.commands.push(Command::Close);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_typography::font_catalog::FontCatalog;
	use nade_typography::layout::layout_text;
	use nade_typography::model::appearance::TextStroke;
	use nade_typography::model::document::TextDocument;

	fn glyph_a() -> LaidOutGlyph {
		let catalog = FontCatalog::with_bundled_only();
		let layout = layout_text(&TextDocument::new("A").evaluate(0.0), &catalog);
		layout.glyphs[0].clone()
	}

	/// Every row and column between the first and last covered one has coverage: no gaps.
	fn assert_solid(mask: &GlyphMask) {
		assert!(!mask.is_empty());
		let width = mask.width as usize;
		let rows: Vec<bool> = mask
			.data
			.chunks(width)
			.map(|row| row.iter().any(|value| *value > 0))
			.collect();
		let first = rows.iter().position(|row| *row).unwrap();
		let last = rows.iter().rposition(|row| *row).unwrap();
		assert!(rows[first..=last].iter().all(|row| *row), "empty row inside the glyph");
		let columns: Vec<bool> = (0..width)
			.map(|column| (0..mask.height as usize).any(|row| mask.data[row * width + column] > 0))
			.collect();
		let first = columns.iter().position(|column| *column).unwrap();
		let last = columns.iter().rposition(|column| *column).unwrap();
		assert!(
			columns[first..=last].iter().all(|column| *column),
			"empty column inside the glyph"
		);
	}

	#[test]
	fn renders_a_at_identity() {
		let glyph = glyph_a();
		let mask = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		assert_solid(&mask);
		// The apex sits above the baseline: the mask is above `y` and starts near `x`.
		assert!(mask.top < glyph.y as i32);
		assert!(mask.top + mask.height as i32 <= glyph.y.ceil() as i32 + 1);
		assert!((mask.left - glyph.x as i32).abs() < 48);
		// Peak coverage is fully opaque somewhere in the stems.
		assert_eq!(mask.data.iter().max(), Some(&255));
	}

	#[test]
	fn renders_rotated_and_scaled_without_gaps() {
		let glyph = glyph_a();
		let identity = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		let base = identity.total_coverage() as f32;

		let rotated = rasterize_glyph_mask(&glyph, &Affine::rotate(30.0), MaskStyle::Fill).unwrap();
		assert_solid(&rotated);
		assert!((rotated.total_coverage() as f32 / base - 1.0).abs() < 0.05);

		let uniform = rasterize_glyph_mask(&glyph, &Affine::scale(1.5, 1.5), MaskStyle::Fill).unwrap();
		assert_solid(&uniform);
		assert!((uniform.total_coverage() as f32 / base - 2.25).abs() < 0.1);

		let tall = rasterize_glyph_mask(&glyph, &Affine::scale(1.0, 3.0), MaskStyle::Fill).unwrap();
		assert_solid(&tall);
		assert!((tall.total_coverage() as f32 / base - 3.0).abs() < 0.15);
		assert!(tall.height > identity.height * 2);
		assert!(tall.width.abs_diff(identity.width) <= 2);
	}

	#[test]
	fn glyph_transform_is_applied() {
		let mut glyph = glyph_a();
		let identity = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		glyph.scale_xy = [2.0, 1.0];
		let wide = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		assert!(wide.width > identity.width * 3 / 2);
		assert!(wide.height.abs_diff(identity.height) <= 1);

		glyph.scale_xy = [1.0, 1.0];
		glyph.rotation_deg = 90.0;
		let sideways = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		// Rotated clockwise: the glyph's top points right, so ink lies right of the origin.
		assert!(sideways.left >= glyph.x as i32 - 2);
		assert!(sideways.width.abs_diff(identity.height) <= 2);

		glyph.rotation_deg = 0.0;
		glyph.faux_italic = 15.0;
		let italic = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		// The slant moves the apex (top row ink) to the right, the baseline stays put.
		let apex_x = |mask: &GlyphMask| {
			let row = &mask.data[..mask.width as usize];
			let covered: Vec<usize> = (0..row.len()).filter(|column| row[*column] > 0).collect();
			mask.left as f32 + (covered[0] + covered[covered.len() - 1]) as f32 * 0.5
		};
		assert!(apex_x(&italic) > apex_x(&identity) + 4.0);
		assert_eq!(italic.top, identity.top);

		glyph.faux_italic = 0.0;
		glyph.faux_bold = 2.0;
		let bold = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		assert!(bold.total_coverage() > identity.total_coverage());
	}

	#[test]
	fn stroke_is_larger_than_fill() {
		let glyph = glyph_a();
		let fill = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
		let stroke = rasterize_glyph_mask(
			&glyph,
			&Affine::IDENTITY,
			MaskStyle::Stroke {
				width: 8.0,
				join: StrokeJoin::Round,
				miter_limit: 4.0,
			},
		)
		.unwrap();
		assert!(stroke.width > fill.width && stroke.height > fill.height);
		assert!(stroke.left < fill.left && stroke.top < fill.top);
		// The stroke width scales with the layer.
		let scaled = rasterize_glyph_mask(
			&glyph,
			&Affine::scale(2.0, 2.0),
			MaskStyle::Stroke {
				width: 8.0,
				join: StrokeJoin::Miter,
				miter_limit: 4.0,
			},
		)
		.unwrap();
		assert!(scaled.width >= stroke.width * 2 - 4);
	}

	/// Most common length of the covered runs (coverage ≥ 50 %, 2..=20 px: band crossings, not
	/// runs along a band) along rows and along columns.
	fn typical_runs(mask: &GlyphMask) -> (usize, usize) {
		let (width, height) = (mask.width as usize, mask.height as usize);
		let covered = |x: usize, y: usize| mask.data[y * width + x] >= 128;
		let mode = |outer: usize, inner: usize, at: &dyn Fn(usize, usize) -> bool| {
			let mut counts = [0_usize; 21];
			for line in 0..outer {
				let mut run = 0;
				for step in 0..=inner {
					if step < inner && at(line, step) {
						run += 1;
					} else if run > 0 {
						if (2..=20).contains(&run) {
							counts[run] += 1;
						}
						run = 0;
					}
				}
			}
			(0..counts.len()).max_by_key(|run| counts[*run]).unwrap_or(0)
		};
		(
			mode(height, width, &|y, x| covered(x, y)),
			mode(width, height, &|x, y| covered(x, y)),
		)
	}

	#[test]
	fn stroke_width_is_uniform_under_glyph_scale_and_tate_chu_yoko() {
		use nade_typography::layout::GlyphOrientation;
		use nade_typography::model::paragraph::WritingMode;
		let stroke = MaskStyle::Stroke {
			width: 6.0,
			join: StrokeJoin::Round,
			miter_limit: 4.0,
		};
		// Horizontally squeezed "I" (and the stretched one): the stroke band is 6 px both ways.
		let catalog = FontCatalog::with_bundled_only();
		let mut glyph = {
			let mut document = TextDocument::new("I");
			document.default_style.font_size = 160.0;
			layout_text(&document.evaluate(0.0), &catalog).glyphs[0].clone()
		};
		for scale in [[1.0, 1.0], [0.5, 1.0], [1.0, 0.5], [2.0, 1.0]] {
			glyph.scale_xy = scale;
			let mask = rasterize_glyph_mask(&glyph, &Affine::IDENTITY, stroke).unwrap();
			let (across, down) = typical_runs(&mask);
			assert!(
				across.abs_diff(6) <= 1 && down.abs_diff(6) <= 1,
				"{scale:?}: {across} across, {down} down"
			);
		}

		// Tate-chu-yoko "1234" is compressed into one em; its strokes are not.
		let mut document = TextDocument::new("1234");
		document.default_style.font_size = 160.0;
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.auto_tate_chu_yoko_digits = 4;
		let layout = layout_text(&document.evaluate(0.0), &catalog);
		let digits: Vec<&LaidOutGlyph> = layout
			.glyphs
			.iter()
			.filter(|glyph| glyph.orientation == GlyphOrientation::TateChuYoko)
			.collect();
		assert_eq!(digits.len(), 4);
		assert!(digits[0].scale_xy[0] < 0.6, "compressed: {:?}", digits[0].scale_xy);
		// "1" is a narrow stem with a steep flag (no horizontal part): check its vertical band only.
		for (index, digit) in digits.into_iter().enumerate() {
			let mask = rasterize_glyph_mask(digit, &Affine::IDENTITY, stroke).unwrap();
			let (across, down) = typical_runs(&mask);
			let down = if index == 0 { 6 } else { down };
			assert!(
				across.abs_diff(6) <= 1 && down.abs_diff(6) <= 1,
				"glyph {}: {across} across, {down} down",
				digit.glyph_id
			);
		}

		// A layer scale still scales strokes (uniformly).
		glyph.scale_xy = [0.5, 1.0];
		let mask = rasterize_glyph_mask(&glyph, &Affine::scale(2.0, 2.0), stroke).unwrap();
		let (across, down) = typical_runs(&mask);
		assert!(across.abs_diff(12) <= 1 && down.abs_diff(12) <= 1, "{across}, {down}");
	}

	#[test]
	fn degenerate_inputs_are_safe() {
		let mut glyph = glyph_a();
		assert!(rasterize_glyph_mask(&glyph, &Affine::scale(0.0, 1.0), MaskStyle::Fill).is_none());
		assert!(
			rasterize_glyph_mask(
				&glyph,
				&Affine {
					tx: f32::NAN,
					..Affine::IDENTITY
				},
				MaskStyle::Fill
			)
			.is_none()
		);
		let zero_stroke = MaskStyle::Stroke {
			width: 0.0,
			join: StrokeJoin::Round,
			miter_limit: 4.0,
		};
		assert!(rasterize_glyph_mask(&glyph, &Affine::IDENTITY, zero_stroke).is_none());
		glyph.font_size = 0.0;
		assert!(rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).is_none());
		glyph.font_size = -5.0;
		assert!(rasterize_glyph_mask(&glyph, &Affine::IDENTITY, MaskStyle::Fill).is_none());

		let catalog = FontCatalog::with_bundled_only();
		let empty = TextDocument::new("").evaluate(0.0);
		let layout = layout_text(&empty, &catalog);
		assert!(
			rasterize_text_to_rgba(&layout, &empty, &Affine::IDENTITY, 16, 16)
				.iter()
				.all(|value| *value == 0)
		);

		let mut tiny = TextDocument::new("abc");
		tiny.default_style.font_size = 0.0;
		let tiny = tiny.evaluate(0.0);
		let layout = layout_text(&tiny, &catalog);
		let pixels = rasterize_text_to_rgba(&layout, &tiny, &Affine::translate(8.0, 8.0), 16, 16);
		assert!(pixels.iter().all(|value| *value == 0));

		let space = TextDocument::new(" ").evaluate(0.0);
		let layout = layout_text(&space, &catalog);
		assert!(rasterize_glyph_mask(&layout.glyphs[0], &Affine::IDENTITY, MaskStyle::Fill).is_none());
	}

	#[test]
	fn text_renders_into_rgba() {
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::new("Hi");
		document.appearance.add_stroke(TextStroke {
			color: [1.0, 0.0, 0.0, 1.0],
			..TextStroke::default()
		});
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, &catalog);
		// The block is centered on the origin; put the origin in the middle of the canvas.
		let matrix = Affine::translate(64.0, 32.0);
		let pixels = rasterize_text_to_rgba(&layout, &evaluated, &matrix, 128, 64);
		let pixel = |x: usize, y: usize| &pixels[(y * 128 + x) * 4..(y * 128 + x) * 4 + 4];
		let opaque = (0..64)
			.flat_map(|y| (0..128).map(move |x| (x, y)))
			.filter(|(x, y)| pixel(*x, *y)[3] == 255)
			.count();
		assert!(opaque > 100);
		// White fill on top of the red stroke: some pure white and some pure red pixels.
		assert!((0..64).any(|y| (0..128).any(|x| pixel(x, y) == [255, 255, 255, 255])));
		assert!((0..64).any(|y| (0..128).any(|x| pixel(x, y) == [255, 0, 0, 255])));
	}

	#[test]
	fn union_max_merges_placements() {
		let a = GlyphMask {
			width: 2,
			height: 1,
			left: 0,
			top: 0,
			data: vec![10, 20],
		};
		let b = GlyphMask {
			width: 1,
			height: 2,
			left: 1,
			top: 0,
			data: vec![30, 40],
		};
		let merged = a.union_max(&b);
		assert_eq!((merged.width, merged.height, merged.left, merged.top), (2, 2, 0, 0));
		assert_eq!(merged.data, vec![10, 30, 0, 40]);
		assert_eq!(merged.coverage_at(1, 1), 40);
		assert_eq!(merged.coverage_at(5, 5), 0);
	}

	#[test]
	fn vertical_text_with_tate_chu_yoko_renders() {
		use nade_typography::layout::GlyphOrientation;
		use nade_typography::model::paragraph::WritingMode;
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::new("ab 12 cd");
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.auto_tate_chu_yoko_digits = 2;
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, &catalog);
		let tcy: Vec<&LaidOutGlyph> = layout
			.glyphs
			.iter()
			.filter(|glyph| glyph.orientation == GlyphOrientation::TateChuYoko)
			.collect();
		assert_eq!(tcy.len(), 2);

		// Each tate-chu-yoko digit has upright ink inside its own cluster slice.
		let axis = -layout.lines[0].baseline_or_center;
		let mut unit: Option<Rect> = None;
		for glyph in &tcy {
			let mask = rasterize_glyph_mask(glyph, &Affine::IDENTITY, MaskStyle::Fill).unwrap();
			assert!(mask.total_coverage() > 0);
			assert_solid(&mask);
			let cluster = &layout.clusters[glyph.cluster_index];
			let slice = cluster.bounds.expand(2.0);
			assert!(
				slice.contains(mask.bounds().center()),
				"{:?} outside {slice:?}",
				mask.bounds()
			);
			unit = Some(unit.map_or(mask.bounds(), |unit| unit.union(&mask.bounds())));
		}
		let unit = unit.unwrap();
		assert!((unit.center()[0] - axis).abs() < 3.0, "ink centered on the column axis");
		// Compressed into one em (plus anti-aliasing).
		assert!(unit.width() < 48.0 + 2.0);

		// The whole layout renders into a buffer with ink.
		let [width, height] = [96_u32, 320_u32];
		let center = layout.layout_bounds.center();
		let matrix = Affine::translate(width as f32 * 0.5 - center[0], height as f32 * 0.5 - center[1]);
		let pixels = rasterize_text_to_rgba(&layout, &evaluated, &matrix, width, height);
		let ink = pixels.chunks(4).filter(|pixel| pixel[3] > 0).count();
		assert!(ink > 200, "{ink} ink pixels");
		// Ink near the unit's slot in the buffer.
		let slot = layout.clusters[tcy[0].cluster_index].bounds;
		let row_ink = |y: i32| {
			let y = (y as f32 + matrix.ty) as usize;
			(0..width as usize)
				.filter(|x| pixels[(y * width as usize + x) * 4 + 3] > 0)
				.count()
		};
		let middle = ((slot.min_y + slot.max_y) * 0.5) as i32;
		assert!(row_ink(middle) > 0);
	}
}
