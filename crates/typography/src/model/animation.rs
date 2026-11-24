//! Keyframed text properties, source text keys and per-character animators.

use nade_core::AnimationCurve;
use serde::{Deserialize, Serialize};

use super::appearance::{FillStyle, TextAppearance};
use super::font::FontTag;
use super::paragraph::ParagraphStyle;
use super::rich_text::StyleSpan;
use super::style::CharacterStyle;

/// Two key times closer than this are the same key (matches `nade_core::AnimationCurve`).
pub const KEY_TIME_EPSILON: f32 = 0.0001;

// =============================================================================
// Curve plumbing
// =============================================================================

/// Visits every animation curve of a model value.
trait CurveSet {
	fn for_each_curve(&self, visit: &mut dyn FnMut(&AnimationCurve));
	fn for_each_curve_mut(&mut self, visit: &mut dyn FnMut(&mut AnimationCurve));
}

fn shift_curve_times(set: &mut impl CurveSet, delta: f32) {
	set.for_each_curve_mut(&mut |curve| curve.shift_times(delta));
}

fn collect_key_times(set: &impl CurveSet, times: &mut Vec<f32>) {
	set.for_each_curve(&mut |curve| times.extend(curve.keys().iter().map(|key| key.time)));
}

fn easy_ease_curves(set: &mut impl CurveSet, time: f32) -> bool {
	let mut changed = false;
	set.for_each_curve_mut(&mut |curve| {
		if let Some(id) = curve.key_at(time).map(|key| key.id) {
			changed |= curve.easy_ease(id);
		}
	});
	changed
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
}

/// Styles with [`TextAnimation`] applied at one time.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimatedStyles {
	pub default_style: CharacterStyle,
	pub paragraph: ParagraphStyle,
	pub appearance: TextAppearance,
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

	/// Drops the tracks of a deleted stroke.
	pub fn remove_stroke(&mut self, id: u32) {
		self.stroke_widths.retain(|(stroke, _)| *stroke != id);
		self.stroke_colors.retain(|(stroke, _)| *stroke != id);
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
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceTextTrack {
	/// Sorted by time.
	pub keys: Vec<SourceTextKey>,
}

impl SourceTextTrack {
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
	pub fn add_key(&mut self, time: f32, text: impl Into<String>, spans: Vec<StyleSpan>) -> usize {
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
		for key in &mut self.keys {
			key.time += delta;
		}
	}

	pub fn key_times(&self) -> Vec<f32> {
		sort_key_times(self.keys.iter().map(|key| key.time).collect())
	}

	fn key_index_at(&self, time: f32) -> Option<usize> {
		self.keys
			.iter()
			.position(|key| (key.time - time).abs() <= KEY_TIME_EPSILON)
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
	use crate::model::appearance::{BLACK, TextStroke};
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
}
