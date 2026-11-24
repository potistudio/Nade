//! Glyph outline rasterization with `skrifa` outlines and `zeno` coverage masks.
//!
//! Coordinate conventions:
//! * `skrifa` outlines are +Y up; layer-local and canvas space are +Y down. The outline pen flips
//!   Y, so every `zeno` path below is +Y down and `zeno` renders with its default top-left origin.
//! * `matrix` ([`Affine`]) maps layer-local px to canvas px.
//!
//! Like the legacy renderer, the largest scale of the full glyph transform is baked into the
//! outline size (`render_size = font_size * max_scale`) and only the residual linear transform
//! (layer matrix · glyph rotation · horizontal / vertical scale · faux italic skew, divided by
//! `max_scale`) plus the translation is handed to `zeno`. Transforming the vector outline (never
//! the rasterized pixels) means rotated, enlarged or anisotropically scaled glyphs have no
//! screen-door gaps.

use skrifa::instance::Size;
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{GlyphId, MetadataProvider};
use zeno::{Command, Fill, Join, Mask, Point, Stroke, Style, Transform};

use nade_core::Affine;

use crate::layout::{LaidOutGlyph, Rect, TextLayout};
use crate::model::appearance::{FillStyle, PaintOrder, StrokeJoin, StrokePosition};
use crate::model::document::EvaluatedText;
use crate::shaper::skrifa_location;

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
	crate::layout::note_outline_read();
	let mut pen = CommandPen::default();
	outline
		.draw(DrawSettings::unhinted(Size::new(size), &location), &mut pen)
		.ok()?;
	(!pen.commands.is_empty()).then_some(pen.commands)
}

/// Rasterizes one glyph through `matrix` (layer px → canvas px). `None` for empty glyphs
/// (spaces), non-positive font sizes and singular transforms.
pub fn rasterize_glyph_mask(glyph: &LaidOutGlyph, matrix: &Affine, style: MaskStyle) -> Option<GlyphMask> {
	if !(glyph.font_size.is_finite() && glyph.font_size > 0.0) {
		return None;
	}
	let glyph_linear = glyph.linear_transform();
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
	let bake = linear.max_scale();
	if !(bake.is_finite() && bake > 1e-6) {
		return None;
	}
	let render_size = glyph.font_size * bake;
	let residual = linear.then_apply(Affine::scale(1.0 / bake, 1.0 / bake));
	let [origin_x, origin_y] = matrix.apply([glyph.x, glyph.y]);
	if !(origin_x.is_finite() && origin_y.is_finite()) {
		return None;
	}
	// zeno: out.x = x·xx + y·yx + x0, out.y = x·xy + y·yy + y0. Both spaces are +Y down here.
	let transform = Transform::new(residual.a, residual.b, residual.c, residual.d, origin_x, origin_y);
	let commands = glyph_outline(glyph, render_size)?;

	// Layer px → render (outline) px for widths: the residual transform scales stroke widths too
	// (`Stroke::scale`), so divide out the glyph's own scale and multiply in the bake.
	let glyph_scale = glyph_linear.determinant().abs().sqrt().max(1e-6);
	let to_render = bake / glyph_scale;
	let faux_bold = glyph.faux_bold.max(0.0);

	let render = |style: Style<'_>| -> GlyphMask {
		let (data, placement) = Mask::new(&commands).style(style).transform(Some(transform)).render();
		GlyphMask {
			width: placement.width,
			height: placement.height,
			left: placement.left,
			top: placement.top,
			data,
		}
	};

	let mask = match style {
		MaskStyle::Fill => {
			let fill = render(Style::Fill(Fill::NonZero));
			if faux_bold > 0.0 {
				let mut stroke = Stroke::new(2.0 * faux_bold * to_render);
				stroke.join(Join::Round);
				fill.union_max(&render(Style::Stroke(stroke)))
			} else {
				fill
			}
		}
		MaskStyle::Stroke {
			width,
			join,
			miter_limit,
		} => {
			let width = width.max(0.0) + 2.0 * faux_bold;
			if !(width.is_finite() && width > 0.0) {
				return None;
			}
			let mut stroke = Stroke::new(width * to_render);
			stroke.join(zeno_join(join)).miter_limit(miter_limit.max(1.0));
			render(Style::Stroke(stroke))
		}
	};
	(!mask.is_empty()).then_some(mask)
}

fn zeno_join(join: StrokeJoin) -> Join {
	match join {
		StrokeJoin::Round => Join::Round,
		StrokeJoin::Miter => Join::Miter,
		StrokeJoin::Bevel => Join::Bevel,
	}
}

/// Emits every coverage mask of `layout` in paint order (bottom first), with its straight
/// (non-premultiplied) RGBA color.
///
/// Strokes come from `evaluated.appearance.strokes` (enabled only; earlier entries on top,
/// `Outside` strokes are rendered at twice the width so the fill hides the inner half; `offset`
/// moves the stroke in layer px). Fill colors are `CharacterStyle::fill_color` or the fill style;
/// gradients are sampled once per glyph (at the glyph center, along the gradient direction
/// across the layout bounds) until per-pixel gradients land with the appearance compositor.
///
/// With [`TextLayout::clip_rect`] set, coverage of pixels whose center lies outside the clip
/// rect (layer px, mapped through `matrix`) is dropped.
pub fn for_each_text_mask(
	layout: &TextLayout,
	evaluated: &EvaluatedText,
	matrix: &Affine,
	mut sink: impl FnMut(&GlyphMask, [f32; 4]),
) {
	let clip = match layout.clip_rect {
		None => None,
		Some(rect) => match matrix.inverse() {
			Some(inverse) => Some((rect, inverse)),
			// Singular transform: the clip box has no area on the canvas.
			None => return,
		},
	};
	let mut sink = |mask: &GlyphMask, color: [f32; 4]| match &clip {
		None => sink(mask, color),
		Some((rect, inverse)) => match clip_mask(mask, rect, inverse) {
			Some(std::borrow::Cow::Borrowed(mask)) => sink(mask, color),
			Some(std::borrow::Cow::Owned(mask)) => sink(&mask, color),
			None => {}
		},
	};
	let appearance = &evaluated.appearance;
	let draw_strokes = |sink: &mut dyn FnMut(&GlyphMask, [f32; 4])| {
		for stroke in appearance.strokes.iter().rev().filter(|stroke| stroke.enabled) {
			let width = match stroke.position {
				StrokePosition::Outside => stroke.width * 2.0,
				StrokePosition::Center => stroke.width,
			};
			if !width.is_finite() || width <= 0.0 || stroke.color[3] <= 0.0 {
				continue;
			}
			let shifted = matrix.then_apply(Affine::translate(stroke.offset[0], stroke.offset[1]));
			let style = MaskStyle::Stroke {
				width,
				join: stroke.join,
				miter_limit: stroke.miter_limit,
			};
			for glyph in &layout.glyphs {
				if let Some(mask) = rasterize_glyph_mask(glyph, &shifted, style) {
					sink(&mask, stroke.color);
				}
			}
		}
	};
	let draw_fill = |sink: &mut dyn FnMut(&GlyphMask, [f32; 4])| {
		for glyph in &layout.glyphs {
			let color = glyph
				.fill_color
				.unwrap_or_else(|| sample_fill(&appearance.fill, glyph, &layout.layout_bounds));
			if color[3] <= 0.0 {
				continue;
			}
			if let Some(mask) = rasterize_glyph_mask(glyph, matrix, MaskStyle::Fill) {
				sink(&mask, color);
			}
		}
	};
	match appearance.paint_order {
		PaintOrder::FillOverStroke => {
			draw_strokes(&mut sink);
			draw_fill(&mut sink);
		}
		PaintOrder::StrokeOverFill => {
			draw_fill(&mut sink);
			draw_strokes(&mut sink);
		}
	}
}

/// `mask` limited to canvas pixels whose center maps (through `inverse`, canvas → layer px)
/// inside `clip`. Borrowed when the mask lies entirely inside, `None` when nothing is left.
fn clip_mask<'a>(mask: &'a GlyphMask, clip: &Rect, inverse: &Affine) -> Option<std::borrow::Cow<'a, GlyphMask>> {
	if mask.is_empty() {
		return None;
	}
	let bounds = mask.bounds();
	let corners = [
		[bounds.min_x, bounds.min_y],
		[bounds.max_x, bounds.min_y],
		[bounds.max_x, bounds.max_y],
		[bounds.min_x, bounds.max_y],
	];
	// The clip rect is convex and the mapping affine: four corners inside means all inside.
	if corners.iter().all(|corner| clip.contains(inverse.apply(*corner))) {
		return Some(std::borrow::Cow::Borrowed(mask));
	}
	let mut clipped = mask.clone();
	let mut any = false;
	for row in 0..mask.height as usize {
		for column in 0..mask.width as usize {
			let value = &mut clipped.data[row * mask.width as usize + column];
			if *value == 0 {
				continue;
			}
			let center = [
				(mask.left + column as i32) as f32 + 0.5,
				(mask.top + row as i32) as f32 + 0.5,
			];
			if clip.contains(inverse.apply(center)) {
				any = true;
			} else {
				*value = 0;
			}
		}
	}
	any.then_some(std::borrow::Cow::Owned(clipped))
}

/// Fill color of one glyph (per-glyph gradient sample).
fn sample_fill(fill: &FillStyle, glyph: &LaidOutGlyph, bounds: &Rect) -> [f32; 4] {
	if let FillStyle::Solid(color) = fill {
		// Solid fills never need the glyph's ink bounds (an outline read).
		return *color;
	}
	let center = crate::layout::glyph_ink_bounds(glyph).map_or([glyph.x, glyph.y], |rect| rect.center());
	let t = match fill {
		FillStyle::Solid(color) => return *color,
		FillStyle::LinearGradient { angle_deg, .. } => {
			let (sin, cos) = angle_deg.to_radians().sin_cos();
			let [cx, cy] = bounds.center();
			let half_extent = (bounds.width() * cos.abs() + bounds.height() * sin.abs()) * 0.5;
			if half_extent <= f32::EPSILON {
				0.5
			} else {
				((center[0] - cx) * cos + (center[1] - cy) * sin) / (2.0 * half_extent) + 0.5
			}
		}
		FillStyle::RadialGradient {
			center: relative,
			radius,
			..
		} => {
			let origin = [
				bounds.min_x + relative[0] * bounds.width(),
				bounds.min_y + relative[1] * bounds.height(),
			];
			let radius = radius * bounds.width().max(bounds.height());
			if radius <= f32::EPSILON {
				1.0
			} else {
				(center[0] - origin[0]).hypot(center[1] - origin[1]) / radius
			}
		}
	};
	fill.sample(t.clamp(0.0, 1.0))
}

/// Renders `layout` into a new premultiplied RGBA8 buffer of `width × height` (source-over).
pub fn rasterize_text_to_rgba(
	layout: &TextLayout,
	evaluated: &EvaluatedText,
	matrix: &Affine,
	width: u32,
	height: u32,
) -> Vec<u8> {
	let mut pixels = vec![0_u8; width as usize * height as usize * 4];
	for_each_text_mask(layout, evaluated, matrix, |mask, color| {
		composite_mask(&mut pixels, width, height, mask, color);
	});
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
struct CommandPen {
	commands: Vec<Command>,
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
	use crate::font_catalog::FontCatalog;
	use crate::layout::layout_text;
	use crate::model::appearance::TextStroke;
	use crate::model::document::TextDocument;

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
	fn clip_rect_limits_coverage_to_the_area_box() {
		use crate::model::paragraph::{BoxMode, OverflowMode};
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::new("WWW");
		document.default_style.font_size = 96.0;
		let lay = |overflow: OverflowMode| {
			let mut document = document.clone();
			document.paragraph.box_mode = BoxMode::Area {
				width: 100.0,
				height: 40.0,
				overflow,
			};
			let evaluated = document.evaluate(0.0);
			let layout = layout_text(&evaluated, &catalog);
			let matrix = Affine::translate(200.0, 200.0);
			let mut masks = Vec::new();
			for_each_text_mask(&layout, &evaluated, &matrix, |mask, _| masks.push(mask.clone()));
			(layout, masks)
		};
		let (_, visible) = lay(OverflowMode::Visible);
		let (clipped_layout, clipped) = lay(OverflowMode::Clip);
		let clip = clipped_layout.clip_rect.expect("clip rect");
		let total = |masks: &[GlyphMask]| masks.iter().map(GlyphMask::total_coverage).sum::<u64>();
		assert!(total(&clipped) > 0 && total(&clipped) < total(&visible));
		for mask in &clipped {
			for row in 0..mask.height as i32 {
				for column in 0..mask.width as i32 {
					let (x, y) = (mask.left + column, mask.top + row);
					if mask.coverage_at(x, y) > 0 {
						let layer = [x as f32 + 0.5 - 200.0, y as f32 + 0.5 - 200.0];
						assert!(clip.contains(layer), "{layer:?} outside {clip:?}");
					}
				}
			}
		}
	}

	#[test]
	fn vertical_text_with_tate_chu_yoko_renders() {
		use crate::layout::GlyphOrientation;
		use crate::model::paragraph::WritingMode;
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
