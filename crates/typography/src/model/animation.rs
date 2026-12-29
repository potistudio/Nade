//! Keyframed text properties, source text keys and per-character animators.

use nade_core::AnimationCurve;
use serde::{Deserialize, Serialize};

use super::appearance::{BLACK, FillStyle, TextAppearance, WHITE};
use super::font::FontTag;
use super::paragraph::ParagraphStyle;
use super::rich_text::StyleSpan;
use super::style::CharacterStyle;

/// Two key times closer than this are the same key (matches `nade_core::AnimationCurve`).
pub const KEY_TIME_EPSILON: f32 = 0.0001;

// =============================================================================
// Curve plumbing
// =============================================================================

/// Visits every animation curve of a model value, always in the same order (the order is the
/// curve index used by [`super::document::TextKeyRef::Curve`]).
pub(crate) trait CurveSet {
	fn for_each_curve(&self, visit: &mut dyn FnMut(&AnimationCurve));
	fn for_each_curve_mut(&mut self, visit: &mut dyn FnMut(&mut AnimationCurve));
}

pub(crate) fn shift_curve_times(set: &mut impl CurveSet, delta: f32) {
	set.for_each_curve_mut(&mut |curve| curve.shift_times(delta));
}

pub(crate) fn collect_key_times(set: &impl CurveSet, times: &mut Vec<f32>) {
	set.for_each_curve(&mut |curve| times.extend(curve.keys().iter().map(|key| key.time)));
}

pub(crate) fn easy_ease_curves(set: &mut impl CurveSet, time: f32) -> bool {
	let mut changed = false;
	set.for_each_curve_mut(&mut |curve| {
		if let Some(id) = curve.key_at(time).map(|key| key.id) {
			changed |= curve.easy_ease(id);
		}
	});
	changed
}

/// Time of the closest key of any curve strictly before (`forward == false`) or after `time`.
pub(crate) fn adjacent_curve_key_time(set: &impl CurveSet, time: f32, forward: bool) -> Option<f32> {
	let mut best: Option<f32> = None;
	set.for_each_curve(&mut |curve| {
		let candidate = if forward {
			curve.next_key_time(time)
		} else {
			curve.previous_key_time(time)
		};
		best = closest_time(best, candidate, forward);
	});
	best
}

/// The nearer of two optional adjacent key times (`forward`: the earlier one).
pub(crate) fn closest_time(a: Option<f32>, b: Option<f32>, forward: bool) -> Option<f32> {
	match (a, b) {
		(Some(a), Some(b)) => Some(if forward { a.min(b) } else { a.max(b) }),
		(a, b) => a.or(b),
	}
}

/// Stopwatch toggle on one curve: removes the key at `time`, or keys `value`. Returns `true` when
/// a key was added.
pub(crate) fn toggle_curve_key(curve: &mut AnimationCurve, time: f32, value: f32) -> bool {
	match curve.key_at(time).map(|key| key.id) {
		Some(id) => {
			curve.remove_key(id);
			false
		}
		None => {
			curve.add_key(time, value);
			true
		}
	}
}

/// Sorts `times` and merges keys closer than [`KEY_TIME_EPSILON`].
pub(crate) fn sort_key_times(mut times: Vec<f32>) -> Vec<f32> {
	times.sort_by(f32::total_cmp);
	times.dedup_by(|later, earlier| (*later - *earlier).abs() <= KEY_TIME_EPSILON);
	times
}

fn evaluate_color(curves: &[AnimationCurve; 4], base: [f32; 4], time: f32) -> [f32; 4] {
	std::array::from_fn(|channel| curves[channel].evaluate(base[channel], time))
}

fn evaluate_pair(curves: &[AnimationCurve; 2], base: [f32; 2], time: f32) -> [f32; 2] {
	std::array::from_fn(|axis| curves[axis].evaluate(base[axis], time))
}

fn colors_animated(curves: &[AnimationCurve; 4]) -> bool {
	curves.iter().any(|curve| !curve.is_empty())
}

// =============================================================================
// Layer level property animation
// =============================================================================

/// Keyframes for whole-layer typography properties. Empty curves leave the base value alone.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TextAnimation {
	/// Default style font size (px).
	pub font_size: AnimationCurve,
	/// Default style tracking (1/1000 em).
	pub tracking: AnimationCurve,
	/// Scalar of [`ParagraphStyle::line_height`] (multiplier or px, keeping the mode).
	pub line_height: AnimationCurve,
	/// RGBA of a solid [`TextAppearance::fill`]. Gradient fills are not affected.
	pub fill_color: [AnimationCurve; 4],
	/// Width per [`super::TextStroke::id`].
	pub stroke_widths: Vec<(u32, AnimationCurve)>,
	/// RGBA per [`super::TextStroke::id`].
	pub stroke_colors: Vec<(u32, [AnimationCurve; 4])>,
	/// Variable font axes of the default style.
	pub variations: Vec<(FontTag, AnimationCurve)>,
	/// [`super::ColorGlyphStyle::palette`].
	pub palette: AnimationCurve,
	/// RGBA per overridden palette entry ([`super::PaletteOverride::entry`]).
	pub palette_colors: Vec<(u16, [AnimationCurve; 4])>,
}

/// Styles with [`TextAnimation`] applied at one time.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimatedStyles {
	pub default_style: CharacterStyle,
	pub paragraph: ParagraphStyle,
	pub appearance: TextAppearance,
}

/// One scalar channel of a [`TextAnimation`] (what an inspector stopwatch toggles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextPropertyChannel {
	/// Default style font size, px.
	FontSize,
	/// Default style tracking, 1/1000 em.
	Tracking,
	/// Scalar of the paragraph line height.
	LineHeight,
	/// RGBA component (`0..4`) of a solid fill.
	FillColor(usize),
	/// Width of the stroke with this id, px.
	StrokeWidth(u32),
	/// RGBA component (`0..4`) of the stroke with this id.
	StrokeColor(u32, usize),
	/// Variable font axis of the default style.
	Variation(FontTag),
	/// Palette of the color glyphs.
	Palette,
	/// RGBA component (`0..4`) of the override of this palette entry.
	PaletteColor(u16, usize),
}

impl TextPropertyChannel {
	/// The four channels of the fill color.
	pub const FILL_COLOR: [Self; 4] = [
		Self::FillColor(0),
		Self::FillColor(1),
		Self::FillColor(2),
		Self::FillColor(3),
	];

	/// The four channels of a stroke's color.
	pub fn stroke_color(id: u32) -> [Self; 4] {
		std::array::from_fn(|component| Self::StrokeColor(id, component))
	}

	/// The four channels of a palette entry's override.
	pub fn palette_color(entry: u16) -> [Self; 4] {
		std::array::from_fn(|component| Self::PaletteColor(entry, component))
	}

	pub fn label(self) -> &'static str {
		match self {
			Self::FontSize => "Font Size",
			Self::Tracking => "Tracking",
			Self::LineHeight => "Line Height",
			Self::FillColor(_) => "Fill Color",
			Self::StrokeWidth(_) => "Stroke Width",
			Self::StrokeColor(..) => "Stroke Color",
			Self::Variation(_) => "Variation",
			Self::Palette => "Palette",
			Self::PaletteColor(..) => "Palette Color",
		}
	}
}

impl CurveSet for TextAnimation {
	fn for_each_curve(&self, visit: &mut dyn FnMut(&AnimationCurve)) {
		visit(&self.font_size);
		visit(&self.tracking);
		visit(&self.line_height);
		self.fill_color.iter().for_each(&mut *visit);
		self.stroke_widths.iter().for_each(|(_, curve)| visit(curve));
		self.stroke_colors
			.iter()
			.flat_map(|(_, curves)| curves.iter())
			.for_each(&mut *visit);
		self.variations.iter().for_each(|(_, curve)| visit(curve));
		visit(&self.palette);
		self.palette_colors
			.iter()
			.flat_map(|(_, curves)| curves.iter())
			.for_each(&mut *visit);
	}

	fn for_each_curve_mut(&mut self, visit: &mut dyn FnMut(&mut AnimationCurve)) {
		visit(&mut self.font_size);
		visit(&mut self.tracking);
		visit(&mut self.line_height);
		self.fill_color.iter_mut().for_each(&mut *visit);
		self.stroke_widths.iter_mut().for_each(|(_, curve)| visit(curve));
		self.stroke_colors
			.iter_mut()
			.flat_map(|(_, curves)| curves.iter_mut())
			.for_each(&mut *visit);
		self.variations.iter_mut().for_each(|(_, curve)| visit(curve));
		visit(&mut self.palette);
		self.palette_colors
			.iter_mut()
			.flat_map(|(_, curves)| curves.iter_mut())
			.for_each(&mut *visit);
	}
}

impl TextAnimation {
	pub fn is_empty(&self) -> bool {
		let mut empty = true;
		self.for_each_curve(&mut |curve| empty &= curve.is_empty());
		empty
	}

	/// Base styles with every non-empty curve applied at `time`.
	pub fn evaluate(
		&self,
		time: f32,
		default_style: &CharacterStyle,
		paragraph: &ParagraphStyle,
		appearance: &TextAppearance,
	) -> AnimatedStyles {
		let mut style = default_style.clone();
		style.font_size = self.font_size.evaluate(style.font_size, time).max(0.0);
		style.tracking = self.tracking.evaluate(style.tracking, time);
		for (tag, curve) in &self.variations {
			if curve.is_empty() {
				continue;
			}
			let base = style.font.variation(*tag).unwrap_or_default();
			style.font.set_variation(*tag, curve.evaluate(base, time));
		}

		let mut paragraph = paragraph.clone();
		let line_height = paragraph.line_height.value();
		paragraph.line_height = paragraph
			.line_height
			.with_value(self.line_height.evaluate(line_height, time));

		let mut appearance = appearance.clone();
		if colors_animated(&self.fill_color)
			&& let FillStyle::Solid(color) = &mut appearance.fill
		{
			*color = evaluate_color(&self.fill_color, *color, time);
		}
		for (id, curve) in &self.stroke_widths {
			if let Some(stroke) = appearance.stroke_mut(*id) {
				stroke.width = curve.evaluate(stroke.width, time).max(0.0);
			}
		}
		for (id, curves) in &self.stroke_colors {
			if let Some(stroke) = appearance.stroke_mut(*id) {
				stroke.color = evaluate_color(curves, stroke.color, time);
			}
		}
		let color_glyphs = &mut appearance.color_glyphs;
		color_glyphs.palette = self.palette.evaluate(color_glyphs.palette, time).max(0.0);
		for (entry, curves) in &self.palette_colors {
			if let Some(color) = color_glyphs.override_mut(*entry) {
				*color = evaluate_color(curves, *color, time);
			}
		}

		AnimatedStyles {
			default_style: style,
			paragraph,
			appearance,
		}
	}

	/// Width curve of a stroke, created on demand.
	pub fn stroke_width_curve_mut(&mut self, id: u32) -> &mut AnimationCurve {
		let index = match self.stroke_widths.iter().position(|(stroke, _)| *stroke == id) {
			Some(index) => index,
			None => {
				self.stroke_widths.push((id, AnimationCurve::default()));
				self.stroke_widths.len() - 1
			}
		};
		&mut self.stroke_widths[index].1
	}

	/// Color curves of a stroke, created on demand.
	pub fn stroke_color_curves_mut(&mut self, id: u32) -> &mut [AnimationCurve; 4] {
		let index = match self.stroke_colors.iter().position(|(stroke, _)| *stroke == id) {
			Some(index) => index,
			None => {
				self.stroke_colors.push((id, Default::default()));
				self.stroke_colors.len() - 1
			}
		};
		&mut self.stroke_colors[index].1
	}

	/// Curve of a variable axis, created on demand.
	pub fn variation_curve_mut(&mut self, tag: FontTag) -> &mut AnimationCurve {
		let index = match self.variations.iter().position(|(axis, _)| *axis == tag) {
			Some(index) => index,
			None => {
				self.variations.push((tag, AnimationCurve::default()));
				self.variations.len() - 1
			}
		};
		&mut self.variations[index].1
	}

	/// Color curves of a palette entry's override, created on demand.
	pub fn palette_color_curves_mut(&mut self, entry: u16) -> &mut [AnimationCurve; 4] {
		let index = match self.palette_colors.iter().position(|(other, _)| *other == entry) {
			Some(index) => index,
			None => {
				self.palette_colors.push((entry, Default::default()));
				self.palette_colors.len() - 1
			}
		};
		&mut self.palette_colors[index].1
	}

	/// Curve of a channel, if it exists (stroke, palette and variation curves are created on demand by
	/// [`Self::curve_mut`]; color components must be `< 4`).
	pub fn curve(&self, channel: TextPropertyChannel) -> Option<&AnimationCurve> {
		match channel {
			TextPropertyChannel::FontSize => Some(&self.font_size),
			TextPropertyChannel::Tracking => Some(&self.tracking),
			TextPropertyChannel::LineHeight => Some(&self.line_height),
			TextPropertyChannel::FillColor(component) => self.fill_color.get(component),
			TextPropertyChannel::StrokeWidth(id) => self
				.stroke_widths
				.iter()
				.find(|(stroke, _)| *stroke == id)
				.map(|(_, curve)| curve),
			TextPropertyChannel::StrokeColor(id, component) => self
				.stroke_colors
				.iter()
				.find(|(stroke, _)| *stroke == id)
				.and_then(|(_, curves)| curves.get(component)),
			TextPropertyChannel::Variation(tag) => self
				.variations
				.iter()
				.find(|(axis, _)| *axis == tag)
				.map(|(_, curve)| curve),
			TextPropertyChannel::Palette => Some(&self.palette),
			TextPropertyChannel::PaletteColor(entry, component) => self
				.palette_colors
				.iter()
				.find(|(other, _)| *other == entry)
				.and_then(|(_, curves)| curves.get(component)),
		}
	}

	/// Curve of a channel, created on demand. `None` only for a color component `>= 4`.
	pub fn curve_mut(&mut self, channel: TextPropertyChannel) -> Option<&mut AnimationCurve> {
		match channel {
			TextPropertyChannel::FontSize => Some(&mut self.font_size),
			TextPropertyChannel::Tracking => Some(&mut self.tracking),
			TextPropertyChannel::LineHeight => Some(&mut self.line_height),
			TextPropertyChannel::FillColor(component) => self.fill_color.get_mut(component),
			TextPropertyChannel::StrokeWidth(id) => Some(self.stroke_width_curve_mut(id)),
			TextPropertyChannel::StrokeColor(id, component) if component < 4 => {
				Some(&mut self.stroke_color_curves_mut(id)[component])
			}
			TextPropertyChannel::StrokeColor(..) => None,
			TextPropertyChannel::Variation(tag) => Some(self.variation_curve_mut(tag)),
			TextPropertyChannel::Palette => Some(&mut self.palette),
			TextPropertyChannel::PaletteColor(entry, component) if component < 4 => {
				Some(&mut self.palette_color_curves_mut(entry)[component])
			}
			TextPropertyChannel::PaletteColor(..) => None,
		}
	}

	/// Whether the channel has keys.
	pub fn is_animated(&self, channel: TextPropertyChannel) -> bool {
		self.curve(channel).is_some_and(|curve| !curve.is_empty())
	}

	/// Whether the channel has a key at `time`.
	pub fn has_key_at(&self, channel: TextPropertyChannel, time: f32) -> bool {
		self.curve(channel).is_some_and(|curve| curve.key_at(time).is_some())
	}

	/// Closest key time of any curve strictly before / after (`forward`) `time`.
	pub fn adjacent_key_time(&self, time: f32, forward: bool) -> Option<f32> {
		adjacent_curve_key_time(self, time, forward)
	}

	/// Drops the tracks of a deleted stroke.
	pub fn remove_stroke(&mut self, id: u32) {
		self.stroke_widths.retain(|(stroke, _)| *stroke != id);
		self.stroke_colors.retain(|(stroke, _)| *stroke != id);
	}

	/// Drops the tracks of a removed palette override.
	pub fn remove_palette_override(&mut self, entry: u16) {
		self.palette_colors.retain(|(other, _)| *other != entry);
	}

	pub fn shift_times(&mut self, delta: f32) {
		shift_curve_times(self, delta);
	}

	/// Sorted, deduplicated key times of every curve.
	pub fn key_times(&self) -> Vec<f32> {
		let mut times = Vec::new();
		collect_key_times(self, &mut times);
		sort_key_times(times)
	}

	/// Easy Ease on every key sitting at `time`. Returns whether any key changed.
	pub fn easy_ease(&mut self, time: f32) -> bool {
		easy_ease_curves(self, time)
	}
}

// =============================================================================
// Source text
// =============================================================================

/// Text (and its spans) from `time` on, held until the next key.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceTextKey {
	pub time: f32,
	pub text: String,
	pub spans: Vec<StyleSpan>,
}

/// Hold keyframes for the text content itself (After Effects "Source Text").
///
/// Deserialization drops keys with a non-finite time, sorts the rest and merges keys closer than
/// [`KEY_TIME_EPSILON`] (the later key in the file wins), so the sorted invariant always holds.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct SourceTextTrack {
	/// Sorted by time.
	pub keys: Vec<SourceTextKey>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SourceTextTrackWire {
	keys: Vec<SourceTextKey>,
}

impl<'de> Deserialize<'de> for SourceTextTrack {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		let wire = SourceTextTrackWire::deserialize(deserializer)?;
		Ok(Self::sanitized(wire.keys))
	}
}

impl SourceTextTrack {
	fn sanitized(keys: Vec<SourceTextKey>) -> Self {
		let mut keys: Vec<SourceTextKey> = keys.into_iter().filter(|key| key.time.is_finite()).collect();
		// Stable: keys sharing a time keep their file order, so the later one replaces the earlier.
		keys.sort_by(|a, b| a.time.total_cmp(&b.time));
		let mut merged: Vec<SourceTextKey> = Vec::with_capacity(keys.len());
		for key in keys {
			match merged.last_mut() {
				Some(last) if key.time - last.time <= KEY_TIME_EPSILON => *last = key,
				_ => merged.push(key),
			}
		}
		Self { keys: merged }
	}

	pub fn is_empty(&self) -> bool {
		self.keys.is_empty()
	}

	/// Text and spans shown at `time`: the last key at or before `time`. Before the first key (and
	/// without keys) the fallback, i.e. the document's own text, is shown.
	pub fn evaluate_at<'a>(
		&'a self,
		time: f32,
		fallback_text: &'a str,
		fallback_spans: &'a [StyleSpan],
	) -> (&'a str, &'a [StyleSpan]) {
		let next = self.keys.partition_point(|key| key.time <= time + KEY_TIME_EPSILON);
		match next.checked_sub(1) {
			Some(index) => (&self.keys[index].text, &self.keys[index].spans),
			None => (fallback_text, fallback_spans),
		}
	}

	/// Adds a key, or replaces the key already at `time`. Returns its index.
	///
	/// A non-finite `time` is ignored (no key is added) and returns `0`.
	pub fn add_key(&mut self, time: f32, text: impl Into<String>, spans: Vec<StyleSpan>) -> usize {
		if !time.is_finite() {
			return 0;
		}
		let text = text.into();
		if let Some(index) = self.key_index_at(time) {
			let key = &mut self.keys[index];
			key.text = text;
			key.spans = spans;
			return index;
		}
		let index = self.keys.partition_point(|key| key.time < time);
		self.keys.insert(index, SourceTextKey { time, text, spans });
		index
	}

	/// Removes the key at `time`. Returns whether one existed.
	pub fn remove_key_at(&mut self, time: f32) -> bool {
		let Some(index) = self.key_index_at(time) else {
			return false;
		};
		self.keys.remove(index);
		true
	}

	pub fn key_at(&self, time: f32) -> Option<&SourceTextKey> {
		self.key_index_at(time).map(|index| &self.keys[index])
	}

	pub fn key_at_mut(&mut self, time: f32) -> Option<&mut SourceTextKey> {
		self.key_index_at(time).map(|index| &mut self.keys[index])
	}

	pub fn shift_times(&mut self, delta: f32) {
		if !delta.is_finite() {
			return;
		}
		for key in &mut self.keys {
			key.time += delta;
		}
	}

	pub fn key_times(&self) -> Vec<f32> {
		sort_key_times(self.keys.iter().map(|key| key.time).collect())
	}

	pub fn has_key_at(&self, time: f32) -> bool {
		self.key_index_at(time).is_some()
	}

	/// Stopwatch toggle: removes the key at `time`, or keys the text and spans shown at `time`
	/// (see [`Self::evaluate_at`]). Returns `true` when a key was added.
	pub fn toggle_key_at(&mut self, time: f32, fallback_text: &str, fallback_spans: &[StyleSpan]) -> bool {
		if self.remove_key_at(time) {
			return false;
		}
		let (text, spans) = self.evaluate_at(time, fallback_text, fallback_spans);
		let (text, spans) = (text.to_string(), spans.to_vec());
		self.add_key(time, text, spans);
		true
	}

	/// Time of the closest key strictly before `time`.
	pub fn previous_key_time(&self, time: f32) -> Option<f32> {
		self.keys
			.iter()
			.rev()
			.find(|key| key.time < time - KEY_TIME_EPSILON)
			.map(|key| key.time)
	}

	/// Time of the closest key strictly after `time`.
	pub fn next_key_time(&self, time: f32) -> Option<f32> {
		self.keys
			.iter()
			.find(|key| key.time > time + KEY_TIME_EPSILON)
			.map(|key| key.time)
	}

	/// [`Self::next_key_time`] when `forward`, else [`Self::previous_key_time`].
	pub fn adjacent_key_time(&self, time: f32, forward: bool) -> Option<f32> {
		if forward {
			self.next_key_time(time)
		} else {
			self.previous_key_time(time)
		}
	}

	/// Index of the key at `time` (a stable handle for [`Self::move_key`]).
	pub fn key_index_at(&self, time: f32) -> Option<usize> {
		self.keys
			.iter()
			.position(|key| (key.time - time).abs() <= KEY_TIME_EPSILON)
	}

	/// Moves key `index` to `time`, clamped between its neighbours like
	/// [`AnimationCurve::set_key`] (and not before 0 when it is the first key), so the key order
	/// and therefore every index stay valid during a drag. Returns whether the key exists.
	pub fn move_key(&mut self, index: usize, time: f32) -> bool {
		if index >= self.keys.len() || !time.is_finite() {
			return false;
		}
		let min_time = index
			.checked_sub(1)
			.map_or(0.0, |previous| self.keys[previous].time + KEY_TIME_EPSILON);
		let max_time = self
			.keys
			.get(index + 1)
			.map_or(f32::INFINITY, |next| next.time - KEY_TIME_EPSILON);
		// Keys closer than twice the epsilon (built through the public `keys` field) leave no
		// valid slot: keep the key where it is, like `AnimationCurve::set_key`.
		if min_time <= max_time {
			self.keys[index].time = time.max(min_time).min(max_time);
		}
		true
	}
}

// =============================================================================
// Range selector
// =============================================================================

/// What the selector counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RangeUnit {
	/// Grapheme clusters, spaces included.
	#[default]
	Characters,
	CharactersExcludingSpaces,
	Words,
	Lines,
}

/// Selection falloff across the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RangeShape {
	/// Fully selected inside, partially at the edges by coverage.
	#[default]
	Square,
	/// 0 before the range, rising to 1 after it.
	RampUp,
	/// 1 before the range, falling to 0 after it.
	RampDown,
	/// Peak in the middle, linear falloff.
	Triangle,
	/// Peak in the middle, circular falloff.
	Round,
	/// Peak in the middle, smoothstep falloff.
	Smooth,
}

/// Units that share one anchor point for animator transforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AnchorGrouping {
	#[default]
	Character,
	Word,
	Line,
	All,
}

/// After Effects style range selector. `start`, `end` and `offset` are percent of the unit count,
/// `amount` and the eases are percent (`-100..=100`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RangeSelector {
	pub unit: RangeUnit,
	pub start: f32,
	pub end: f32,
	pub offset: f32,
	pub amount: f32,
	pub shape: RangeShape,
	/// Flattens the falloff where the selection approaches 1 (negative steepens).
	pub ease_high: f32,
	/// Flattens the falloff where the selection approaches 0 (negative steepens).
	pub ease_low: f32,
	pub randomize_order: bool,
	pub random_seed: u32,
	pub start_curve: AnimationCurve,
	pub end_curve: AnimationCurve,
	pub offset_curve: AnimationCurve,
	pub amount_curve: AnimationCurve,
	pub ease_high_curve: AnimationCurve,
	pub ease_low_curve: AnimationCurve,
}

impl Default for RangeSelector {
	fn default() -> Self {
		Self {
			unit: RangeUnit::Characters,
			start: 0.0,
			end: 100.0,
			offset: 0.0,
			amount: 100.0,
			shape: RangeShape::Square,
			ease_high: 0.0,
			ease_low: 0.0,
			randomize_order: false,
			random_seed: 0,
			start_curve: AnimationCurve::default(),
			end_curve: AnimationCurve::default(),
			offset_curve: AnimationCurve::default(),
			amount_curve: AnimationCurve::default(),
			ease_high_curve: AnimationCurve::default(),
			ease_low_curve: AnimationCurve::default(),
		}
	}
}

impl CurveSet for RangeSelector {
	fn for_each_curve(&self, visit: &mut dyn FnMut(&AnimationCurve)) {
		visit(&self.start_curve);
		visit(&self.end_curve);
		visit(&self.offset_curve);
		visit(&self.amount_curve);
		visit(&self.ease_high_curve);
		visit(&self.ease_low_curve);
	}

	fn for_each_curve_mut(&mut self, visit: &mut dyn FnMut(&mut AnimationCurve)) {
		visit(&mut self.start_curve);
		visit(&mut self.end_curve);
		visit(&mut self.offset_curve);
		visit(&mut self.amount_curve);
		visit(&mut self.ease_high_curve);
		visit(&mut self.ease_low_curve);
	}
}

impl RangeSelector {
	pub fn evaluate(&self, time: f32) -> EvaluatedRangeSelector {
		EvaluatedRangeSelector {
			unit: self.unit,
			start: self.start_curve.evaluate(self.start, time),
			end: self.end_curve.evaluate(self.end, time),
			offset: self.offset_curve.evaluate(self.offset, time),
			amount: self.amount_curve.evaluate(self.amount, time),
			shape: self.shape,
			ease_high: self.ease_high_curve.evaluate(self.ease_high, time),
			ease_low: self.ease_low_curve.evaluate(self.ease_low, time),
			randomize_order: self.randomize_order,
			random_seed: self.random_seed,
		}
	}

	pub fn shift_times(&mut self, delta: f32) {
		shift_curve_times(self, delta);
	}

	pub fn key_times(&self) -> Vec<f32> {
		let mut times = Vec::new();
		collect_key_times(self, &mut times);
		sort_key_times(times)
	}

	pub fn easy_ease(&mut self, time: f32) -> bool {
		easy_ease_curves(self, time)
	}
}

/// A [`RangeSelector`] frozen at one time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EvaluatedRangeSelector {
	pub unit: RangeUnit,
	pub start: f32,
	pub end: f32,
	pub offset: f32,
	pub amount: f32,
	pub shape: RangeShape,
	pub ease_high: f32,
	pub ease_low: f32,
	pub randomize_order: bool,
	pub random_seed: u32,
}

impl EvaluatedRangeSelector {
	/// Selection weight of every unit, `-1..=1` (`amount` sign included).
	pub fn weights(&self, count: usize) -> Vec<f32> {
		if self.randomize_order {
			let ranks = random_ranks(count, self.random_seed);
			ranks.into_iter().map(|rank| self.weight_at_rank(rank, count)).collect()
		} else {
			(0..count).map(|index| self.weight_at_rank(index, count)).collect()
		}
	}

	/// Selection weight of unit `index` out of `count`. Prefer [`Self::weights`] for whole layouts
	/// when `randomize_order` is set.
	pub fn weight(&self, index: usize, count: usize) -> f32 {
		if index >= count {
			return 0.0;
		}
		let rank = if self.randomize_order {
			random_ranks(count, self.random_seed)[index]
		} else {
			index
		};
		self.weight_at_rank(rank, count)
	}

	fn weight_at_rank(&self, rank: usize, count: usize) -> f32 {
		let coverage = self.coverage(rank, count);
		let eased = ease_selection(coverage, self.ease_low, self.ease_high);
		eased * (self.amount / 100.0).clamp(-1.0, 1.0)
	}

	/// Unshaped-by-ease selection `0..=1` of the unit at position `rank`.
	fn coverage(&self, rank: usize, count: usize) -> f32 {
		if count == 0 {
			return 0.0;
		}
		let units = count as f32;
		let mut low = (self.start + self.offset) / 100.0 * units;
		let mut high = (self.end + self.offset) / 100.0 * units;
		if low > high {
			std::mem::swap(&mut low, &mut high);
		}
		let unit_start = rank as f32;
		match self.shape {
			RangeShape::Square => (high.min(unit_start + 1.0) - low.max(unit_start)).clamp(0.0, 1.0),
			shape => shaped_coverage(shape, unit_start + 0.5, low, high),
		}
	}
}

/// Selection of a unit centered at `center` for the non-square shapes over `low..high`.
fn shaped_coverage(shape: RangeShape, center: f32, low: f32, high: f32) -> f32 {
	let width = high - low;
	if width <= f32::EPSILON {
		return match shape {
			RangeShape::RampUp => f32::from(center >= high),
			RangeShape::RampDown => f32::from(center < low),
			_ => 0.0,
		};
	}
	let t = (center - low) / width;
	let inside = (0.0..=1.0).contains(&t);
	let peak = 1.0 - (2.0 * t - 1.0).abs();
	match shape {
		RangeShape::RampUp => t.clamp(0.0, 1.0),
		RangeShape::RampDown => 1.0 - t.clamp(0.0, 1.0),
		RangeShape::Triangle if inside => peak,
		RangeShape::Round if inside => (1.0 - (2.0 * t - 1.0).powi(2)).max(0.0).sqrt(),
		RangeShape::Smooth if inside => peak * peak * (3.0 - 2.0 * peak),
		RangeShape::Square | RangeShape::Triangle | RangeShape::Round | RangeShape::Smooth => 0.0,
	}
}

/// Remaps `value` (`0..=1`) through a cubic ease whose flatness near 0 / 1 is
/// `ease_low` / `ease_high` percent. Zero eases are the identity.
fn ease_selection(value: f32, ease_low: f32, ease_high: f32) -> f32 {
	let value = value.clamp(0.0, 1.0);
	let low = (ease_low / 100.0).clamp(-1.0, 1.0);
	let high = (ease_high / 100.0).clamp(-1.0, 1.0);
	if low == 0.0 && high == 0.0 {
		return value;
	}
	// Control points: positive ease pulls the handle along x (flat), negative along y (steep).
	let p1 = [low.max(0.0), (-low).max(0.0)];
	let p2 = [1.0 - high.max(0.0), 1.0 - (-high).max(0.0)];
	let mut lower = 0.0;
	let mut upper = 1.0;
	for _ in 0..24 {
		let parameter = (lower + upper) * 0.5;
		if cubic(0.0, p1[0], p2[0], 1.0, parameter) < value {
			lower = parameter;
		} else {
			upper = parameter;
		}
	}
	cubic(0.0, p1[1], p2[1], 1.0, (lower + upper) * 0.5).clamp(0.0, 1.0)
}

fn cubic(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
	let inverse = 1.0 - t;
	inverse.powi(3) * p0 + 3.0 * inverse.powi(2) * t * p1 + 3.0 * inverse * t.powi(2) * p2 + t.powi(3) * p3
}

/// `ranks[unit]` = the position the unit takes in a seeded shuffle.
fn random_ranks(count: usize, seed: u32) -> Vec<usize> {
	let mut order: Vec<usize> = (0..count).collect();
	let mut state = u64::from(seed) ^ 0x9E37_79B9_7F4A_7C15;
	for index in (1..count).rev() {
		let swap = (split_mix(&mut state) % (index as u64 + 1)) as usize;
		order.swap(index, swap);
	}
	let mut ranks = vec![0; count];
	for (rank, unit) in order.into_iter().enumerate() {
		ranks[unit] = rank;
	}
	ranks
}

fn split_mix(state: &mut u64) -> u64 {
	*state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
	let mut value = *state;
	value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
	value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
	value ^ (value >> 31)
}

// =============================================================================
// Animator properties
// =============================================================================

/// Values an animator blends towards on fully selected units. Every value is a delta (or a
/// factor for `scale`); `None` properties are not animated by this animator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimatorProperties {
	/// Px offset.
	pub position: [f32; 2],
	pub position_curves: [AnimationCurve; 2],
	/// Factor (1.0 = unchanged).
	pub scale: [f32; 2],
	pub scale_curves: [AnimationCurve; 2],
	/// Degrees, clockwise.
	pub rotation: f32,
	pub rotation_curve: AnimationCurve,
	/// Degrees.
	pub skew: f32,
	pub skew_curve: AnimationCurve,
	/// Degrees.
	pub skew_axis: f32,
	pub skew_axis_curve: AnimationCurve,
	/// Target opacity `0..=1`.
	pub opacity: Option<f32>,
	pub opacity_curve: AnimationCurve,
	/// Extra tracking in 1/1000 em.
	pub tracking: f32,
	pub tracking_curve: AnimationCurve,
	/// Target fill color.
	pub fill_color: Option<[f32; 4]>,
	pub fill_color_curves: [AnimationCurve; 4],
	/// Target stroke color (every stroke).
	pub stroke_color: Option<[f32; 4]>,
	pub stroke_color_curves: [AnimationCurve; 4],
	/// Target stroke width in px (every stroke).
	pub stroke_width: Option<f32>,
	pub stroke_width_curve: AnimationCurve,
}

impl Default for AnimatorProperties {
	fn default() -> Self {
		Self {
			position: [0.0, 0.0],
			position_curves: Default::default(),
			scale: [1.0, 1.0],
			scale_curves: Default::default(),
			rotation: 0.0,
			rotation_curve: AnimationCurve::default(),
			skew: 0.0,
			skew_curve: AnimationCurve::default(),
			skew_axis: 0.0,
			skew_axis_curve: AnimationCurve::default(),
			opacity: None,
			opacity_curve: AnimationCurve::default(),
			tracking: 0.0,
			tracking_curve: AnimationCurve::default(),
			fill_color: None,
			fill_color_curves: Default::default(),
			stroke_color: None,
			stroke_color_curves: Default::default(),
			stroke_width: None,
			stroke_width_curve: AnimationCurve::default(),
		}
	}
}

impl CurveSet for AnimatorProperties {
	fn for_each_curve(&self, visit: &mut dyn FnMut(&AnimationCurve)) {
		self.position_curves.iter().for_each(&mut *visit);
		self.scale_curves.iter().for_each(&mut *visit);
		visit(&self.rotation_curve);
		visit(&self.skew_curve);
		visit(&self.skew_axis_curve);
		visit(&self.opacity_curve);
		visit(&self.tracking_curve);
		self.fill_color_curves.iter().for_each(&mut *visit);
		self.stroke_color_curves.iter().for_each(&mut *visit);
		visit(&self.stroke_width_curve);
	}

	fn for_each_curve_mut(&mut self, visit: &mut dyn FnMut(&mut AnimationCurve)) {
		self.position_curves.iter_mut().for_each(&mut *visit);
		self.scale_curves.iter_mut().for_each(&mut *visit);
		visit(&mut self.rotation_curve);
		visit(&mut self.skew_curve);
		visit(&mut self.skew_axis_curve);
		visit(&mut self.opacity_curve);
		visit(&mut self.tracking_curve);
		self.fill_color_curves.iter_mut().for_each(&mut *visit);
		self.stroke_color_curves.iter_mut().for_each(&mut *visit);
		visit(&mut self.stroke_width_curve);
	}
}

impl AnimatorProperties {
	pub fn evaluate(&self, time: f32) -> EvaluatedAnimatorProperties {
		EvaluatedAnimatorProperties {
			position: evaluate_pair(&self.position_curves, self.position, time),
			scale: evaluate_pair(&self.scale_curves, self.scale, time),
			rotation: self.rotation_curve.evaluate(self.rotation, time),
			skew: self.skew_curve.evaluate(self.skew, time),
			skew_axis: self.skew_axis_curve.evaluate(self.skew_axis, time),
			opacity: self
				.opacity
				.map(|opacity| self.opacity_curve.evaluate(opacity, time).clamp(0.0, 1.0)),
			tracking: self.tracking_curve.evaluate(self.tracking, time),
			fill_color: self
				.fill_color
				.map(|color| evaluate_color(&self.fill_color_curves, color, time)),
			stroke_color: self
				.stroke_color
				.map(|color| evaluate_color(&self.stroke_color_curves, color, time)),
			stroke_width: self
				.stroke_width
				.map(|width| self.stroke_width_curve.evaluate(width, time).max(0.0)),
		}
	}
}

/// [`AnimatorProperties`] frozen at one time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EvaluatedAnimatorProperties {
	pub position: [f32; 2],
	pub scale: [f32; 2],
	pub rotation: f32,
	pub skew: f32,
	pub skew_axis: f32,
	pub opacity: Option<f32>,
	pub tracking: f32,
	pub fill_color: Option<[f32; 4]>,
	pub stroke_color: Option<[f32; 4]>,
	pub stroke_width: Option<f32>,
}

impl EvaluatedAnimatorProperties {
	/// Position offset scaled by a selection weight.
	pub fn weighted_position(&self, weight: f32) -> [f32; 2] {
		[self.position[0] * weight, self.position[1] * weight]
	}

	/// Scale factor blended from 1 by a selection weight.
	pub fn weighted_scale(&self, weight: f32) -> [f32; 2] {
		[
			1.0 + (self.scale[0] - 1.0) * weight,
			1.0 + (self.scale[1] - 1.0) * weight,
		]
	}

	/// `base` opacity blended towards the target by a selection weight (absolute value).
	pub fn weighted_opacity(&self, base: f32, weight: f32) -> f32 {
		self.opacity.map_or(base, |target| {
			let weight = weight.abs().min(1.0);
			(base + (target - base) * weight).clamp(0.0, 1.0)
		})
	}

	/// `base` color blended towards the fill target by a selection weight (absolute value).
	pub fn weighted_fill_color(&self, base: [f32; 4], weight: f32) -> [f32; 4] {
		blend_color(base, self.fill_color, weight)
	}

	/// `base` color blended towards the stroke target by a selection weight (absolute value).
	pub fn weighted_stroke_color(&self, base: [f32; 4], weight: f32) -> [f32; 4] {
		blend_color(base, self.stroke_color, weight)
	}
}

fn blend_color(base: [f32; 4], target: Option<[f32; 4]>, weight: f32) -> [f32; 4] {
	let Some(target) = target else {
		return base;
	};
	let weight = weight.abs().min(1.0);
	std::array::from_fn(|channel| base[channel] + (target[channel] - base[channel]) * weight)
}

// =============================================================================
// Animator
// =============================================================================

/// One animator: a range selector plus the properties it drives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextAnimator {
	pub id: u32,
	pub name: String,
	pub enabled: bool,
	pub selector: RangeSelector,
	pub anchor_grouping: AnchorGrouping,
	/// Anchor inside each group, percent of the group bounds; `[0, 0]` = horizontal center on the
	/// baseline (After Effects' default).
	pub grouping_alignment: [f32; 2],
	pub properties: AnimatorProperties,
}

impl Default for TextAnimator {
	fn default() -> Self {
		Self {
			id: 0,
			name: "Animator 1".to_string(),
			enabled: true,
			selector: RangeSelector::default(),
			anchor_grouping: AnchorGrouping::Character,
			grouping_alignment: [0.0, 0.0],
			properties: AnimatorProperties::default(),
		}
	}
}

impl CurveSet for TextAnimator {
	fn for_each_curve(&self, visit: &mut dyn FnMut(&AnimationCurve)) {
		self.selector.for_each_curve(visit);
		self.properties.for_each_curve(visit);
	}

	fn for_each_curve_mut(&mut self, visit: &mut dyn FnMut(&mut AnimationCurve)) {
		self.selector.for_each_curve_mut(visit);
		self.properties.for_each_curve_mut(visit);
	}
}

impl TextAnimator {
	pub fn new(id: u32, name: impl Into<String>) -> Self {
		Self {
			id,
			name: name.into(),
			..Self::default()
		}
	}

	pub fn evaluate(&self, time: f32) -> EvaluatedAnimator {
		EvaluatedAnimator {
			id: self.id,
			selector: self.selector.evaluate(time),
			anchor_grouping: self.anchor_grouping,
			grouping_alignment: self.grouping_alignment,
			properties: self.properties.evaluate(time),
		}
	}

	pub fn shift_times(&mut self, delta: f32) {
		shift_curve_times(self, delta);
	}

	pub fn key_times(&self) -> Vec<f32> {
		let mut times = Vec::new();
		collect_key_times(self, &mut times);
		sort_key_times(times)
	}

	pub fn easy_ease(&mut self, time: f32) -> bool {
		easy_ease_curves(self, time)
	}

	/// Closest key time of any selector / property curve strictly before / after (`forward`)
	/// `time`.
	pub fn adjacent_key_time(&self, time: f32, forward: bool) -> Option<f32> {
		adjacent_curve_key_time(self, time, forward)
	}

	/// Curve of a channel. `None` only for a color component `>= 4`.
	pub fn curve(&self, channel: AnimatorChannel) -> Option<&AnimationCurve> {
		let selector = &self.selector;
		let properties = &self.properties;
		Some(match channel {
			AnimatorChannel::SelectorStart => &selector.start_curve,
			AnimatorChannel::SelectorEnd => &selector.end_curve,
			AnimatorChannel::SelectorOffset => &selector.offset_curve,
			AnimatorChannel::SelectorAmount => &selector.amount_curve,
			AnimatorChannel::SelectorEaseHigh => &selector.ease_high_curve,
			AnimatorChannel::SelectorEaseLow => &selector.ease_low_curve,
			AnimatorChannel::PositionX => &properties.position_curves[0],
			AnimatorChannel::PositionY => &properties.position_curves[1],
			AnimatorChannel::ScaleX => &properties.scale_curves[0],
			AnimatorChannel::ScaleY => &properties.scale_curves[1],
			AnimatorChannel::Rotation => &properties.rotation_curve,
			AnimatorChannel::Skew => &properties.skew_curve,
			AnimatorChannel::SkewAxis => &properties.skew_axis_curve,
			AnimatorChannel::Opacity => &properties.opacity_curve,
			AnimatorChannel::Tracking => &properties.tracking_curve,
			AnimatorChannel::FillColor(component) => properties.fill_color_curves.get(component)?,
			AnimatorChannel::StrokeColor(component) => properties.stroke_color_curves.get(component)?,
			AnimatorChannel::StrokeWidth => &properties.stroke_width_curve,
		})
	}

	/// Mutable curve of a channel. `None` only for a color component `>= 4`.
	pub fn curve_mut(&mut self, channel: AnimatorChannel) -> Option<&mut AnimationCurve> {
		let selector = &mut self.selector;
		let properties = &mut self.properties;
		Some(match channel {
			AnimatorChannel::SelectorStart => &mut selector.start_curve,
			AnimatorChannel::SelectorEnd => &mut selector.end_curve,
			AnimatorChannel::SelectorOffset => &mut selector.offset_curve,
			AnimatorChannel::SelectorAmount => &mut selector.amount_curve,
			AnimatorChannel::SelectorEaseHigh => &mut selector.ease_high_curve,
			AnimatorChannel::SelectorEaseLow => &mut selector.ease_low_curve,
			AnimatorChannel::PositionX => &mut properties.position_curves[0],
			AnimatorChannel::PositionY => &mut properties.position_curves[1],
			AnimatorChannel::ScaleX => &mut properties.scale_curves[0],
			AnimatorChannel::ScaleY => &mut properties.scale_curves[1],
			AnimatorChannel::Rotation => &mut properties.rotation_curve,
			AnimatorChannel::Skew => &mut properties.skew_curve,
			AnimatorChannel::SkewAxis => &mut properties.skew_axis_curve,
			AnimatorChannel::Opacity => &mut properties.opacity_curve,
			AnimatorChannel::Tracking => &mut properties.tracking_curve,
			AnimatorChannel::FillColor(component) => properties.fill_color_curves.get_mut(component)?,
			AnimatorChannel::StrokeColor(component) => properties.stroke_color_curves.get_mut(component)?,
			AnimatorChannel::StrokeWidth => &mut properties.stroke_width_curve,
		})
	}

	/// Static value of a channel; `None` while an optional property (opacity, colors, stroke
	/// width) is not enabled on this animator.
	pub fn base_value(&self, channel: AnimatorChannel) -> Option<f32> {
		let selector = &self.selector;
		let properties = &self.properties;
		match channel {
			AnimatorChannel::SelectorStart => Some(selector.start),
			AnimatorChannel::SelectorEnd => Some(selector.end),
			AnimatorChannel::SelectorOffset => Some(selector.offset),
			AnimatorChannel::SelectorAmount => Some(selector.amount),
			AnimatorChannel::SelectorEaseHigh => Some(selector.ease_high),
			AnimatorChannel::SelectorEaseLow => Some(selector.ease_low),
			AnimatorChannel::PositionX => Some(properties.position[0]),
			AnimatorChannel::PositionY => Some(properties.position[1]),
			AnimatorChannel::ScaleX => Some(properties.scale[0]),
			AnimatorChannel::ScaleY => Some(properties.scale[1]),
			AnimatorChannel::Rotation => Some(properties.rotation),
			AnimatorChannel::Skew => Some(properties.skew),
			AnimatorChannel::SkewAxis => Some(properties.skew_axis),
			AnimatorChannel::Opacity => properties.opacity,
			AnimatorChannel::Tracking => Some(properties.tracking),
			AnimatorChannel::FillColor(component) => properties.fill_color?.get(component).copied(),
			AnimatorChannel::StrokeColor(component) => properties.stroke_color?.get(component).copied(),
			AnimatorChannel::StrokeWidth => properties.stroke_width,
		}
	}

	/// Sets the static value of a channel. Writing an optional property enables it (colors start
	/// from white fill / black stroke). Returns `false` for a color component `>= 4`.
	pub fn set_base_value(&mut self, channel: AnimatorChannel, value: f32) -> bool {
		let selector = &mut self.selector;
		let properties = &mut self.properties;
		match channel {
			AnimatorChannel::SelectorStart => selector.start = value,
			AnimatorChannel::SelectorEnd => selector.end = value,
			AnimatorChannel::SelectorOffset => selector.offset = value,
			AnimatorChannel::SelectorAmount => selector.amount = value,
			AnimatorChannel::SelectorEaseHigh => selector.ease_high = value,
			AnimatorChannel::SelectorEaseLow => selector.ease_low = value,
			AnimatorChannel::PositionX => properties.position[0] = value,
			AnimatorChannel::PositionY => properties.position[1] = value,
			AnimatorChannel::ScaleX => properties.scale[0] = value,
			AnimatorChannel::ScaleY => properties.scale[1] = value,
			AnimatorChannel::Rotation => properties.rotation = value,
			AnimatorChannel::Skew => properties.skew = value,
			AnimatorChannel::SkewAxis => properties.skew_axis = value,
			AnimatorChannel::Opacity => properties.opacity = Some(value.clamp(0.0, 1.0)),
			AnimatorChannel::Tracking => properties.tracking = value,
			AnimatorChannel::FillColor(component) if component < 4 => {
				properties.fill_color.get_or_insert(WHITE)[component] = value;
			}
			AnimatorChannel::StrokeColor(component) if component < 4 => {
				properties.stroke_color.get_or_insert(BLACK)[component] = value;
			}
			AnimatorChannel::FillColor(_) | AnimatorChannel::StrokeColor(_) => return false,
			AnimatorChannel::StrokeWidth => properties.stroke_width = Some(value.max(0.0)),
		}
		true
	}

	/// Channel value at `time` (clamped like [`AnimatorProperties::evaluate`]); `None` while the
	/// property is not enabled.
	pub fn value_at(&self, channel: AnimatorChannel, time: f32) -> Option<f32> {
		let base = self.base_value(channel)?;
		let value = self.curve(channel)?.evaluate(base, time);
		Some(match channel {
			AnimatorChannel::Opacity => value.clamp(0.0, 1.0),
			AnimatorChannel::StrokeWidth => value.max(0.0),
			_ => value,
		})
	}

	/// Animated channels get a key at `time`, static ones a new base value (enabling optional
	/// properties). Returns `false` for a color component `>= 4`.
	pub fn set_value_at(&mut self, channel: AnimatorChannel, time: f32, value: f32) -> bool {
		if self.is_animated(channel) && self.base_value(channel).is_some() {
			let value = match channel {
				AnimatorChannel::Opacity => value.clamp(0.0, 1.0),
				AnimatorChannel::StrokeWidth => value.max(0.0),
				_ => value,
			};
			if let Some(curve) = self.curve_mut(channel) {
				curve.add_key(time, value);
				return true;
			}
			return false;
		}
		self.set_base_value(channel, value)
	}

	pub fn is_animated(&self, channel: AnimatorChannel) -> bool {
		self.curve(channel).is_some_and(|curve| !curve.is_empty())
	}

	pub fn has_key_at(&self, channel: AnimatorChannel, time: f32) -> bool {
		self.curve(channel).is_some_and(|curve| curve.key_at(time).is_some())
	}

	/// Stopwatch toggle: removes the key at `time` (the last key leaves its value as the static
	/// value), or keys the current value. Returns `true` when a key was added; disabled optional
	/// properties are left alone.
	pub fn toggle_key_at(&mut self, channel: AnimatorChannel, time: f32) -> bool {
		let Some(value) = self.value_at(channel, time) else {
			return false;
		};
		let Some(curve) = self.curve_mut(channel) else {
			return false;
		};
		let added = toggle_curve_key(curve, time, value);
		if !added && curve.is_empty() {
			self.set_base_value(channel, value);
		}
		added
	}
}

/// One scalar channel of a [`TextAnimator`] (range selector or animated property).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatorChannel {
	SelectorStart,
	SelectorEnd,
	SelectorOffset,
	SelectorAmount,
	SelectorEaseHigh,
	SelectorEaseLow,
	PositionX,
	PositionY,
	ScaleX,
	ScaleY,
	Rotation,
	Skew,
	SkewAxis,
	Opacity,
	Tracking,
	/// RGBA component `0..4`.
	FillColor(usize),
	/// RGBA component `0..4`.
	StrokeColor(usize),
	StrokeWidth,
}

impl AnimatorChannel {
	/// Every channel, in inspector order.
	pub const ALL: [Self; 24] = [
		Self::SelectorStart,
		Self::SelectorEnd,
		Self::SelectorOffset,
		Self::SelectorAmount,
		Self::SelectorEaseHigh,
		Self::SelectorEaseLow,
		Self::PositionX,
		Self::PositionY,
		Self::ScaleX,
		Self::ScaleY,
		Self::Rotation,
		Self::Skew,
		Self::SkewAxis,
		Self::Opacity,
		Self::Tracking,
		Self::FillColor(0),
		Self::FillColor(1),
		Self::FillColor(2),
		Self::FillColor(3),
		Self::StrokeColor(0),
		Self::StrokeColor(1),
		Self::StrokeColor(2),
		Self::StrokeColor(3),
		Self::StrokeWidth,
	];

	pub fn label(self) -> &'static str {
		match self {
			Self::SelectorStart => "Start",
			Self::SelectorEnd => "End",
			Self::SelectorOffset => "Offset",
			Self::SelectorAmount => "Amount",
			Self::SelectorEaseHigh => "Ease High",
			Self::SelectorEaseLow => "Ease Low",
			Self::PositionX => "Position X",
			Self::PositionY => "Position Y",
			Self::ScaleX => "Scale X",
			Self::ScaleY => "Scale Y",
			Self::Rotation => "Rotation",
			Self::Skew => "Skew",
			Self::SkewAxis => "Skew Axis",
			Self::Opacity => "Opacity",
			Self::Tracking => "Tracking",
			Self::FillColor(_) => "Fill Color",
			Self::StrokeColor(_) => "Stroke Color",
			Self::StrokeWidth => "Stroke Width",
		}
	}
}

/// A [`TextAnimator`] frozen at one time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EvaluatedAnimator {
	pub id: u32,
	pub selector: EvaluatedRangeSelector,
	pub anchor_grouping: AnchorGrouping,
	pub grouping_alignment: [f32; 2],
	pub properties: EvaluatedAnimatorProperties,
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::appearance::TextStroke;
	use crate::model::paragraph::LineHeightMode;
	use nade_core::Interpolation;

	fn linear(points: &[(f32, f32)]) -> AnimationCurve {
		let mut curve = AnimationCurve::default();
		for &(time, value) in points {
			let id = curve.add_key(time, value);
			curve.set_interpolation(id, Interpolation::Linear);
		}
		curve
	}

	fn close(a: f32, b: f32) -> bool {
		(a - b).abs() < 1e-3
	}

	fn texts(track: &SourceTextTrack) -> Vec<&str> {
		track.keys.iter().map(|key| key.text.as_str()).collect()
	}

	#[test]
	fn text_animation_applies_curves() {
		let mut appearance = TextAppearance::default();
		let stroke = appearance.add_stroke(TextStroke::default());
		let mut animation = TextAnimation {
			font_size: linear(&[(0.0, 10.0), (2.0, 30.0)]),
			line_height: linear(&[(0.0, 1.0), (2.0, 2.0)]),
			..TextAnimation::default()
		};
		animation.fill_color[0] = linear(&[(0.0, 0.0), (2.0, 1.0)]);
		*animation.stroke_width_curve_mut(stroke) = linear(&[(0.0, 0.0), (2.0, 8.0)]);
		*animation.variation_curve_mut(FontTag::WEIGHT) = linear(&[(0.0, 100.0), (2.0, 900.0)]);

		let animated = animation.evaluate(1.0, &CharacterStyle::default(), &ParagraphStyle::default(), &appearance);
		assert!(close(animated.default_style.font_size, 20.0));
		assert!(close(
			animated.default_style.font.variation(FontTag::WEIGHT).unwrap(),
			500.0
		));
		assert_eq!(animated.paragraph.line_height, LineHeightMode::Auto(1.5));
		assert!(close(animated.appearance.fill.solid_color().unwrap()[0], 0.5));
		assert!(close(animated.appearance.stroke(stroke).unwrap().width, 4.0));
		assert!(!animation.is_empty());
		assert!(TextAnimation::default().is_empty());
	}

	#[test]
	fn text_animation_shifts_and_eases() {
		let mut animation = TextAnimation {
			font_size: linear(&[(1.0, 10.0), (3.0, 30.0)]),
			tracking: linear(&[(3.0, 0.0), (5.0, 100.0)]),
			..TextAnimation::default()
		};
		assert_eq!(animation.key_times(), vec![1.0, 3.0, 5.0]);
		animation.shift_times(0.5);
		assert_eq!(animation.key_times(), vec![1.5, 3.5, 5.5]);
		assert!(animation.easy_ease(3.5));
		assert_eq!(
			animation.font_size.key_at(3.5).unwrap().interpolation,
			Interpolation::Bezier
		);
		assert_eq!(
			animation.tracking.key_at(3.5).unwrap().interpolation,
			Interpolation::Bezier
		);
		assert!(!animation.easy_ease(10.0));
	}

	#[test]
	fn source_text_holds_keys() {
		let mut track = SourceTextTrack::default();
		assert_eq!(track.evaluate_at(1.0, "fallback", &[]).0, "fallback");

		track.add_key(2.0, "second", Vec::new());
		track.add_key(1.0, "first", Vec::new());
		assert_eq!(track.evaluate_at(0.0, "fallback", &[]).0, "fallback");
		assert_eq!(track.evaluate_at(1.0, "fallback", &[]).0, "first");
		assert_eq!(track.evaluate_at(1.5, "fallback", &[]).0, "first");
		assert_eq!(track.evaluate_at(2.0, "fallback", &[]).0, "second");
		assert_eq!(track.evaluate_at(9.0, "fallback", &[]).0, "second");

		track.add_key(2.0, "replaced", Vec::new());
		assert_eq!(track.keys.len(), 2);
		assert_eq!(track.key_at(2.0).unwrap().text, "replaced");

		track.shift_times(1.0);
		assert_eq!(track.key_times(), vec![2.0, 3.0]);
		assert!(track.remove_key_at(2.0));
		assert!(!track.remove_key_at(2.0));
		assert_eq!(track.evaluate_at(3.5, "fallback", &[]).0, "replaced");
		assert_eq!(track.evaluate_at(0.0, "fallback", &[]).0, "fallback");
	}

	#[test]
	fn square_selector_covers_partial_units() {
		let selector = RangeSelector {
			start: 0.0,
			end: 50.0,
			..RangeSelector::default()
		}
		.evaluate(0.0);
		assert_eq!(selector.weights(4), vec![1.0, 1.0, 0.0, 0.0]);

		let partial = RangeSelector {
			start: 0.0,
			end: 37.5,
			..RangeSelector::default()
		}
		.evaluate(0.0);
		let weights = partial.weights(4);
		assert!(close(weights[1], 0.5));
		assert_eq!(weights[2], 0.0);

		let reversed = RangeSelector {
			start: 100.0,
			end: 50.0,
			amount: -50.0,
			..RangeSelector::default()
		}
		.evaluate(0.0);
		assert_eq!(reversed.weights(2), vec![0.0, -0.5]);
		assert_eq!(reversed.weight(1, 2), -0.5);
		assert_eq!(reversed.weight(5, 2), 0.0);
	}

	#[test]
	fn selector_shapes() {
		let shaped = |shape| {
			RangeSelector {
				shape,
				..RangeSelector::default()
			}
			.evaluate(0.0)
			.weights(5)
		};
		let ramp_up = shaped(RangeShape::RampUp);
		assert!(ramp_up.windows(2).all(|pair| pair[0] < pair[1]));
		let ramp_down = shaped(RangeShape::RampDown);
		assert!(ramp_down.windows(2).all(|pair| pair[0] > pair[1]));
		for shape in [RangeShape::Triangle, RangeShape::Round, RangeShape::Smooth] {
			let weights = shaped(shape);
			assert!(close(weights[2], 1.0), "{shape:?} peaks in the middle");
			assert!(weights[0] < weights[1] && close(weights[0], weights[4]));
		}
	}

	#[test]
	fn eases_reshape_but_keep_endpoints() {
		assert_eq!(ease_selection(0.3, 0.0, 0.0), 0.3);
		assert!(close(ease_selection(0.0, 100.0, 100.0), 0.0));
		assert!(close(ease_selection(1.0, 100.0, 100.0), 1.0));
		assert!(ease_selection(0.2, 100.0, 0.0) < 0.2);
		assert!(ease_selection(0.8, 0.0, 100.0) > 0.8);
		assert!(ease_selection(0.2, -100.0, 0.0) > 0.2);
	}

	#[test]
	fn random_order_is_a_seeded_permutation() {
		let selector = RangeSelector {
			end: 30.0,
			randomize_order: true,
			random_seed: 7,
			..RangeSelector::default()
		}
		.evaluate(0.0);
		let weights = selector.weights(10);
		assert_eq!(weights.iter().filter(|&&weight| weight == 1.0).count(), 3);
		assert_eq!(weights, selector.weights(10));
		assert_eq!(selector.weight(4, 10), weights[4]);

		let mut ranks = random_ranks(10, 7);
		ranks.sort_unstable();
		assert_eq!(ranks, (0..10).collect::<Vec<_>>());
		assert_ne!(random_ranks(10, 7), random_ranks(10, 8));
	}

	#[test]
	fn animator_evaluates_selector_and_properties() {
		let mut animator = TextAnimator::new(3, "Fade");
		animator.selector.offset_curve = linear(&[(0.0, -100.0), (1.0, 0.0)]);
		animator.properties.opacity = Some(0.0);
		animator.properties.position = [0.0, 20.0];
		animator.properties.position_curves[1] = linear(&[(0.0, 40.0), (1.0, 0.0)]);
		animator.properties.fill_color = Some([1.0, 0.0, 0.0, 1.0]);

		let evaluated = animator.evaluate(0.5);
		assert_eq!(evaluated.id, 3);
		assert!(close(evaluated.selector.offset, -50.0));
		assert!(close(evaluated.properties.position[1], 20.0));
		assert_eq!(evaluated.properties.opacity, Some(0.0));
		assert_eq!(evaluated.properties.stroke_width, None);
		assert!(close(evaluated.properties.weighted_opacity(1.0, 0.25), 0.75));
		assert_eq!(evaluated.properties.weighted_scale(0.5), [1.0, 1.0]);
		assert!(close(
			evaluated.properties.weighted_fill_color([0.0, 0.0, 0.0, 1.0], 0.5)[0],
			0.5
		));
		assert_eq!(evaluated.properties.weighted_stroke_color(BLACK, 1.0), BLACK);

		assert_eq!(animator.key_times(), vec![0.0, 1.0]);
		animator.shift_times(2.0);
		assert_eq!(animator.key_times(), vec![2.0, 3.0]);
		assert!(animator.easy_ease(3.0));
		assert_eq!(
			animator.properties.position_curves[1]
				.key_at(3.0)
				.unwrap()
				.interpolation,
			Interpolation::Bezier
		);
	}

	#[test]
	fn text_animation_channels_resolve_curves() {
		let mut animation = TextAnimation::default();
		assert!(animation.curve(TextPropertyChannel::StrokeWidth(3)).is_none());
		assert!(animation.curve_mut(TextPropertyChannel::FillColor(4)).is_none());
		assert!(animation.curve_mut(TextPropertyChannel::StrokeColor(1, 7)).is_none());
		for channel in [
			TextPropertyChannel::FontSize,
			TextPropertyChannel::Tracking,
			TextPropertyChannel::LineHeight,
			TextPropertyChannel::FillColor(2),
			TextPropertyChannel::StrokeWidth(3),
			TextPropertyChannel::StrokeColor(3, 1),
			TextPropertyChannel::Variation(FontTag::WEIGHT),
		] {
			animation.curve_mut(channel).unwrap().add_key(1.0, 5.0);
			assert!(animation.is_animated(channel), "{channel:?}");
			assert!(animation.has_key_at(channel, 1.0));
			assert!(!animation.has_key_at(channel, 2.0));
			assert!(!channel.label().is_empty());
		}
		assert_eq!(animation.stroke_widths.len(), 1);
		assert_eq!(animation.stroke_colors[0].1[1].keys().len(), 1);
		assert_eq!(
			TextPropertyChannel::stroke_color(3)[2],
			TextPropertyChannel::StrokeColor(3, 2)
		);
		assert_eq!(TextPropertyChannel::FILL_COLOR[3], TextPropertyChannel::FillColor(3));

		animation.tracking.add_key(3.0, 1.0);
		assert_eq!(animation.adjacent_key_time(1.0, true), Some(3.0));
		assert_eq!(animation.adjacent_key_time(3.0, false), Some(1.0));
		assert_eq!(animation.adjacent_key_time(3.0, true), None);
	}

	#[test]
	fn source_text_stopwatch_and_navigation() {
		let mut track = SourceTextTrack::default();
		assert!(track.toggle_key_at(1.0, "base", &[]));
		assert!(track.has_key_at(1.0));
		assert_eq!(track.key_at(1.0).unwrap().text, "base");
		track.key_at_mut(1.0).unwrap().text = "edited".into();
		// A new key copies what is shown at that time.
		assert!(track.toggle_key_at(3.0, "base", &[]));
		assert_eq!(texts(&track), vec!["edited", "edited"]);
		track.add_key(2.0, "middle", Vec::new());

		assert_eq!(track.previous_key_time(2.0), Some(1.0));
		assert_eq!(track.next_key_time(2.0), Some(3.0));
		assert_eq!(track.adjacent_key_time(3.0, true), None);
		assert_eq!(track.adjacent_key_time(0.0, true), Some(1.0));
		assert_eq!(track.key_index_at(2.0), Some(1));

		// Toggling an existing key removes it.
		assert!(!track.toggle_key_at(2.0, "base", &[]));
		assert_eq!(track.key_times(), vec![1.0, 3.0]);
	}

	#[test]
	fn source_text_keys_move_clamped_by_neighbours() {
		let mut track = SourceTextTrack::default();
		track.add_key(1.0, "a", Vec::new());
		track.add_key(2.0, "b", Vec::new());
		track.add_key(3.0, "c", Vec::new());

		assert!(track.move_key(1, 2.5));
		assert_eq!(track.key_times(), vec![1.0, 2.5, 3.0]);
		// Dragging past a neighbour stops just before it; the order (and indices) never change.
		assert!(track.move_key(1, 9.0));
		assert!((track.keys[1].time - (3.0 - KEY_TIME_EPSILON)).abs() < 1e-6);
		assert!(track.move_key(1, 0.0));
		assert!((track.keys[1].time - (1.0 + KEY_TIME_EPSILON)).abs() < 1e-6);
		assert_eq!(texts(&track), vec!["a", "b", "c"]);
		assert!(track.move_key(0, -5.0));
		assert_eq!(track.keys[0].time, 0.0);
		assert!(track.move_key(2, 10.0));
		assert_eq!(track.keys[2].time, 10.0);
		assert!(!track.move_key(3, 1.0));
		assert!(!track.move_key(0, f32::NAN));
	}

	#[test]
	fn animator_channels_read_write_and_toggle() {
		let mut animator = TextAnimator::new(0, "A");
		for channel in AnimatorChannel::ALL {
			assert!(animator.curve(channel).is_some(), "{channel:?}");
			assert!(!channel.label().is_empty());
		}
		assert!(animator.curve(AnimatorChannel::FillColor(4)).is_none());
		assert!(!animator.set_base_value(AnimatorChannel::StrokeColor(9), 1.0));

		// Optional properties stay off until written.
		assert_eq!(animator.base_value(AnimatorChannel::Opacity), None);
		assert!(!animator.toggle_key_at(AnimatorChannel::Opacity, 0.0));
		assert!(animator.set_value_at(AnimatorChannel::Opacity, 0.0, 2.0));
		assert_eq!(animator.properties.opacity, Some(1.0));
		assert!(animator.set_base_value(AnimatorChannel::FillColor(0), 0.25));
		assert_eq!(animator.properties.fill_color, Some([0.25, 1.0, 1.0, 1.0]));
		assert!(animator.set_base_value(AnimatorChannel::StrokeColor(3), 0.5));
		assert_eq!(animator.properties.stroke_color, Some([0.0, 0.0, 0.0, 0.5]));
		assert!(animator.set_base_value(AnimatorChannel::StrokeWidth, -3.0));
		assert_eq!(animator.properties.stroke_width, Some(0.0));

		// Stopwatch on a selector channel.
		assert_eq!(animator.base_value(AnimatorChannel::SelectorEnd), Some(100.0));
		assert!(animator.toggle_key_at(AnimatorChannel::SelectorEnd, 0.0));
		assert!(animator.has_key_at(AnimatorChannel::SelectorEnd, 0.0));
		assert!(animator.set_value_at(AnimatorChannel::SelectorEnd, 1.0, 40.0));
		assert_eq!(animator.selector.end_curve.keys().len(), 2);
		assert!((animator.value_at(AnimatorChannel::SelectorEnd, 1.0).unwrap() - 40.0).abs() < 1e-4);
		assert_eq!(animator.selector.end, 100.0, "animated channels key instead");
		assert_eq!(animator.adjacent_key_time(0.0, true), Some(1.0));
		assert!(!animator.toggle_key_at(AnimatorChannel::SelectorEnd, 0.0));
		// Removing the last key keeps its value as the static value.
		assert!(!animator.toggle_key_at(AnimatorChannel::SelectorEnd, 1.0));
		assert!(!animator.is_animated(AnimatorChannel::SelectorEnd));
		assert_eq!(animator.selector.end, 40.0);

		// Clamped like evaluation.
		animator.properties.opacity_curve.add_key(0.0, 3.0);
		assert_eq!(animator.value_at(AnimatorChannel::Opacity, 0.0), Some(1.0));
		assert!(animator.set_value_at(AnimatorChannel::Opacity, 1.0, -1.0));
		assert_eq!(animator.properties.opacity_curve.key_at(1.0).unwrap().value, 0.0);
	}

	#[test]
	fn source_text_deserialize_sorts_merges_and_drops_non_finite() {
		let json = r#"{"keys":[
			{"time":3.0,"text":"c"},
			{"time":1.0,"text":"a"},
			{"time":1.00005,"text":"a2"},
			{"time":2.0,"text":"b"},
			{"time":2.0,"text":"b2"}
		]}"#;
		let mut track: SourceTextTrack = serde_json::from_str(json).unwrap();
		assert_eq!(texts(&track), vec!["a2", "b2", "c"]);
		assert!(track.keys.windows(2).all(|pair| pair[0].time < pair[1].time));
		// Indices from the sanitized order stay valid while dragging.
		assert!(track.move_key(1, 10.0));
		assert!(track.keys[1].time < track.keys[2].time);
		assert!(track.move_key(1, -10.0));
		assert!(track.keys[0].time < track.keys[1].time);

		let track = SourceTextTrack::sanitized(vec![
			SourceTextKey {
				time: f32::NAN,
				text: "nan".into(),
				spans: Vec::new(),
			},
			SourceTextKey {
				time: f32::INFINITY,
				text: "inf".into(),
				spans: Vec::new(),
			},
			SourceTextKey {
				time: 0.5,
				text: "ok".into(),
				spans: Vec::new(),
			},
		]);
		assert_eq!(texts(&track), vec!["ok"]);
		let empty: SourceTextTrack = serde_json::from_str("{}").unwrap();
		assert!(empty.is_empty());
	}

	#[test]
	fn source_text_move_key_keeps_key_between_crowded_neighbours() {
		let key = |time: f32, text: &str| SourceTextKey {
			time,
			text: text.into(),
			spans: Vec::new(),
		};
		// Neighbours closer than twice the epsilon: the clamp bounds are inverted.
		let mut track = SourceTextTrack {
			keys: vec![
				key(1.0, "a"),
				key(1.0 + KEY_TIME_EPSILON * 0.5, "b"),
				key(1.0 + KEY_TIME_EPSILON, "c"),
			],
		};
		let before = track.keys[1].time;
		assert!(track.move_key(1, 5.0));
		assert_eq!(track.keys[1].time, before);
		assert!(track.move_key(1, -5.0));
		assert_eq!(track.keys[1].time, before);
		assert!(track.keys.windows(2).all(|pair| pair[0].time <= pair[1].time));
	}

	#[test]
	fn source_text_rejects_non_finite_edits() {
		let mut track = SourceTextTrack::default();
		assert_eq!(track.add_key(f32::NAN, "x", Vec::new()), 0);
		assert!(track.is_empty());
		track.add_key(1.0, "a", Vec::new());
		track.shift_times(f32::NAN);
		track.shift_times(f32::INFINITY);
		assert_eq!(track.key_times(), vec![1.0]);
	}
}
