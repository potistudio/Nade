//! `COLR` v0 / v1 glyphs: runs the paint graph `skrifa` walks on a small float canvas.

use nade_core::Affine;
use nade_typography::shaper::skrifa_location;
use nade_typography::{FontBytes, FontVariationAxisValue, LaidOutGlyph, Rect};
use skrifa::color::{Brush, ColorPainter, ColorStop, CompositeMode, Extend, Transform};
use skrifa::instance::{Location, LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlineGlyphCollection};
use skrifa::raw::TableProvider;
use skrifa::raw::types::BoundingBox;
use skrifa::{FontRef, GlyphId, MetadataProvider};
use zeno::{Command, Mask, Point};

use super::blend::composite;
use super::{map_rect, to_bytes};
use crate::rasterizer::{CommandPen, command_points, intersect, pixel_rect};

/// Memory the layers and clips of one glyph may take at once. Real glyphs nest a few layers, 4K
/// ones included; only a broken or hostile paint graph asks for more.
const MAX_CANVAS_BYTES: usize = 1 << 30;

/// A `COLR` glyph of a face at one variable font location.
#[derive(Debug)]
pub(crate) struct ColrSource {
	bytes: FontBytes,
	face_index: u32,
	glyph: GlyphId,
	variations: Vec<FontVariationAxisValue>,
	upem: f32,
	/// Em units, +Y down.
	bounds: Rect,
	entries: Vec<u16>,
}

impl ColrSource {
	pub fn load(glyph: &LaidOutGlyph, font: &FontRef<'_>) -> Option<Self> {
		let id = GlyphId::new(glyph.glyph_id);
		let upem = f32::from(font.head().ok()?.units_per_em().max(1));
		let location = skrifa_location(font, &glyph.variations);
		let mut survey = Survey {
			outlines: Outlines::new(font, &location),
			transforms: vec![from_font_units(upem)],
			clips: Vec::new(),
			bounds: None,
			entries: Vec::new(),
		};
		font.color_glyphs().get(id)?.paint(&location, &mut survey).ok()?;
		let bounds = survey.bounds.filter(|bounds| !bounds.is_empty())?;
		survey.entries.sort_unstable();
		survey.entries.dedup();
		Some(Self {
			bytes: glyph.font_bytes.clone(),
			face_index: glyph.face_index,
			glyph: id,
			variations: glyph.variations.clone(),
			upem,
			bounds,
			entries: survey.entries,
		})
	}

	pub fn bounds(&self) -> Rect {
		self.bounds
	}

	pub fn entries(&self) -> &[u16] {
		&self.entries
	}

	/// Draws the pixels `region` through `matrix` (em → px).
	pub fn draw(&self, colors: &[(u16, [f32; 4])], matrix: &Affine, region: [i32; 4]) -> Option<Vec<[u8; 4]>> {
		let font = FontRef::from_index(&self.bytes, self.face_index).ok()?;
		let location = skrifa_location(&font, &self.variations);
		let mut canvas = Canvas {
			outlines: Outlines::new(&font, &location),
			colors,
			transforms: vec![matrix.then_apply(from_font_units(self.upem))],
			clips: vec![Clip {
				rect: region,
				coverage: None,
			}],
			layers: vec![Layer::new(region, 0)],
			scratch: zeno::Scratch::new(),
			is_too_big: false,
		};
		font.color_glyphs()
			.get(self.glyph)?
			.paint(&location, &mut canvas)
			.ok()?;
		if canvas.is_too_big {
			tracing::debug!("Color glyph {} nests too many layers", self.glyph);
			return None;
		}
		let layer = canvas.layers.into_iter().next()?;
		Some(layer.pixels.into_iter().map(to_bytes).collect())
	}
}

/// Font units (+Y up) → em units (+Y down).
fn from_font_units(upem: f32) -> Affine {
	Affine::scale(1.0 / upem, -1.0 / upem)
}

fn affine(transform: Transform) -> Affine {
	Affine {
		a: transform.xx,
		b: transform.yx,
		c: transform.xy,
		d: transform.yy,
		tx: transform.dx,
		ty: transform.dy,
	}
}

/// Glyph outlines in font units, as `zeno` paths.
struct Outlines<'a> {
	glyphs: OutlineGlyphCollection<'a>,
	location: LocationRef<'a>,
}

impl<'a> Outlines<'a> {
	fn new(font: &FontRef<'a>, location: &'a Location) -> Self {
		Self {
			glyphs: font.outline_glyphs(),
			location: location.into(),
		}
	}

	/// Outline of `glyph` mapped through `matrix` (from font units). Empty without one.
	fn commands(&self, glyph: GlyphId, matrix: &Affine) -> Vec<Command> {
		let mut pen = CommandPen::default();
		if let Some(outline) = self.glyphs.get(glyph) {
			let settings = DrawSettings::unhinted(Size::unscaled(), self.location);
			if outline.draw(settings, &mut pen).is_err() {
				return Vec::new();
			}
		}
		// The pen flips Y; font units are +Y up here.
		pen.mapped(&matrix.then_apply(Affine::scale(1.0, -1.0)))
	}
}

fn control_box(commands: &[Command]) -> Option<Rect> {
	Rect::from_points(commands.iter().flat_map(command_points)).filter(|rect| {
		[rect.min_x, rect.min_y, rect.max_x, rect.max_y]
			.iter()
			.all(|value| value.is_finite())
	})
}

fn box_rect(clip: &BoundingBox<f32>) -> Rect {
	Rect::new(clip.x_min, clip.y_min, clip.x_max, clip.y_max)
}

// ---------------------------------------------------------------------------
// Survey: bounds and palette entries
// ---------------------------------------------------------------------------

/// Collects where a glyph paints and with which palette entries, without drawing.
struct Survey<'a> {
	outlines: Outlines<'a>,
	transforms: Vec<Affine>,
	/// Box of everything still visible, `None` once nothing is.
	clips: Vec<Option<Rect>>,
	bounds: Option<Rect>,
	entries: Vec<u16>,
}

impl Survey<'_> {
	fn transform(&self) -> Affine {
		self.transforms.last().copied().unwrap_or_default()
	}

	fn clip(&mut self, rect: Option<Rect>) {
		let clip = match self.clips.last() {
			None => rect,
			Some(parent) => parent.zip(rect).and_then(|(a, b)| {
				let rect = Rect::new(
					a.min_x.max(b.min_x),
					a.min_y.max(b.min_y),
					a.max_x.min(b.max_x),
					a.max_y.min(b.max_y),
				);
				(rect.min_x < rect.max_x && rect.min_y < rect.max_y).then_some(rect)
			}),
		};
		self.clips.push(clip);
	}
}

impl ColorPainter for Survey<'_> {
	fn push_transform(&mut self, transform: Transform) {
		self.transforms.push(self.transform().then_apply(affine(transform)));
	}

	fn pop_transform(&mut self) {
		self.transforms.pop();
	}

	fn push_clip_glyph(&mut self, glyph: GlyphId) {
		let commands = self.outlines.commands(glyph, &self.transform());
		self.clip(control_box(&commands));
	}

	fn push_clip_box(&mut self, clip: BoundingBox<f32>) {
		let rect = map_rect(&box_rect(&clip), &self.transform());
		self.clip(rect);
	}

	fn pop_clip(&mut self) {
		self.clips.pop();
	}

	fn fill(&mut self, brush: Brush<'_>) {
		match brush {
			Brush::Solid { palette_index, .. } => self.entries.push(palette_index),
			Brush::LinearGradient { color_stops, .. }
			| Brush::RadialGradient { color_stops, .. }
			| Brush::SweepGradient { color_stops, .. } => {
				self.entries.extend(color_stops.iter().map(|stop| stop.palette_index));
			}
		}
		// A fill without any clip would be endless; the format requires one.
		if let Some(Some(clip)) = self.clips.last() {
			self.bounds = Some(self.bounds.map_or(*clip, |bounds| bounds.union(clip)));
		}
	}

	fn push_layer(&mut self, _: CompositeMode) {}
}

// ---------------------------------------------------------------------------
// Canvas
// ---------------------------------------------------------------------------

struct Clip {
	/// Pixels the clip lets through at all.
	rect: [i32; 4],
	/// Coverage over `rect`, row major. `None`: all of it.
	coverage: Option<Vec<f32>>,
}

/// Premultiplied sRGB pixels over `rect`.
struct Layer {
	rect: [i32; 4],
	/// Index of the clip the finished layer is merged through. Its own content is only clipped
	/// by what is pushed after it, so no edge is anti-aliased twice.
	clip: usize,
	pixels: Vec<[f32; 4]>,
}

impl Layer {
	fn new(rect: [i32; 4], clip: usize) -> Self {
		Self {
			rect,
			clip,
			pixels: vec![[0.0; 4]; width(rect) * (rect[3] - rect[1]) as usize],
		}
	}
}

fn width(rect: [i32; 4]) -> usize {
	(rect[2] - rect[0]) as usize
}

/// Index of pixel `(x, y)` in a row major buffer over `rect`.
fn index(rect: [i32; 4], x: i32, y: i32) -> usize {
	(y - rect[1]) as usize * width(rect) + (x - rect[0]) as usize
}

struct Canvas<'a> {
	outlines: Outlines<'a>,
	colors: &'a [(u16, [f32; 4])],
	/// Font units → px.
	transforms: Vec<Affine>,
	/// Never empty; an empty rect clips everything.
	clips: Vec<Clip>,
	/// Never empty.
	layers: Vec<Layer>,
	scratch: zeno::Scratch,
	/// [`MAX_CANVAS_BYTES`] was not enough; nothing more is drawn.
	is_too_big: bool,
}

impl Canvas<'_> {
	fn transform(&self) -> Affine {
		self.transforms.last().copied().unwrap_or_default()
	}

	fn color(&self, entry: u16, alpha: f32) -> [f32; 4] {
		let color = self
			.colors
			.binary_search_by_key(&entry, |(entry, _)| *entry)
			.map_or([0.0; 4], |found| self.colors[found].1);
		let alpha = (color[3] * alpha).clamp(0.0, 1.0);
		[color[0] * alpha, color[1] * alpha, color[2] * alpha, alpha]
	}

	/// `rect` when another `pixel_bytes` per pixel of it fit into [`MAX_CANVAS_BYTES`], else an
	/// empty one.
	fn affordable(&mut self, rect: [i32; 4], pixel_bytes: usize) -> [i32; 4] {
		let area = |rect: [i32; 4]| width(rect) * (rect[3] - rect[1]) as usize;
		let layers: usize = self.layers.iter().map(|layer| size_of_val(&*layer.pixels)).sum();
		let clips: usize = self
			.clips
			.iter()
			.filter_map(|clip| clip.coverage.as_deref())
			.map(size_of_val)
			.sum();
		self.is_too_big |= layers + clips + area(rect) * pixel_bytes > MAX_CANVAS_BYTES;
		if self.is_too_big {
			[rect[0], rect[1], rect[0], rect[1]]
		} else {
			rect
		}
	}

	/// Narrows the clip to `path` (px).
	fn clip(&mut self, path: &[Command]) {
		let parent = &self.clips[self.clips.len() - 1];
		let Some(rect) = control_box(path).and_then(|bounds| intersect(pixel_rect(&bounds.expand(1.0)), parent.rect))
		else {
			let [x, y, ..] = parent.rect;
			self.clips.push(Clip {
				rect: [x, y, x, y],
				coverage: None,
			});
			return;
		};
		let rect = self.affordable(rect, size_of::<f32>());
		if rect[0] == rect[2] {
			self.clips.push(Clip { rect, coverage: None });
			return;
		}
		let parent = &self.clips[self.clips.len() - 1];
		let mut mask = vec![0_u8; width(rect) * (rect[3] - rect[1]) as usize];
		Mask::with_scratch(path, &mut self.scratch)
			.transform(Some(zeno::Transform::translation(-rect[0] as f32, -rect[1] as f32)))
			.size(width(rect) as u32, (rect[3] - rect[1]) as u32)
			.render_into(&mut mask, None);
		let mut coverage: Vec<f32> = mask.into_iter().map(|value| f32::from(value) / 255.0).collect();
		if let Some(outer) = &parent.coverage {
			for y in rect[1]..rect[3] {
				let from = index(parent.rect, rect[0], y);
				let to = index(rect, rect[0], y);
				let row = &mut coverage[to..to + width(rect)];
				for (value, outer) in row.iter_mut().zip(&outer[from..]) {
					*value *= outer;
				}
			}
		}
		self.clips.push(Clip {
			rect,
			coverage: Some(coverage),
		});
	}

	/// Paints `shade(point in brush space)` (premultiplied) through the clip.
	fn paint(&mut self, shade: impl Fn([f32; 2]) -> Option<[f32; 4]>) {
		let Some(to_brush) = self.transform().inverse() else {
			return;
		};
		let clip = &self.clips[self.clips.len() - 1];
		let last = self.layers.len() - 1;
		let layer = &mut self.layers[last];
		let Some(rect) = intersect(clip.rect, layer.rect) else {
			return;
		};
		for y in rect[1]..rect[3] {
			for x in rect[0]..rect[2] {
				let coverage = clip.coverage.as_ref().map_or(1.0, |mask| mask[index(clip.rect, x, y)]);
				if coverage <= 0.0 {
					continue;
				}
				let Some(color) = shade(to_brush.apply([x as f32 + 0.5, y as f32 + 0.5])) else {
					continue;
				};
				let pixel = &mut layer.pixels[index(layer.rect, x, y)];
				let keep = 1.0 - color[3] * coverage;
				for channel in 0..4 {
					pixel[channel] = color[channel] * coverage + pixel[channel] * keep;
				}
			}
		}
	}

	/// The color line of a gradient, or its only color.
	fn color_line(&self, stops: &[ColorStop], extend: Extend) -> ColorLine {
		ColorLine {
			stops: stops
				.iter()
				.map(|stop| (stop.offset, self.color(stop.palette_index, stop.alpha)))
				.collect(),
			extend,
		}
	}
}

impl ColorPainter for Canvas<'_> {
	fn push_transform(&mut self, transform: Transform) {
		self.transforms.push(self.transform().then_apply(affine(transform)));
	}

	fn pop_transform(&mut self) {
		self.transforms.pop();
	}

	fn push_clip_glyph(&mut self, glyph: GlyphId) {
		let path = self.outlines.commands(glyph, &self.transform());
		self.clip(&path);
	}

	fn push_clip_box(&mut self, clip: BoundingBox<f32>) {
		let transform = self.transform();
		let rect = box_rect(&clip);
		let corner = |x: f32, y: f32| {
			let [x, y] = transform.apply([x, y]);
			Point::new(x, y)
		};
		self.clip(&[
			Command::MoveTo(corner(rect.min_x, rect.min_y)),
			Command::LineTo(corner(rect.max_x, rect.min_y)),
			Command::LineTo(corner(rect.max_x, rect.max_y)),
			Command::LineTo(corner(rect.min_x, rect.max_y)),
			Command::Close,
		]);
	}

	fn pop_clip(&mut self) {
		if self.clips.len() > 1 {
			self.clips.pop();
		}
	}

	fn fill(&mut self, brush: Brush<'_>) {
		match brush {
			Brush::Solid { palette_index, alpha } => {
				let color = self.color(palette_index, alpha);
				self.paint(|_| Some(color));
			}
			Brush::LinearGradient {
				p0,
				p1,
				color_stops,
				extend,
			} => {
				let line = self.color_line(color_stops, extend);
				let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
				let length = dx * dx + dy * dy;
				if length <= 0.0 {
					// All stops at one offset: nothing tells the two sides apart any more.
					if let Some((_, color)) = line.stops.last().copied() {
						self.paint(|_| Some(color));
					}
					return;
				}
				self.paint(|[x, y]| {
					let t = ((x - p0.x) * dx + (y - p0.y) * dy) / length;
					line.at(t)
				});
			}
			Brush::RadialGradient {
				c0,
				r0,
				c1,
				r1,
				color_stops,
				extend,
			} => {
				let line = self.color_line(color_stops, extend);
				let circles = Circles {
					center: [c0.x, c0.y],
					radius: r0,
					shift: [c1.x - c0.x, c1.y - c0.y],
					growth: r1 - r0,
				};
				if circles.shift == [0.0, 0.0] && circles.growth == 0.0 {
					// All stops at one offset: the first color inside that circle, the last outside.
					let (Some(first), Some(last)) = (line.stops.first().copied(), line.stops.last().copied()) else {
						return;
					};
					self.paint(|[x, y]| {
						let is_inside = (x - c0.x).hypot(y - c0.y) < r0;
						Some(if is_inside { first.1 } else { last.1 })
					});
					return;
				}
				self.paint(|point| line.at(circles.t(point)?));
			}
			Brush::SweepGradient {
				c0,
				start_angle,
				end_angle,
				color_stops,
				extend,
			} => {
				let line = self.color_line(color_stops, extend);
				let sector = end_angle - start_angle;
				self.paint(|[x, y]| {
					// `skrifa` measures clockwise; font units are +Y up.
					let angle = (-(y - c0.y)).atan2(x - c0.x).to_degrees().rem_euclid(360.0);
					// A closed sector pads with its first color before it and its last one after.
					let t = if sector.abs() <= f32::EPSILON {
						if angle < start_angle { 0.0 } else { 1.0 }
					} else {
						(angle - start_angle) / sector
					};
					line.at(t)
				});
			}
		}
	}

	fn push_layer(&mut self, _: CompositeMode) {
		let clip = self.clips.len() - 1;
		let rect = self.affordable(self.clips[clip].rect, size_of::<[f32; 4]>());
		self.layers.push(Layer::new(rect, clip));
		self.clips.push(Clip { rect, coverage: None });
	}

	fn pop_layer_with_mode(&mut self, mode: CompositeMode) {
		if self.layers.len() < 2 {
			return;
		}
		let Some(source) = self.layers.pop() else {
			return;
		};
		self.clips.truncate(source.clip + 1);
		let clip = &self.clips[source.clip];
		let last = self.layers.len() - 1;
		let backdrop = &mut self.layers[last];
		let Some(rect) = intersect(source.rect, backdrop.rect) else {
			return;
		};
		for y in rect[1]..rect[3] {
			for x in rect[0]..rect[2] {
				let pixel = &mut backdrop.pixels[index(backdrop.rect, x, y)];
				let coverage = clip.coverage.as_ref().map_or(1.0, |mask| mask[index(clip.rect, x, y)]);
				if coverage <= 0.0 {
					continue;
				}
				let mixed = composite(mode, source.pixels[index(source.rect, x, y)], *pixel);
				for (value, mixed) in pixel.iter_mut().zip(mixed) {
					*value += (mixed - *value) * coverage;
				}
			}
		}
	}
}

/// Color stops (premultiplied, sorted by offset) and what lies beyond them.
struct ColorLine {
	stops: Vec<(f32, [f32; 4])>,
	extend: Extend,
}

impl ColorLine {
	fn at(&self, t: f32) -> Option<[f32; 4]> {
		let (first, last) = (self.stops.first()?, self.stops.last()?);
		if self.stops.len() == 1 {
			return Some(first.1);
		}
		if !t.is_finite() {
			return None;
		}
		let t = match self.extend {
			Extend::Repeat => t.rem_euclid(1.0),
			Extend::Reflect => {
				let t = t.rem_euclid(2.0);
				if t > 1.0 { 2.0 - t } else { t }
			}
			_ => t,
		};
		let next = self.stops.partition_point(|(offset, _)| *offset <= t);
		if next == 0 {
			return Some(first.1);
		}
		let Some((right, to)) = self.stops.get(next) else {
			return Some(last.1);
		};
		let (left, from) = &self.stops[next - 1];
		let amount = (t - left) / (right - left);
		Some(std::array::from_fn(|channel| {
			from[channel] + (to[channel] - from[channel]) * amount
		}))
	}
}

/// The circles of a two-point conical gradient: `center + t · shift`, radius `radius + t · growth`.
struct Circles {
	center: [f32; 2],
	radius: f32,
	shift: [f32; 2],
	growth: f32,
}

impl Circles {
	/// The largest `t` whose circle passes through `point` with a radius of at least zero.
	fn t(&self, point: [f32; 2]) -> Option<f32> {
		let [px, py] = [point[0] - self.center[0], point[1] - self.center[1]];
		let [dx, dy] = self.shift;
		let a = dx * dx + dy * dy - self.growth * self.growth;
		let b = px * dx + py * dy + self.radius * self.growth;
		let c = px * px + py * py - self.radius * self.radius;
		let valid = |t: f32| (t.is_finite() && self.radius + t * self.growth >= 0.0).then_some(t);
		if a.abs() <= 1e-6 * (dx * dx + dy * dy).max(1.0) {
			return valid(c / (2.0 * b));
		}
		let discriminant = b * b - a * c;
		if discriminant < 0.0 {
			return None;
		}
		let root = discriminant.sqrt();
		let (one, two) = ((b + root) / a, (b - root) / a);
		valid(one.max(two)).or_else(|| valid(one.min(two)))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn line(extend: Extend) -> ColorLine {
		ColorLine {
			stops: vec![(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])],
			extend,
		}
	}

	#[test]
	fn color_lines_extend() {
		let red = |extend, t| line(extend).at(t).unwrap()[0];
		assert_eq!((red(Extend::Pad, -1.0), red(Extend::Pad, 3.0)), (0.0, 1.0));
		assert_eq!(red(Extend::Repeat, 1.25), 0.25);
		assert_eq!(red(Extend::Repeat, -0.25), 0.75);
		assert_eq!(red(Extend::Reflect, 1.25), 0.75);
		assert_eq!(red(Extend::Reflect, -0.25), 0.25);
	}

	#[test]
	fn conical_gradients_solve_for_the_outer_circle() {
		let concentric = Circles {
			center: [0.0, 0.0],
			radius: 0.0,
			shift: [0.0, 0.0],
			growth: 10.0,
		};
		assert!((concentric.t([3.0, 4.0]).unwrap() - 0.5).abs() < 1e-6);
		// A cone narrowing to a point covers nothing behind its tip.
		let cone = Circles {
			center: [0.0, 0.0],
			radius: 10.0,
			shift: [40.0, 0.0],
			growth: -10.0,
		};
		assert!(cone.t([39.0, 0.0]).is_some());
		assert_eq!(cone.t([60.0, 0.0]), None);
		// Equal radii: a strip.
		let strip = Circles {
			center: [0.0, 0.0],
			radius: 5.0,
			shift: [10.0, 0.0],
			growth: 0.0,
		};
		assert!((strip.t([10.0, 0.0]).unwrap() - 1.5).abs() < 1e-5);
		assert_eq!(strip.t([0.0, 6.0]), None);
	}
}
