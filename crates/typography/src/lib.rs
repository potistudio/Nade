//! # Typography
//!
//! Text layer model (rich text, paragraph layout settings, appearance, animation) and the font
//! catalog used to resolve it. [`layout_text`] shapes and positions an [`EvaluatedText`]
//! ([`shaper`] + [`layout`]); [`rasterizer`] turns the resulting [`TextLayout`] into coverage
//! masks and composites whole text layers (background, strokes, fill, decorations) offscreen.

pub mod font_catalog;
pub mod layout;
pub mod model;
pub mod rasterizer;
pub mod shaper;

pub use font_catalog::{
	FontBytes, FontCatalog, FontKey, FontVariantInfo, ResolvedFont, ResolvedFontData, VariableAxisInfo,
};
pub use layout::{
	GlyphOrientation, LaidOutCluster, LaidOutGlyph, LaidOutLine, MIN_SHRINK_SCALE, Rect, TextLayout, glyph_ink_bounds,
	layout_text,
};
pub use model::*;
pub use rasterizer::{
	GlyphMask, MaskStyle, TextLayer, composite_mask, glyph_outline, rasterize_glyph_mask, rasterize_text_to_rgba,
	render_text_layer,
};
