//! Bounded, thread-safe LRU of decoded glyph outlines and rasterized coverage masks: tier 3 of
//! the text cache architecture (tier 1 is the `FontCatalog`, tier 2 the `TextLayoutCache`).
//!
//! [`GlyphMaskCache`] keeps outlines and masks keyed by the face, glyph, baked outline size,
//! residual linear transform, variations, shape (fill / stroke / faux bold) and 1/4 px sub-pixel
//! phase. A layer that only translates (playback of a moving title, panning) reuses its masks
//! frame after frame.
//!
//! Color glyphs keep their font data (size and color independent), their SVG documents and their
//! drawn RGBA pictures in LRUs of their own, next to the masks.
//!
//! Every key compares floats by canonical bit patterns ([`canonical_bits`]), so `Eq` and `Hash`
//! are exact: a hit is always for bit-identical inputs, and cached rendering is bit-identical to
//! uncached rendering.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use nade_typography::lru::{CacheStats, Lru, canonical_bits, lock};
use nade_typography::{FontBytes, FontKey, FontTag, LaidOutGlyph, StrokeJoin};

use crate::color::svg::SvgDocument;
use crate::color::{ColorInfo, ColorPicture, ColorSource, EntryColors};
use crate::rasterizer::{GlyphMask, GlyphOutline};

/// Default [`GlyphMaskCache`] capacity, in masks (and, separately, in outlines).
pub const DEFAULT_GLYPH_MASK_ENTRIES: usize = 2048;
/// Default [`GlyphMaskCache`] byte budget of the masks (outlines get a quarter of it on top).
pub const DEFAULT_GLYPH_MASK_BYTES: usize = 32 << 20;
/// Largest single mask kept in a [`GlyphMaskCache`] (about 512 × 512 px). Bigger glyphs (huge
/// zoom, giant titles) are rasterized directly, clipped to the visible area, and never cached.
pub const MAX_CACHED_MASK_BYTES: usize = 256 << 10;
/// Entry limit of the color glyph data and SVG documents (each).
const COLOR_SOURCE_ENTRIES: usize = 512;
/// Entry limit of what is known about color glyphs without their data.
const COLOR_INFO_ENTRIES: usize = 8192;

/// One face: its catalog key plus the exact font bytes (compared by address). The key keeps the
/// bytes alive, so the address can never be reused by another font while the entry exists, and
/// faces of different catalogs (whose database ids may collide) never mix.
#[derive(Clone)]
pub(crate) struct FaceKey {
	key: FontKey,
	bytes: FontBytes,
	face_index: u32,
}

impl FaceKey {
	fn address(&self) -> usize {
		self.bytes.address()
	}
}

impl FaceKey {
	fn of(glyph: &LaidOutGlyph) -> Self {
		Self {
			key: glyph.font_key.clone(),
			bytes: glyph.font_bytes.clone(),
			face_index: glyph.face_index,
		}
	}
}

impl PartialEq for FaceKey {
	fn eq(&self, other: &Self) -> bool {
		self.address() == other.address() && self.face_index == other.face_index && self.key == other.key
	}
}

impl Eq for FaceKey {}

impl Hash for FaceKey {
	fn hash<H: Hasher>(&self, state: &mut H) {
		self.address().hash(state);
		self.face_index.hash(state);
		self.key.hash(state);
	}
}

impl std::fmt::Debug for FaceKey {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("FaceKey")
			.field("key", &self.key)
			.field("face_index", &self.face_index)
			.finish_non_exhaustive()
	}
}

/// [`EntryColors`] as canonical bits.
type ColorBits = Box<[(u16, [u32; 4])]>;

/// A glyph outline at one size through the glyph's own linear transform: face, glyph,
/// canonical `render_size` and transform bits, and variations.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct OutlineKey {
	face: FaceKey,
	glyph_id: u32,
	render_size: u32,
	/// [`LaidOutGlyph::linear_transform`] (rotation, scale, skew) baked into the outline.
	glyph_linear: [u32; 4],
	variations: Box<[(FontTag, u32)]>,
	/// Palette colors of a color glyph; `None` for plain outlines.
	colors: Option<ColorBits>,
}

fn variation_key(glyph: &LaidOutGlyph) -> Box<[(FontTag, u32)]> {
	glyph
		.variations
		.iter()
		.map(|axis| (axis.tag, canonical_bits(axis.value)))
		.collect()
}

impl OutlineKey {
	pub(crate) fn new(
		glyph: &LaidOutGlyph,
		render_size: f32,
		glyph_linear: &nade_core::Affine,
		colors: Option<&EntryColors>,
	) -> Self {
		Self {
			face: FaceKey::of(glyph),
			glyph_id: glyph.glyph_id,
			render_size: canonical_bits(render_size),
			glyph_linear: [glyph_linear.a, glyph_linear.b, glyph_linear.c, glyph_linear.d].map(canonical_bits),
			variations: variation_key(glyph),
			colors: colors.map(|colors| {
				colors
					.iter()
					.map(|(entry, color)| (*entry, color.map(canonical_bits)))
					.collect()
			}),
		}
	}
}

/// The color data of one glyph: face, glyph and variations.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ColorSourceKey {
	face: FaceKey,
	glyph_id: u32,
	variations: Box<[(FontTag, u32)]>,
}

impl ColorSourceKey {
	fn of(glyph: &LaidOutGlyph) -> Self {
		Self {
			face: FaceKey::of(glyph),
			glyph_id: glyph.glyph_id,
			variations: variation_key(glyph),
		}
	}
}

/// Face and offset of the document in its font.
type SvgDocumentKey = (FaceKey, usize);

/// One drawn color glyph: like [`GlyphMaskKey`], without a shape.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ColorPictureKey {
	pub(crate) outline: OutlineKey,
	pub(crate) linear: [u32; 4],
	pub(crate) phase: [u8; 2],
}

/// The rasterized shape, in the exact `zeno` parameters (render px).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MaskStyleKey {
	/// Non-zero fill, plus a round stroke of this width when faux bold.
	Fill { faux_bold: Option<u32> },
	Stroke {
		width: u32,
		join: StrokeJoin,
		miter_limit: u32,
	},
}

/// One rasterized coverage mask: the outline, the residual linear transform `[a, b, c, d]`
/// (canonical bits), the shape and the sub-pixel phase (1/4 px steps) of its placement.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct GlyphMaskKey {
	pub(crate) outline: OutlineKey,
	pub(crate) linear: [u32; 4],
	pub(crate) style: MaskStyleKey,
	pub(crate) phase: [u8; 2],
}

/// Bounded LRU of decoded glyph outlines and rasterized coverage masks (see the
/// [module docs](self)). Use one per renderer (e.g. per `Compositor`) for lock-free-in-practice
/// playback, or [`GlyphMaskCache::global`] to share.
///
/// Masks are bounded by an entry limit and a byte budget; a single mask above
/// [`MAX_CACHED_MASK_BYTES`] is never stored. Outlines have their own LRU with the same entry
/// limit and a quarter of the byte budget. Pictures of color glyphs have the limits of the masks
/// on top, their font data and SVG documents half the byte budget each. The data is only read to
/// draw a picture; what finding the picture takes is kept apart, in an eighth of the budget.
pub struct GlyphMaskCache {
	masks: Mutex<Lru<GlyphMaskKey, Option<Arc<GlyphMask>>>>,
	outlines: Mutex<Lru<OutlineKey, Option<Arc<GlyphOutline>>>>,
	color_infos: Mutex<Lru<ColorSourceKey, Option<Arc<ColorInfo>>>>,
	color_sources: Mutex<Lru<ColorSourceKey, Option<Arc<ColorSource>>>>,
	svg_documents: Mutex<Lru<SvgDocumentKey, Option<Arc<SvgDocument>>>>,
	pictures: Mutex<Lru<ColorPictureKey, Option<Arc<ColorPicture>>>>,
}

impl Default for GlyphMaskCache {
	fn default() -> Self {
		Self::new(DEFAULT_GLYPH_MASK_ENTRIES, DEFAULT_GLYPH_MASK_BYTES)
	}
}

impl std::fmt::Debug for GlyphMaskCache {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("GlyphMaskCache")
			.field("masks", &self.stats())
			.field("outlines", &self.outline_stats())
			.field("pictures", &self.picture_stats())
			.finish()
	}
}

/// Bytes accounted for an empty (`None`) entry.
const EMPTY_ENTRY_BYTES: usize = 64;

impl GlyphMaskCache {
	/// A cache of up to `max_entries` masks within `max_bytes` of coverage data.
	pub fn new(max_entries: usize, max_bytes: usize) -> Self {
		Self {
			masks: Mutex::new(Lru::new(max_entries, max_bytes)),
			outlines: Mutex::new(Lru::new(max_entries, max_bytes / 4)),
			color_infos: Mutex::new(Lru::new(COLOR_INFO_ENTRIES, max_bytes / 8)),
			color_sources: Mutex::new(Lru::new(COLOR_SOURCE_ENTRIES, max_bytes / 2)),
			svg_documents: Mutex::new(Lru::new(COLOR_SOURCE_ENTRIES, max_bytes / 2)),
			pictures: Mutex::new(Lru::new(max_entries, max_bytes)),
		}
	}

	/// Process wide cache.
	pub fn global() -> &'static Self {
		static GLOBAL: OnceLock<GlyphMaskCache> = OnceLock::new();
		GLOBAL.get_or_init(Self::default)
	}

	/// Mask counters and occupancy.
	pub fn stats(&self) -> CacheStats {
		lock(&self.masks).stats()
	}

	/// Outline counters and occupancy.
	pub fn outline_stats(&self) -> CacheStats {
		lock(&self.outlines).stats()
	}

	/// Counters and occupancy of the drawn color glyphs.
	pub fn picture_stats(&self) -> CacheStats {
		lock(&self.pictures).stats()
	}

	/// Counters and occupancy of the font data of color glyphs.
	#[cfg(test)]
	pub(crate) fn color_source_stats(&self) -> CacheStats {
		lock(&self.color_sources).stats()
	}

	/// Drops everything and resets the counters.
	pub fn clear(&self) {
		lock(&self.masks).clear();
		lock(&self.outlines).clear();
		lock(&self.color_infos).clear();
		lock(&self.color_sources).clear();
		lock(&self.svg_documents).clear();
		lock(&self.pictures).clear();
	}

	/// The entries and bounds of the color glyph `glyph`, read by `load` on a miss (glyphs that are
	/// none are cached too).
	pub(crate) fn color_info(
		&self,
		glyph: &LaidOutGlyph,
		load: impl FnOnce() -> Option<ColorInfo>,
	) -> Option<Arc<ColorInfo>> {
		let key = ColorSourceKey::of(glyph);
		if let Some(info) = lock(&self.color_infos).get(&key) {
			return info;
		}
		let info = load().map(Arc::new);
		let bytes = size_of::<ColorSourceKey>() + info.as_ref().map_or(EMPTY_ENTRY_BYTES, |info| info.bytes());
		lock(&self.color_infos).insert(key, info.clone(), bytes);
		info
	}

	/// The color data of `glyph`, read by `load` on a miss (glyphs without any are cached too).
	pub(crate) fn color_source(
		&self,
		glyph: &LaidOutGlyph,
		load: impl FnOnce() -> Option<ColorSource>,
	) -> Option<Arc<ColorSource>> {
		let key = ColorSourceKey::of(glyph);
		if let Some(source) = lock(&self.color_sources).get(&key) {
			return source;
		}
		let source = load().map(Arc::new);
		let bytes = source.as_ref().map_or(EMPTY_ENTRY_BYTES, |source| source.bytes());
		lock(&self.color_sources).insert(key, source.clone(), bytes);
		source
	}

	/// The SVG document at `offset` of the font of `glyph`, read by `load` on a miss.
	pub(crate) fn svg_document(
		&self,
		glyph: &LaidOutGlyph,
		offset: usize,
		load: impl FnOnce() -> Option<SvgDocument>,
	) -> Option<Arc<SvgDocument>> {
		let key = (FaceKey::of(glyph), offset);
		if let Some(document) = lock(&self.svg_documents).get(&key) {
			return document;
		}
		let document = load().map(Arc::new);
		let bytes = document.as_ref().map_or(EMPTY_ENTRY_BYTES, |document| document.bytes());
		lock(&self.svg_documents).insert(key, document.clone(), bytes);
		document
	}

	/// The picture of `key`, drawn by `draw` on a miss.
	pub(crate) fn picture(
		&self,
		key: &ColorPictureKey,
		draw: impl FnOnce() -> Option<ColorPicture>,
	) -> Option<Arc<ColorPicture>> {
		if let Some(picture) = lock(&self.pictures).get(key) {
			return picture;
		}
		let picture = draw().map(Arc::new);
		let bytes = picture.as_ref().map_or(EMPTY_ENTRY_BYTES, |picture| picture.bytes());
		lock(&self.pictures).insert(key.clone(), picture.clone(), bytes);
		picture
	}

	/// The outline of `key`, decoded by `decode` on a miss. Empty outlines (`None`) are cached
	/// too, so spaces are never decoded twice.
	pub(crate) fn outline(
		&self,
		key: &OutlineKey,
		decode: impl FnOnce() -> Option<GlyphOutline>,
	) -> Option<Arc<GlyphOutline>> {
		if let Some(outline) = lock(&self.outlines).get(key) {
			return outline;
		}
		let outline = decode().map(Arc::new);
		let bytes = outline.as_ref().map_or(EMPTY_ENTRY_BYTES, |outline| outline.bytes());
		lock(&self.outlines).insert(key.clone(), outline.clone(), bytes);
		outline
	}

	/// The mask of `key`, rasterized by `render` on a miss. Masks over
	/// [`MAX_CACHED_MASK_BYTES`] are returned but not kept.
	pub(crate) fn mask(
		&self,
		key: &GlyphMaskKey,
		render: impl FnOnce() -> Option<GlyphMask>,
	) -> Option<Arc<GlyphMask>> {
		if let Some(mask) = lock(&self.masks).get(key) {
			return mask;
		}
		let mask = render().map(Arc::new);
		let bytes = mask
			.as_ref()
			.map_or(EMPTY_ENTRY_BYTES, |mask| mask.data.len() + size_of::<GlyphMask>());
		if bytes <= MAX_CACHED_MASK_BYTES {
			lock(&self.masks).insert(key.clone(), mask.clone(), bytes);
		}
		mask
	}
}
