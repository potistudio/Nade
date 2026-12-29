//! Fill, strokes and background box of a text layer.

use serde::{Deserialize, Serialize};

/// Opaque white, the default text fill.
pub const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
/// Opaque black, the default stroke color.
pub const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// One color of a gradient. `offset` is `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GradientStop {
	pub offset: f32,
	pub color: [f32; 4],
}

impl GradientStop {
	pub const fn new(offset: f32, color: [f32; 4]) -> Self {
		Self { offset, color }
	}
}

/// Bounds a gradient is stretched across.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum GradientScope {
	/// The whole text block.
	#[default]
	Block,
	/// Each line separately.
	PerLine,
	/// Each glyph separately.
	PerGlyph,
}

/// How glyph interiors are painted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FillStyle {
	Solid([f32; 4]),
	/// `angle_deg` 0 runs left → right, 90 top → bottom.
	LinearGradient {
		angle_deg: f32,
		stops: Vec<GradientStop>,
		scope: GradientScope,
	},
	/// `center` and `radius` are relative to the scope bounds (0..1, radius relative to the larger side).
	RadialGradient {
		center: [f32; 2],
		radius: f32,
		stops: Vec<GradientStop>,
		scope: GradientScope,
	},
}

impl Default for FillStyle {
	fn default() -> Self {
		Self::Solid(WHITE)
	}
}

impl FillStyle {
	/// The solid color, if this is a solid fill.
	pub fn solid_color(&self) -> Option<[f32; 4]> {
		match self {
			Self::Solid(color) => Some(*color),
			_ => None,
		}
	}

	/// Sample the fill at `t` (`0..=1`) along the gradient. Solid fills ignore `t`.
	pub fn sample(&self, t: f32) -> [f32; 4] {
		match self {
			Self::Solid(color) => *color,
			Self::LinearGradient { stops, .. } | Self::RadialGradient { stops, .. } => sample_stops(stops, t),
		}
	}
}

/// Interpolated color of sorted-or-not `stops` at `t`.
pub fn sample_stops(stops: &[GradientStop], t: f32) -> [f32; 4] {
	let mut sorted: Vec<GradientStop> = stops.to_vec();
	sorted.sort_by(|a, b| a.offset.total_cmp(&b.offset));
	let (Some(first), Some(last)) = (sorted.first(), sorted.last()) else {
		return WHITE;
	};
	if t <= first.offset {
		return first.color;
	}
	if t >= last.offset {
		return last.color;
	}
	let next = sorted.partition_point(|stop| stop.offset <= t);
	let left = sorted[next - 1];
	let right = sorted[next];
	let span = right.offset - left.offset;
	let amount = if span <= f32::EPSILON {
		1.0
	} else {
		(t - left.offset) / span
	};
	std::array::from_fn(|channel| left.color[channel] + (right.color[channel] - left.color[channel]) * amount)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StrokeJoin {
	#[default]
	Round,
	Miter,
	Bevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StrokePosition {
	/// The full width lies outside the glyph outline.
	#[default]
	Outside,
	/// Half inside, half outside.
	Center,
}

/// Whether the fill or the strokes are on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PaintOrder {
	#[default]
	FillOverStroke,
	StrokeOverFill,
}

/// One outline stroke. Multiple strokes stack: earlier entries are drawn on top.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextStroke {
	/// Stable id used by animation tracks (`TextAnimation::stroke_widths`).
	pub id: u32,
	pub enabled: bool,
	pub color: [f32; 4],
	/// Px.
	pub width: f32,
	pub position: StrokePosition,
	pub join: StrokeJoin,
	pub miter_limit: f32,
	/// Px offset of this stroke (drop-stroke effects).
	///
	/// With [`StrokePosition::Outside`], a non-zero offset turns the stroke into a solid
	/// silhouette (hard shadow): the glyph fill united with the stroke, moved by the offset and
	/// hidden behind the un-moved glyphs. A zero offset keeps it a plain outline around them.
	/// A [`StrokePosition::Center`] stroke just moves.
	pub offset: [f32; 2],
}

impl Default for TextStroke {
	fn default() -> Self {
		Self {
			id: 0,
			enabled: true,
			color: BLACK,
			width: 4.0,
			position: StrokePosition::Outside,
			join: StrokeJoin::Round,
			miter_limit: 4.0,
			offset: [0.0, 0.0],
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BackgroundScope {
	/// One box around the whole text block.
	#[default]
	Block,
	/// One box per line.
	PerLine,
}

/// Box drawn behind the text (subtitle plates, lower thirds).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextBackground {
	pub enabled: bool,
	pub scope: BackgroundScope,
	pub color: [f32; 4],
	/// Px: top, right, bottom, left.
	pub padding: [f32; 4],
	pub corner_radius: f32,
	pub border_width: f32,
	pub border_color: [f32; 4],
}

impl Default for TextBackground {
	fn default() -> Self {
		Self {
			enabled: false,
			scope: BackgroundScope::Block,
			color: [0.0, 0.0, 0.0, 0.6],
			padding: [8.0, 16.0, 8.0, 16.0],
			corner_radius: 0.0,
			border_width: 0.0,
			border_color: WHITE,
		}
	}
}

/// How glyphs with colors of their own (color fonts, emoji) use the fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColorGlyphPaint {
	/// The font's colors; only the opacity of the fill applies.
	#[default]
	Font,
	/// The font's colors multiplied by the fill.
	Multiply,
	/// The fill alone, like any other glyph.
	Fill,
}

/// Replacement of one `CPAL` palette entry.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PaletteOverride {
	pub entry: u16,
	pub color: [f32; 4],
}

/// How color glyphs are drawn.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorGlyphStyle {
	pub paint: ColorGlyphPaint,
	/// `CPAL` palette index. A fraction blends the two palettes around it, so the palette can be
	/// animated smoothly.
	pub palette: f32,
	/// Colors replacing palette entries, whatever the palette. At most one per entry.
	pub overrides: Vec<PaletteOverride>,
}

impl ColorGlyphStyle {
	fn is_default(&self) -> bool {
		self == &Self::default()
	}

	pub fn override_of(&self, entry: u16) -> Option<[f32; 4]> {
		self.overrides
			.iter()
			.find(|over| over.entry == entry)
			.map(|over| over.color)
	}

	pub fn override_mut(&mut self, entry: u16) -> Option<&mut [f32; 4]> {
		self.overrides
			.iter_mut()
			.find(|over| over.entry == entry)
			.map(|over| &mut over.color)
	}

	/// Overrides `entry` with `color`, keeping the list sorted by entry.
	pub fn set_override(&mut self, entry: u16, color: [f32; 4]) {
		if let Some(current) = self.override_mut(entry) {
			*current = color;
			return;
		}
		self.overrides.push(PaletteOverride { entry, color });
		self.overrides.sort_by_key(|over| over.entry);
	}
}

/// Everything about how glyphs are painted (not positioned).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TextAppearance {
	pub fill: FillStyle,
	#[serde(skip_serializing_if = "ColorGlyphStyle::is_default")]
	pub color_glyphs: ColorGlyphStyle,
	pub strokes: Vec<TextStroke>,
	pub paint_order: PaintOrder,
	pub background: TextBackground,
}

impl TextAppearance {
	pub fn stroke(&self, id: u32) -> Option<&TextStroke> {
		self.strokes.iter().find(|stroke| stroke.id == id)
	}

	pub fn stroke_mut(&mut self, id: u32) -> Option<&mut TextStroke> {
		self.strokes.iter_mut().find(|stroke| stroke.id == id)
	}

	/// Appends a stroke with a fresh id and returns that id.
	pub fn add_stroke(&mut self, mut stroke: TextStroke) -> u32 {
		let id = super::next_free_id(self.strokes.iter().map(|stroke| stroke.id));
		stroke.id = id;
		self.strokes.push(stroke);
		id
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn gradient_samples_between_stops() {
		let fill = FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: vec![GradientStop::new(1.0, WHITE), GradientStop::new(0.0, BLACK)],
			scope: GradientScope::Block,
		};
		let middle = fill.sample(0.5);
		assert!((middle[0] - 0.5).abs() < 1e-5);
		assert_eq!(fill.sample(-1.0), BLACK);
		assert_eq!(fill.sample(2.0), WHITE);
		assert_eq!(fill.solid_color(), None);
		assert_eq!(FillStyle::default().solid_color(), Some(WHITE));
	}

	#[test]
	fn strokes_get_unique_ids() {
		let mut appearance = TextAppearance::default();
		let first = appearance.add_stroke(TextStroke::default());
		let second = appearance.add_stroke(TextStroke::default());
		assert_ne!(first, second);
		appearance.stroke_mut(second).unwrap().width = 9.0;
		assert_eq!(appearance.stroke(second).unwrap().width, 9.0);
	}

	#[test]
	fn stroke_ids_do_not_overflow() {
		let mut appearance = TextAppearance::default();
		appearance.strokes.clear();
		appearance.strokes.push(TextStroke {
			id: u32::MAX,
			..TextStroke::default()
		});
		appearance.strokes.push(TextStroke {
			id: 0,
			..TextStroke::default()
		});
		assert_eq!(appearance.add_stroke(TextStroke::default()), 1);
	}
}
