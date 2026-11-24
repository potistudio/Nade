//! Bounded, thread-safe LRU of decoded glyph outlines and rasterized coverage masks: tier 3 of
//! the text cache architecture (tier 1 is the `FontCatalog`, tier 2 the `TextLayoutCache`).
//!
//! [`GlyphMaskCache`] keeps outlines and masks keyed by the face, glyph, baked outline size,
//! residual linear transform, variations, shape (fill / stroke / faux bold) and 1/4 px sub-pixel
//! phase. A layer that only translates (playback of a moving title, panning) reuses its masks
//! frame after frame.
//!
//! Every key compares floats by canonical bit patterns ([`canonical_bits`]), so `Eq` and `Hash`
//! are exact: a hit is always for bit-identical inputs, and cached rendering is bit-identical to
//! uncached rendering.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use nade_typography::lru::{CacheStats, Lru, canonical_bits, lock};
use nade_typography::{FontBytes, FontKey, FontTag, LaidOutGlyph, StrokeJoin};

use crate::rasterizer::{GlyphMask, GlyphOutline};

/// Default [`GlyphMaskCache`] capacity, in masks (and, separately, in outlines).
pub const DEFAULT_GLYPH_MASK_ENTRIES: usize = 2048;
/// Default [`GlyphMaskCache`] byte budget of the masks (outlines get a quarter of it on top).
pub const DEFAULT_GLYPH_MASK_BYTES: usize = 32 << 20;
/// Largest single mask kept in a [`GlyphMaskCache`] (about 512 × 512 px). Bigger glyphs (huge
/// zoom, giant titles) are rasterized directly, clipped to the visible area, and never cached.
pub const MAX_CACHED_MASK_BYTES: usize = 256 << 10;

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
}

impl OutlineKey {
	pub(crate) fn new(glyph: &LaidOutGlyph, render_size: f32, glyph_linear: &nade_core::Affine) -> Self {
		Self {
			face: FaceKey {
				key: glyph.font_key.clone(),
				bytes: glyph.font_bytes.clone(),
				face_index: glyph.face_index,
			},
			glyph_id: glyph.glyph_id,
			render_size: canonical_bits(render_size),
			glyph_linear: [glyph_linear.a, glyph_linear.b, glyph_linear.c, glyph_linear.d].map(canonical_bits),
			variations: glyph
				.variations
				.iter()
				.map(|axis| (axis.tag, canonical_bits(axis.value)))
				.collect(),
		}
	}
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
/// limit and a quarter of the byte budget.
pub struct GlyphMaskCache {
	masks: Mutex<Lru<GlyphMaskKey, Option<Arc<GlyphMask>>>>,
	outlines: Mutex<Lru<OutlineKey, Option<Arc<GlyphOutline>>>>,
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

	/// Drops every mask and outline and resets the counters.
	pub fn clear(&self) {
		lock(&self.masks).clear();
		lock(&self.outlines).clear();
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
