//! Serializable typography model: what a text layer *is*, independent of fonts on disk.

pub mod animation;
pub mod appearance;
pub mod document;
pub mod font;
pub mod paragraph;
pub mod preset;
pub mod rich_text;
pub mod style;

pub use animation::{
	AnchorGrouping, AnimatedStyles, AnimatorProperties, EvaluatedAnimator, EvaluatedAnimatorProperties,
	EvaluatedRangeSelector, KEY_TIME_EPSILON, RangeSelector, RangeShape, RangeUnit, SourceTextKey, SourceTextTrack,
	TextAnimation, TextAnimator,
};
pub use appearance::{
	BLACK, BackgroundScope, FillStyle, GradientScope, GradientStop, PaintOrder, StrokeJoin, StrokePosition,
	TextAppearance, TextBackground, TextStroke, WHITE, sample_stops,
};
pub use document::{EvaluatedText, TextDocument};
pub use font::{
	DEFAULT_FONT_FAMILY, DEFAULT_FONT_WEIGHT, FontSpec, FontTag, FontVariationAxisValue, MAX_FONT_WEIGHT,
	MIN_FONT_WEIGHT, OpenTypeFeatures, font_family_from_legacy_path, is_bundled_font_path,
};
pub use paragraph::{
	BlockAlign, BoxMode, LineBreakMode, LineHeightMode, OverflowMode, ParagraphStyle, TextAlign, WritingMode,
};
pub use preset::{ParagraphStyleSubset, TextStylePreset};
pub use rich_text::{
	KerningOverride, StyleSpan, kerning_at, normalize_kerning, normalize_spans, style_at, style_boundaries,
};
pub use style::{
	CharacterStyle, CharacterStylePatch, DEFAULT_FONT_SIZE, TextDecoration, TextOrientation, TextTransform,
};
