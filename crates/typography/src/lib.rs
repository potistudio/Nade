//! # Typography
//!
//! Text layer model (rich text, paragraph layout settings, appearance, animation) and the font
//! catalog used to resolve it. [`layout_text`] shapes and positions an [`EvaluatedText`]
//! ([`shaper`] + [`layout`]); [`rasterizer`] turns the resulting [`TextLayout`] into coverage
//! masks and composites whole text layers (background, strokes, fill, decorations) offscreen.
//! [`interactive`] adds hit testing, carets, selection rects and cursor movement on a
//! [`TextLayout`]; [`TextDocument`] has the matching grapheme-safe rich text editing API.
//! [`animator`] evaluates per-character [`TextAnimator`]s on a [`TextLayout`] into per-glyph
//! transforms, opacity and color blends. [`preset`](model::preset) holds the built-in looks and
//! their JSON library; [`srt`] parses `.srt` subtitles into cues, clips or a source text track.
//! [`cache`] holds the bounded [`TextLayoutCache`] and [`GlyphMaskCache`] that keep real-time
//! playback from re-shaping and re-rasterizing unchanged text.

pub mod animator;
pub mod cache;
pub mod font_catalog;
pub mod interactive;
pub mod layout;
pub mod model;
pub mod rasterizer;
pub mod shaper;
pub mod srt;

pub use animator::{
	ColorBlend, GlyphEvalTransform, MAX_SKEW_DEG, TargetBlend, TextAnimatorPreset, WidthBlend, animate_layout,
	evaluate_animators, evaluate_cluster_animators,
};
pub use cache::{
	CacheStats, DEFAULT_GLYPH_MASK_BYTES, DEFAULT_GLYPH_MASK_ENTRIES, DEFAULT_LAYOUT_CACHE_BYTES,
	DEFAULT_LAYOUT_CACHE_ENTRIES, GlyphMaskCache, LayoutCacheKey, MAX_CACHED_MASK_BYTES, TextLayoutCache,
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
pub use rasterizer::{
	GlyphMask, MaskStyle, TextLayer, composite_mask, glyph_outline, rasterize_glyph_mask, rasterize_text_to_rgba,
	render_text_layer, render_text_layer_cached,
};
pub use srt::{SubtitleClip, SubtitleCue, cues_to_clips, cues_to_source_text_document, is_valid_cue, parse_srt};
