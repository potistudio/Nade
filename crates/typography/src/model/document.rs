//! The complete, serializable description of one text layer.

use serde::{Deserialize, Serialize};

use nade_core::AnimationCurve;

use super::animation::{
	CurveSet, EvaluatedAnimator, SourceTextTrack, TextAnimation, TextAnimator, TextPropertyChannel,
	adjacent_curve_key_time, closest_time, sort_key_times, toggle_curve_key,
};
use super::appearance::{FillStyle, TextAppearance};
use super::font::FontSpec;
use super::paragraph::{ParagraphStyle, TextAlign};
use super::rich_text::{KerningOverride, StyleSpan, normalize_kerning, normalize_spans, style_at};
use super::style::{CharacterStyle, DEFAULT_FONT_SIZE};

/// Text content, styling, layout settings and animation of a text layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextDocument {
	/// Content when the source text track has no keys.
	pub text: String,
	pub default_style: CharacterStyle,
	/// Style overrides over `text` (byte offsets). Later spans win.
	pub spans: Vec<StyleSpan>,
	pub kerning_overrides: Vec<KerningOverride>,
	pub paragraph: ParagraphStyle,
	pub appearance: TextAppearance,
	pub animation: TextAnimation,
	pub source_text: SourceTextTrack,
	/// Evaluated in order; later animators stack on earlier ones.
	pub animators: Vec<TextAnimator>,
}

impl Default for TextDocument {
	fn default() -> Self {
		Self {
			text: "Text".to_string(),
			default_style: CharacterStyle::default(),
			spans: Vec::new(),
			kerning_overrides: Vec::new(),
			paragraph: ParagraphStyle::default(),
			appearance: TextAppearance::default(),
			animation: TextAnimation::default(),
			source_text: SourceTextTrack::default(),
			animators: Vec::new(),
		}
	}
}

impl TextDocument {
	pub fn new(text: impl Into<String>) -> Self {
		Self {
			text: text.into(),
			..Self::default()
		}
	}

	/// Converts the fields of a legacy `TextObject`. `spacing_px` (extra advance in px) becomes
	/// tracking in 1/1000 em at `font_size`. Lines are centered on the layer origin like the
	/// legacy renderer drew them.
	pub fn from_legacy(
		text: impl Into<String>,
		font_path: &str,
		font_size: f32,
		spacing_px: f32,
		fill_color: [f32; 4],
	) -> Self {
		let font_size = if font_size.is_finite() && font_size > 0.0 {
			font_size
		} else {
			DEFAULT_FONT_SIZE
		};
		Self {
			text: text.into(),
			default_style: CharacterStyle {
				font: FontSpec::from_legacy_path(font_path),
				font_size,
				tracking: spacing_px / font_size * 1000.0,
				..CharacterStyle::default()
			},
			paragraph: ParagraphStyle {
				alignment: TextAlign::Center,
				..ParagraphStyle::default()
			},
			appearance: TextAppearance {
				fill: FillStyle::Solid(fill_color),
				..TextAppearance::default()
			},
			..Self::default()
		}
	}

	/// Next free animator id.
	pub fn next_animator_id(&self) -> u32 {
		super::next_free_id(self.animators.iter().map(|animator| animator.id))
	}

	/// Appends an animator with a fresh id and returns that id.
	pub fn add_animator(&mut self, mut animator: TextAnimator) -> u32 {
		let id = self.next_animator_id();
		animator.id = id;
		self.animators.push(animator);
		id
	}

	pub fn animator(&self, id: u32) -> Option<&TextAnimator> {
		self.animators.iter().find(|animator| animator.id == id)
	}

	pub fn animator_mut(&mut self, id: u32) -> Option<&mut TextAnimator> {
		self.animators.iter_mut().find(|animator| animator.id == id)
	}

	/// Snapshot at `time` (composition time, seconds; the same clock the keyframes, source text
	/// keys and animators are timed in): source text, animated styles, clamped spans and the
	/// enabled animators.
	pub fn evaluate(&self, time: f32) -> EvaluatedText {
		let (text, spans) = self.source_text.evaluate_at(time, &self.text, &self.spans);
		let animated = self
			.animation
			.evaluate(time, &self.default_style, &self.paragraph, &self.appearance);
		EvaluatedText {
			time,
			text: text.to_string(),
			default_style: animated.default_style,
			spans: normalize_spans(text, spans),
			kerning_overrides: normalize_kerning(text, &self.kerning_overrides),
			paragraph: animated.paragraph,
			appearance: animated.appearance,
			animators: self
				.animators
				.iter()
				.filter(|animator| animator.enabled)
				.map(|animator| animator.evaluate(time))
				.collect(),
		}
	}

	/// Moves every key (properties, source text, animators) by `delta` seconds.
	pub fn shift_times(&mut self, delta: f32) {
		self.animation.shift_times(delta);
		self.source_text.shift_times(delta);
		for animator in &mut self.animators {
			animator.shift_times(delta);
		}
	}

	/// Sorted, deduplicated key times of every track.
	pub fn key_times(&self) -> Vec<f32> {
		let mut times = self.animation.key_times();
		times.extend(self.source_text.key_times());
		for animator in &self.animators {
			times.extend(animator.key_times());
		}
		sort_key_times(times)
	}

	/// Easy Ease on every curve key at `time` (source text keys always hold). Returns whether
	/// anything changed.
	pub fn easy_ease(&mut self, time: f32) -> bool {
		let mut changed = self.animation.easy_ease(time);
		for animator in &mut self.animators {
			changed |= animator.easy_ease(time);
		}
		changed
	}
}

/// Handle to one key of a [`TextDocument`], taken with [`TextDocument::keys_at`] when a drag
/// starts and valid until the document's structure changes (strokes, variation axes or animators
/// added / removed). Moving keys never invalidates handles: curve keys keep their id and source
/// text keys are clamped between their neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKeyRef {
	/// Key `id` of the `curve`-th curve in visiting order ([`TextDocument::curve_count`]).
	Curve { curve: usize, id: u64 },
	/// Key `index` of [`TextDocument::source_text`].
	SourceText { index: usize },
}

impl CurveSet for TextDocument {
	fn for_each_curve(&self, visit: &mut dyn FnMut(&AnimationCurve)) {
		self.animation.for_each_curve(visit);
		for animator in &self.animators {
			animator.for_each_curve(visit);
		}
	}

	fn for_each_curve_mut(&mut self, visit: &mut dyn FnMut(&mut AnimationCurve)) {
		self.animation.for_each_curve_mut(visit);
		for animator in &mut self.animators {
			animator.for_each_curve_mut(visit);
		}
	}
}

impl TextDocument {
	/// Number of curves (layer properties, then every animator's selector and properties).
	pub fn curve_count(&self) -> usize {
		let mut count = 0;
		self.for_each_curve(&mut |_| count += 1);
		count
	}

	/// Every key sitting at `time` (curve keys and the source text key).
	pub fn keys_at(&self, time: f32) -> Vec<TextKeyRef> {
		let mut keys = Vec::new();
		let mut curve_index = 0;
		self.for_each_curve(&mut |curve| {
			if let Some(key) = curve.key_at(time) {
				keys.push(TextKeyRef::Curve {
					curve: curve_index,
					id: key.id,
				});
			}
			curve_index += 1;
		});
		if let Some(index) = self.source_text.key_index_at(time) {
			keys.push(TextKeyRef::SourceText { index });
		}
		keys
	}

	/// Whether any track has a key at `time`.
	pub fn has_keys_at(&self, time: f32) -> bool {
		!self.keys_at(time).is_empty()
	}

	/// Time of a key, if the handle still points at one.
	pub fn key_time(&self, key: TextKeyRef) -> Option<f32> {
		match key {
			TextKeyRef::Curve { curve, id } => {
				let mut time = None;
				let mut index = 0;
				self.for_each_curve(&mut |candidate| {
					if index == curve {
						time = candidate.key(id).map(|key| key.time);
					}
					index += 1;
				});
				time
			}
			TextKeyRef::SourceText { index } => self.source_text.keys.get(index).map(|key| key.time),
		}
	}

	/// Moves one key to `time`, keeping its value. Keys are clamped between their neighbours
	/// (like [`AnimationCurve::set_key`]), so a handle keeps following the pointer through a whole
	/// drag. Returns whether the key exists.
	pub fn move_key(&mut self, key: TextKeyRef, time: f32) -> bool {
		match key {
			TextKeyRef::Curve { curve, id } => {
				let mut moved = false;
				let mut index = 0;
				self.for_each_curve_mut(&mut |candidate| {
					if index == curve
						&& let Some(value) = candidate.key(id).map(|key| key.value)
					{
						moved = candidate.set_key(id, time, value);
					}
					index += 1;
				});
				moved
			}
			TextKeyRef::SourceText { index } => self.source_text.move_key(index, time),
		}
	}

	/// One-shot move of every key at `origin` to `target`. Returns how many keys moved. For
	/// interactive drags take [`Self::keys_at`] once and call [`Self::move_key`] instead.
	pub fn move_keys_at(&mut self, origin: f32, target: f32) -> usize {
		self.keys_at(origin)
			.into_iter()
			.filter(|key| self.move_key(*key, target))
			.count()
	}

	/// Closest key time of any track strictly before / after (`forward`) `time`.
	pub fn adjacent_key_time(&self, time: f32, forward: bool) -> Option<f32> {
		closest_time(
			adjacent_curve_key_time(self, time, forward),
			self.source_text.adjacent_key_time(time, forward),
			forward,
		)
	}

	/// Stopwatch toggle on the source text: removes the key at `time`, or keys the text shown
	/// there. Returns `true` when a key was added.
	pub fn toggle_source_text_key(&mut self, time: f32) -> bool {
		self.source_text.toggle_key_at(time, &self.text, &self.spans)
	}

	/// Static value of a layer property channel. `None` for a missing stroke or palette override, a gradient fill or
	/// a color component `>= 4`. An unset variation axis reads as `0.0` (as evaluation does).
	pub fn property_base(&self, channel: TextPropertyChannel) -> Option<f32> {
		match channel {
			TextPropertyChannel::FontSize => Some(self.default_style.font_size),
			TextPropertyChannel::Tracking => Some(self.default_style.tracking),
			TextPropertyChannel::LineHeight => Some(self.paragraph.line_height.value()),
			TextPropertyChannel::FillColor(component) => self.appearance.fill.solid_color()?.get(component).copied(),
			TextPropertyChannel::StrokeWidth(id) => Some(self.appearance.stroke(id)?.width),
			TextPropertyChannel::StrokeColor(id, component) => {
				self.appearance.stroke(id)?.color.get(component).copied()
			}
			TextPropertyChannel::Variation(tag) => Some(self.default_style.font.variation(tag).unwrap_or_default()),
			TextPropertyChannel::Palette => Some(self.appearance.color_glyphs.palette),
			TextPropertyChannel::PaletteColor(entry, component) => {
				self.appearance.color_glyphs.override_of(entry)?.get(component).copied()
			}
		}
	}

	/// Sets the static value of a channel. Returns `false` when it has none (see
	/// [`Self::property_base`]).
	pub fn set_property_base(&mut self, channel: TextPropertyChannel, value: f32) -> bool {
		match channel {
			TextPropertyChannel::FontSize => self.default_style.font_size = value.max(0.0),
			TextPropertyChannel::Tracking => self.default_style.tracking = value,
			TextPropertyChannel::LineHeight => {
				self.paragraph.line_height = self.paragraph.line_height.with_value(value);
			}
			TextPropertyChannel::FillColor(component) => match &mut self.appearance.fill {
				FillStyle::Solid(color) if component < 4 => color[component] = value,
				_ => return false,
			},
			TextPropertyChannel::StrokeWidth(id) => match self.appearance.stroke_mut(id) {
				Some(stroke) => stroke.width = value.max(0.0),
				None => return false,
			},
			TextPropertyChannel::StrokeColor(id, component) => match self.appearance.stroke_mut(id) {
				Some(stroke) if component < 4 => stroke.color[component] = value,
				_ => return false,
			},
			TextPropertyChannel::Variation(tag) => self.default_style.font.set_variation(tag, value),
			TextPropertyChannel::Palette => self.appearance.color_glyphs.palette = value.max(0.0),
			TextPropertyChannel::PaletteColor(entry, component) => {
				match self.appearance.color_glyphs.override_mut(entry) {
					Some(color) if component < 4 => color[component] = value,
					_ => return false,
				}
			}
		}
		true
	}

	/// Channel value at `time` (keys over the static value, clamped like evaluation).
	pub fn property_at(&self, channel: TextPropertyChannel, time: f32) -> Option<f32> {
		let base = self.property_base(channel)?;
		let value = self
			.animation
			.curve(channel)
			.map_or(base, |curve| curve.evaluate(base, time));
		Some(match channel {
			TextPropertyChannel::FontSize | TextPropertyChannel::StrokeWidth(_) | TextPropertyChannel::Palette => {
				value.max(0.0)
			}
			_ => value,
		})
	}

	/// Animated channels get a key at `time`, static ones a new static value. Returns `false`
	/// when the channel has no value (see [`Self::property_base`]).
	pub fn set_property_at(&mut self, channel: TextPropertyChannel, time: f32, value: f32) -> bool {
		if self.property_base(channel).is_none() {
			return false;
		}
		if self.animation.is_animated(channel)
			&& let Some(curve) = self.animation.curve_mut(channel)
		{
			curve.add_key(time, value);
			return true;
		}
		self.set_property_base(channel, value)
	}

	/// Stopwatch toggle: removes the key at `time` (the last key leaves its value as the static
	/// value), or keys the current value. Returns `true` when a key was added.
	pub fn toggle_property_key(&mut self, channel: TextPropertyChannel, time: f32) -> bool {
		let Some(value) = self.property_at(channel, time) else {
			return false;
		};
		let Some(curve) = self.animation.curve_mut(channel) else {
			return false;
		};
		let added = toggle_curve_key(curve, time, value);
		if !added && curve.is_empty() {
			self.set_property_base(channel, value);
		}
		added
	}

	pub fn has_property_key_at(&self, channel: TextPropertyChannel, time: f32) -> bool {
		self.animation.has_key_at(channel, time)
	}
}

/// A [`TextDocument`] frozen at one time, ready for deterministic layout and rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedText {
	pub time: f32,
	pub text: String,
	pub default_style: CharacterStyle,
	/// Clamped to `text` and snapped to char boundaries.
	pub spans: Vec<StyleSpan>,
	/// Only offsets on char boundaries inside `text`, merged and sorted.
	pub kerning_overrides: Vec<KerningOverride>,
	pub paragraph: ParagraphStyle,
	pub appearance: TextAppearance,
	/// Enabled animators only, in stacking order.
	pub animators: Vec<EvaluatedAnimator>,
}

impl EvaluatedText {
	/// Effective style of the character starting at `byte_offset`.
	pub fn style_at(&self, byte_offset: usize) -> CharacterStyle {
		style_at(&self.default_style, &self.spans, byte_offset)
	}

	/// Fill color of the character at `byte_offset` at gradient position `t`.
	pub fn fill_color_at(&self, byte_offset: usize, t: f32) -> [f32; 4] {
		self.style_at(byte_offset)
			.fill_color
			.unwrap_or_else(|| self.appearance.fill.sample(t))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::animation::{SourceTextKey, TextAnimator};
	use crate::model::appearance::TextStroke;
	use crate::model::font::{FontTag, FontVariationAxisValue};
	use crate::model::paragraph::{BoxMode, LineHeightMode, OverflowMode, WritingMode};
	use crate::model::style::CharacterStylePatch;
	use nade_core::{AnimationCurve, Interpolation};

	fn linear(points: &[(f32, f32)]) -> AnimationCurve {
		let mut curve = AnimationCurve::default();
		for &(time, value) in points {
			let id = curve.add_key(time, value);
			curve.set_interpolation(id, Interpolation::Linear);
		}
		curve
	}

	fn rich_document() -> TextDocument {
		let mut document = TextDocument::new("Hello 世界");
		document.default_style.font.variations = vec![FontVariationAxisValue::new(FontTag::WEIGHT, 450.0)];
		document.spans.push(StyleSpan::new(
			0,
			5,
			CharacterStylePatch {
				font_weight: Some(700),
				fill_color: Some([1.0, 0.0, 0.0, 1.0]),
				..CharacterStylePatch::default()
			},
		));
		document.kerning_overrides.push(KerningOverride::new(1, -20.0));
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.box_mode = BoxMode::Area {
			width: 400.0,
			height: 300.0,
			overflow: OverflowMode::Clip,
		};
		document.paragraph.line_height = LineHeightMode::Fixed(60.0);
		document.appearance.add_stroke(TextStroke::default());
		document.animation.font_size = linear(&[(0.0, 24.0), (1.0, 48.0)]);
		document.source_text.add_key(2.0, "Bye", Vec::new());
		let mut animator = TextAnimator::new(0, "Fade in");
		animator.properties.opacity = Some(0.0);
		animator.selector.offset_curve = linear(&[(0.0, 0.0), (1.0, 100.0)]);
		document.add_animator(animator);
		document
	}

	#[test]
	fn palette_and_overrides_are_keyframed() {
		let mut document = TextDocument::new("A");
		let color = TextPropertyChannel::palette_color(3);
		assert!(!document.toggle_property_key(color[0], 0.0), "no override to key yet");
		document.appearance.color_glyphs.set_override(3, [0.0, 0.0, 0.0, 1.0]);
		assert!(document.toggle_property_key(color[0], 0.0));
		assert!(document.set_property_at(color[0], 1.0, 1.0));
		assert!(document.toggle_property_key(TextPropertyChannel::Palette, 0.0));
		assert!(document.set_property_at(TextPropertyChannel::Palette, 1.0, 1.0));

		let end = document.evaluate(1.0).appearance.color_glyphs;
		assert_eq!((end.palette, end.override_of(3)), (1.0, Some([1.0, 0.0, 0.0, 1.0])));
		let middle = document.evaluate(0.5).appearance.color_glyphs;
		assert!(middle.palette > 0.0 && middle.palette < 1.0);
		let red = middle.override_of(3).unwrap()[0];
		assert!(red > 0.0 && red < 1.0);

		let json = serde_json::to_string(&document).unwrap();
		assert_eq!(serde_json::from_str::<TextDocument>(&json).unwrap(), document);
		document.animation.remove_palette_override(3);
		assert!(!document.animation.is_animated(color[0]));
	}

	#[test]
	fn default_document_matches_legacy_defaults() {
		let document = TextDocument::default();
		assert_eq!(document.text, "Text");
		assert_eq!(document.default_style.font.family, "Rubik");
		assert_eq!(document.default_style.font.weight, 400);
		assert_eq!(document.default_style.font_size, 48.0);
		assert_eq!(document.appearance.fill, FillStyle::Solid([1.0, 1.0, 1.0, 1.0]));
		assert!(document.key_times().is_empty());
	}

	#[test]
	fn json_round_trip_preserves_everything() {
		let document = rich_document();
		let json = serde_json::to_string_pretty(&document).unwrap();
		let restored: TextDocument = serde_json::from_str(&json).unwrap();
		assert_eq!(restored, document);
	}

	#[test]
	fn missing_fields_fall_back_to_defaults() {
		let document: TextDocument =
			serde_json::from_str(r#"{"text":"Hi","default_style":{"font_size":12.0}}"#).unwrap();
		assert_eq!(document.text, "Hi");
		assert_eq!(document.default_style.font_size, 12.0);
		assert_eq!(document.default_style.font.family, "Rubik");
		assert_eq!(document.paragraph, ParagraphStyle::default());
	}

	#[test]
	fn legacy_conversion_turns_spacing_into_tracking() {
		let document = TextDocument::from_legacy(
			"Old",
			"assets/fonts/Rubik/Rubik_regular.ttf",
			40.0,
			2.0,
			[0.5, 0.25, 1.0, 1.0],
		);
		assert_eq!(document.text, "Old");
		assert_eq!(document.default_style.font.family, "Rubik");
		assert_eq!(document.default_style.font.custom_path, None);
		assert_eq!(document.default_style.font_size, 40.0);
		assert!((document.default_style.tracking - 50.0).abs() < 1e-4);
		assert!((document.default_style.tracking_px() - 2.0).abs() < 1e-4);
		assert_eq!(document.appearance.fill, FillStyle::Solid([0.5, 0.25, 1.0, 1.0]));
		assert_eq!(document.paragraph.alignment, TextAlign::Center);

		let degenerate = TextDocument::from_legacy("x", "", 0.0, 4.8, [1.0; 4]);
		assert_eq!(degenerate.default_style.font_size, DEFAULT_FONT_SIZE);
		assert!((degenerate.default_style.tracking - 100.0).abs() < 1e-3);
	}

	#[test]
	fn evaluation_applies_animation_and_source_text() {
		let document = rich_document();

		let early = document.evaluate(0.5);
		assert_eq!(early.text, "Hello 世界");
		assert!((early.default_style.font_size - 36.0).abs() < 1e-3);
		assert_eq!(early.spans.len(), 1);
		assert_eq!(early.style_at(0).font.weight, 700);
		assert_eq!(early.style_at(6).font.weight, 400);
		assert_eq!(early.fill_color_at(0, 0.0), [1.0, 0.0, 0.0, 1.0]);
		assert_eq!(early.fill_color_at(6, 0.0), [1.0, 1.0, 1.0, 1.0]);
		assert_eq!(early.kerning_overrides, vec![KerningOverride::new(1, -20.0)]);
		assert_eq!(early.animators.len(), 1);
		assert!((early.animators[0].selector.offset - 50.0).abs() < 1e-3);

		// After the source text key the spans/kerning are clamped to the shorter text.
		let late = document.evaluate(2.5);
		assert_eq!(late.text, "Bye");
		assert!(late.spans.is_empty());
		assert_eq!(late.kerning_overrides, vec![KerningOverride::new(1, -20.0)]);
	}

	#[test]
	fn disabled_animators_are_skipped() {
		let mut document = rich_document();
		let id = document.animators[0].id;
		document.animator_mut(id).unwrap().enabled = false;
		assert!(document.evaluate(0.0).animators.is_empty());
		assert_eq!(document.add_animator(TextAnimator::default()), id + 1);
		assert!(document.animator(id + 1).is_some());
	}

	#[test]
	fn time_operations_cover_every_track() {
		let mut document = rich_document();
		assert_eq!(document.key_times(), vec![0.0, 1.0, 2.0]);
		document.shift_times(1.0);
		assert_eq!(document.key_times(), vec![1.0, 2.0, 3.0]);
		assert_eq!(
			document.source_text.keys,
			vec![SourceTextKey {
				time: 3.0,
				text: "Bye".into(),
				spans: Vec::new(),
			}]
		);
		assert!(document.easy_ease(2.0));
		assert_eq!(
			document.animation.font_size.key_at(2.0).unwrap().interpolation,
			Interpolation::Bezier
		);
		assert_eq!(
			document.animators[0]
				.selector
				.offset_curve
				.key_at(2.0)
				.unwrap()
				.interpolation,
			Interpolation::Bezier
		);
		assert!(!document.easy_ease(3.0));
	}

	#[test]
	fn keys_at_cover_properties_source_text_and_animators() {
		let mut document = rich_document();
		// rich_document: font size keys 0 / 1, source text key 2, animator offset keys 0 / 1.
		let at_one = document.keys_at(1.0);
		assert_eq!(at_one.len(), 2);
		assert!(at_one.iter().all(|key| matches!(key, TextKeyRef::Curve { .. })));
		assert_eq!(document.keys_at(2.0), vec![TextKeyRef::SourceText { index: 0 }]);
		assert!(document.has_keys_at(0.0));
		assert!(!document.has_keys_at(0.5));
		assert!(document.curve_count() > 20);
		for key in &at_one {
			assert_eq!(document.key_time(*key), Some(1.0));
		}

		// Drag the keys at 1.0 with pinned handles: past the source text key and back.
		for time in [1.5, 4.0, 1.25] {
			for key in &at_one {
				assert!(document.move_key(*key, time));
			}
		}
		assert_eq!(document.key_times(), vec![0.0, 1.25, 2.0]);
		assert!((document.animation.font_size.evaluate(0.0, 1.25) - 48.0).abs() < 1e-4);
		assert!((document.animators[0].selector.offset_curve.evaluate(0.0, 1.25) - 100.0).abs() < 1e-4);

		// Source text keys move too.
		let source = TextKeyRef::SourceText { index: 0 };
		assert!(document.move_key(source, 3.0));
		assert_eq!(document.key_time(source), Some(3.0));
		assert_eq!(document.evaluate(2.5).text, "Hello 世界");
		assert_eq!(document.evaluate(3.0).text, "Bye");
		assert!(!document.move_key(TextKeyRef::SourceText { index: 4 }, 1.0));
		assert!(!document.move_key(TextKeyRef::Curve { curve: 0, id: 99 }, 1.0));
		assert_eq!(document.key_time(TextKeyRef::Curve { curve: 9999, id: 0 }), None);
	}

	#[test]
	fn move_keys_at_moves_every_track_once() {
		let mut document = rich_document();
		document.source_text.add_key(1.0, "One", Vec::new());
		assert_eq!(document.move_keys_at(1.0, 1.5), 3);
		assert_eq!(document.key_times(), vec![0.0, 1.5, 2.0]);
		assert_eq!(document.source_text.key_at(1.5).unwrap().text, "One");
		assert_eq!(document.move_keys_at(7.0, 8.0), 0);
	}

	#[test]
	fn adjacent_key_time_spans_every_track() {
		let mut document = rich_document();
		document.animators[0].properties.rotation_curve.add_key(0.4, 10.0);
		assert_eq!(document.adjacent_key_time(0.0, true), Some(0.4));
		assert_eq!(document.adjacent_key_time(1.0, true), Some(2.0));
		assert_eq!(document.adjacent_key_time(2.0, true), None);
		assert_eq!(document.adjacent_key_time(2.0, false), Some(1.0));
		assert_eq!(document.adjacent_key_time(0.0, false), None);
	}

	#[test]
	fn property_channels_toggle_and_key() {
		let mut document = TextDocument::new("Hi");
		let stroke = document.appearance.add_stroke(TextStroke::default());
		let channel = TextPropertyChannel::FontSize;
		assert_eq!(document.property_at(channel, 0.0), Some(48.0));

		// Static edits change the base value.
		assert!(document.set_property_at(channel, 0.0, 30.0));
		assert_eq!(document.default_style.font_size, 30.0);
		assert!(!document.has_property_key_at(channel, 0.0));

		// Stopwatch on: later edits key.
		assert!(document.toggle_property_key(channel, 0.0));
		assert!(document.set_property_at(channel, 1.0, 60.0));
		assert_eq!(document.animation.font_size.keys().len(), 2);
		assert_eq!(document.property_at(channel, 1.0), Some(60.0));
		assert_eq!(document.default_style.font_size, 30.0);
		assert!(document.has_property_key_at(channel, 1.0));
		assert!(!document.toggle_property_key(channel, 0.0));
		assert!(!document.toggle_property_key(channel, 1.0));
		assert!(document.animation.font_size.is_empty());
		assert_eq!(document.default_style.font_size, 60.0, "last key value stays");

		// Stroke, fill, line height and variation channels.
		assert!(document.toggle_property_key(TextPropertyChannel::StrokeWidth(stroke), 0.5));
		assert_eq!(document.animation.stroke_widths.len(), 1);
		assert!(document.set_property_at(TextPropertyChannel::StrokeColor(stroke, 0), 0.0, 0.5));
		assert_eq!(document.appearance.stroke(stroke).unwrap().color[0], 0.5);
		assert!(!document.set_property_at(TextPropertyChannel::StrokeWidth(stroke + 1), 0.0, 1.0));
		assert!(document.set_property_base(TextPropertyChannel::LineHeight, 1.5));
		assert_eq!(document.paragraph.line_height.value(), 1.5);
		assert!(document.set_property_at(TextPropertyChannel::Variation(FontTag::WEIGHT), 0.0, 650.0));
		assert_eq!(document.default_style.font.variation(FontTag::WEIGHT), Some(650.0));
		assert!(document.toggle_property_key(TextPropertyChannel::FillColor(1), 2.0));
		assert_eq!(document.property_at(TextPropertyChannel::FillColor(1), 2.0), Some(1.0));
		assert!(!document.set_property_base(TextPropertyChannel::FillColor(4), 0.0));

		// Gradient fills have no color channel.
		document.appearance.fill = FillStyle::LinearGradient {
			angle_deg: 0.0,
			stops: Vec::new(),
			scope: crate::model::appearance::GradientScope::Block,
		};
		assert_eq!(document.property_base(TextPropertyChannel::FillColor(0)), None);
		assert!(!document.toggle_property_key(TextPropertyChannel::FillColor(0), 0.0));
		assert!(!document.set_property_at(TextPropertyChannel::FillColor(0), 0.0, 1.0));
	}

	#[test]
	fn source_text_stopwatch_keys_the_document_text() {
		let mut document = TextDocument::new("Static");
		assert!(document.toggle_source_text_key(1.0));
		assert_eq!(document.source_text.key_at(1.0).unwrap().text, "Static");
		assert!(document.has_keys_at(1.0));
		assert!(!document.toggle_source_text_key(1.0));
		assert!(document.source_text.is_empty());
	}

	#[test]
	fn animator_ids_stay_unique() {
		let mut document = TextDocument::new("x");
		let first = document.add_animator(TextAnimator::new(5, "A"));
		let second = document.add_animator(TextAnimator::new(5, "B"));
		assert_ne!(first, second);
		document.animators.retain(|animator| animator.id != first);
		let third = document.add_animator(TextAnimator::default());
		assert!(third != second);
	}

	#[test]
	fn animator_ids_do_not_overflow() {
		let mut document = TextDocument::new("A");
		let mut animator = TextAnimator::new(0, "A");
		animator.id = u32::MAX;
		document.animators.push(animator);
		assert_eq!(document.next_animator_id(), 0);
		let id = document.add_animator(TextAnimator::new(0, "B"));
		assert_eq!(id, 0);
		assert_eq!(document.next_animator_id(), 1);
	}
}
