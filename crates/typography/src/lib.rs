//! # Typography
//!
//! Text layer model (rich text, paragraph layout settings, appearance, animation) and the font
//! catalog used to resolve it. [`layout_text`] shapes and positions an [`EvaluatedText`]
//! ([`shaper`] + [`layout`]); rasterizing the resulting [`TextLayout`] (coverage masks, fill /
//! stroke paint, whole text layers) is the text renderer's job (`nade_text_render`).
//! [`paint`] describes what the renderer draws as a [`TextPaintList`] of [`PaintNode`]s
//! (coverage + paint + effects). [`interactive`] adds hit testing, carets, selection rects and
//! cursor movement on a [`TextLayout`]; [`TextDocument`] has the matching grapheme-safe rich
//! text editing API.
//! [`animator`] evaluates per-character [`TextAnimator`]s on a [`TextLayout`] into per-glyph
//! transforms, opacity and color blends. [`preset`](model::preset) holds the built-in looks and
//! their JSON library; [`srt`] parses `.srt` subtitles into cues, clips or a source text track.
//! [`cache`] holds the bounded [`TextLayoutCache`] that keeps real-time playback from re-shaping
//! unchanged text, on the generic [`lru`] the renderer's glyph mask cache shares.

pub mod animator;
pub mod cache;
pub mod font_catalog;
pub mod interactive;
pub mod layout;
pub mod lru;
pub mod model;
pub mod paint;
pub mod shaper;
pub mod srt;

pub use animator::{
	ColorBlend, GlyphEvalTransform, MAX_SKEW_DEG, TargetBlend, TextAnimatorPreset, WidthBlend, animate_layout,
	evaluate_animators, evaluate_cluster_animators,
};
pub use cache::{
	CacheStats, DEFAULT_LAYOUT_CACHE_BYTES, DEFAULT_LAYOUT_CACHE_ENTRIES, LayoutCacheKey, TextLayoutCache,
};
pub use font_catalog::{
	FontBytes, FontCatalog, FontKey, FontVariantInfo, ResolvedFont, ResolvedFontData, VariableAxisInfo,
};
pub use interactive::{Caret, CaretAffinity, CursorMove, EMPTY_LINE_SELECTION_RATIO};
pub use layout::{
	GlyphOrientation, LaidOutCluster, LaidOutGlyph, LaidOutLine, MIN_SHRINK_SCALE, Rect, TextLayout, glyph_ink_bounds,
	layout_text,
};
pub use model::*;
pub use paint::{ClusterSelection, PaintNode, TextCoverage, TextPaintList};
pub use srt::{SubtitleClip, SubtitleCue, cues_to_clips, cues_to_source_text_document, is_valid_cue, parse_srt};
