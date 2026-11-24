//! The complete, serializable description of one text layer.

use serde::{Deserialize, Serialize};

use super::animation::{EvaluatedAnimator, SourceTextTrack, TextAnimation, TextAnimator, sort_key_times};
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
		self.animators.iter().map(|animator| animator.id + 1).max().unwrap_or(0)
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

	/// Snapshot at `time` (seconds, layer local): source text, animated styles, clamped spans
	/// and the enabled animators.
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
}
