//! # Text render
//!
//! The renderer side of text: turns a [`TextLayout`](nade_typography::TextLayout) and its
//! [`EvaluatedText`](nade_typography::EvaluatedText) into pixels. [`rasterizer`] decodes glyph
//! outlines into coverage masks (Coverage), tints them with the fill / stroke styles (Paint) and
//! composites whole text layers offscreen (background, strokes, fill, decorations). The private
//! `color` module draws the glyphs of color fonts (`COLR`, `SVG `, `sbix`, `CBDT`). [`cache`]
//! holds the bounded [`GlyphMaskCache`] that keeps real-time playback from re-rasterizing
//! unchanged glyphs.
//!
//! `nade_typography` stops at layout and paint description; effects and the final compositing
//! are the caller's (`nade_renderer`). See `docs/architecture/text-rendering.md`.

pub mod cache;
mod color;
pub mod rasterizer;

pub use cache::{DEFAULT_GLYPH_MASK_BYTES, DEFAULT_GLYPH_MASK_ENTRIES, GlyphMaskCache, MAX_CACHED_MASK_BYTES};
pub use rasterizer::{
	GlyphMask, MaskStyle, TextLayer, composite_mask, glyph_outline, rasterize_glyph_mask, rasterize_text_to_rgba,
	render_text_coverage, render_text_layer, render_text_layer_cached,
};
