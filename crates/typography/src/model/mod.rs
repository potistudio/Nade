//! Serializable typography model: what a text layer *is*, independent of fonts on disk.

pub mod animation;
pub mod appearance;
pub mod document;
pub mod editing;
pub mod font;
pub mod paragraph;
pub mod preset;
pub mod rich_text;
pub mod style;

/// One past the largest id in `ids`, or the lowest unused id once that would overflow `u32`.
pub(crate) fn next_free_id(ids: impl Iterator<Item = u32> + Clone) -> u32 {
	match ids.clone().max() {
		None => 0,
		Some(max) => max.checked_add(1).unwrap_or_else(|| {
			let used: std::collections::HashSet<u32> = ids.collect();
			(0..u32::MAX).find(|id| !used.contains(id)).unwrap_or(u32::MAX)
		}),
	}
}

pub use animation::{
	AnchorGrouping, AnimatedStyles, AnimatorChannel, AnimatorProperties, EvaluatedAnimator,
	EvaluatedAnimatorProperties, EvaluatedRangeSelector, KEY_TIME_EPSILON, RangeSelector, RangeShape, RangeUnit,
	SourceTextKey, SourceTextTrack, TextAnimation, TextAnimator, TextPropertyChannel,
};
pub use appearance::{
	BLACK, BackgroundScope, FillStyle, GradientScope, GradientStop, PaintOrder, StrokeJoin, StrokePosition,
	TextAppearance, TextBackground, TextStroke, WHITE, sample_stops,
};
pub use document::{EvaluatedText, TextDocument, TextKeyRef};
pub use editing::KERNING_EPSILON;
pub use font::{
	DEFAULT_FONT_FAMILY, DEFAULT_FONT_WEIGHT, FontSpec, FontTag, FontVariationAxisValue, MAX_FONT_WEIGHT,
	MIN_FONT_WEIGHT, OpenTypeFeatures, font_family_from_legacy_path, is_bundled_font_path,
};
pub use paragraph::{
	BlockAlign, BoxMode, LineBreakMode, LineHeightMode, OverflowMode, ParagraphStyle, TextAlign, WritingMode,
};
pub use preset::{
	CLEAN_SUBTITLE_PRESET, MINIMAL_TITLE_PRESET, ParagraphStyleSubset, TextStylePreset, VARIETY_DOUBLE_STROKE_PRESET,
	VERTICAL_CINEMA_PRESET, builtin_preset, builtin_presets, clean_subtitle_preset, load_presets_from_dir,
	minimal_title_preset, preset_filename, variety_double_stroke_preset, vertical_cinema_preset,
};
pub use rich_text::{
	KerningOverride, StyleSpan, ceil_grapheme_boundary, coalesce_spans, flatten_spans, floor_grapheme_boundary,
	is_grapheme_boundary, kerning_at, next_grapheme_boundary, next_word_boundary, normalize_kerning, normalize_spans,
	prev_grapheme_boundary, prev_word_boundary, snap_char_boundary, style_at, style_boundaries,
};
pub use style::{
	CharacterStyle, CharacterStylePatch, DEFAULT_FONT_SIZE, TextDecoration, TextEffectScope, TextOrientation,
	TextTransform,
};
