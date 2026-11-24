//! Bounded, thread-safe LRU caches of the text pipeline: tiers 2 and 3 of the cache architecture
//! (tier 1 is the [`FontCatalog`] itself).
//!
//! * [`TextLayoutCache`] keeps shaped [`TextLayout`]s keyed by the **layout-affecting** inputs of
//!   an [`EvaluatedText`] only ([`LayoutCacheKey`]). Appearance (fill, strokes, background) and
//!   animators are not part of the key: moving, rotating or fading a layer, animating its stroke
//!   colors or scrubbing a [`TextAnimator`](crate::TextAnimator) range selector never re-shapes.
//! * [`GlyphMaskCache`] keeps decoded glyph outlines and rasterized coverage masks keyed by the
//!   face, glyph, baked outline size, residual linear transform, variations, shape (fill /
//!   stroke / faux bold) and 1/4 px sub-pixel phase. A layer that only translates (playback of a
//!   moving title, panning) reuses its masks frame after frame.
//!
//! Every key compares floats by canonical bit patterns (`-0.0` → `+0.0`, every NaN → one NaN), so
//! `Eq` and `Hash` are exact: a hit is always for bit-identical inputs, and cached rendering is
//! bit-identical to uncached rendering.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use crate::font_catalog::{FontBytes, FontCatalog, FontKey};
use crate::layout::{LaidOutCluster, LaidOutGlyph, LaidOutLine, TextLayout, layout_text};
use crate::model::appearance::StrokeJoin;
use crate::model::document::EvaluatedText;
use crate::model::font::{FontSpec, FontTag, FontVariationAxisValue, OpenTypeFeatures};
use crate::model::paragraph::{BoxMode, LineHeightMode, ParagraphStyle};
use crate::model::rich_text::{KerningOverride, StyleSpan};
use crate::model::style::{CharacterStyle, CharacterStylePatch, TextDecoration};
use crate::rasterizer::{GlyphMask, GlyphOutline};

/// Default [`TextLayoutCache`] capacity, in layouts.
pub const DEFAULT_LAYOUT_CACHE_ENTRIES: usize = 256;
/// Default [`TextLayoutCache`] byte budget (approximate heap size of the cached layouts): a few
/// huge layouts (long subtitles files, big paragraphs) can never pin unbounded memory.
pub const DEFAULT_LAYOUT_CACHE_BYTES: usize = 32 << 20;
/// Default [`GlyphMaskCache`] capacity, in masks (and, separately, in outlines).
pub const DEFAULT_GLYPH_MASK_ENTRIES: usize = 2048;
/// Default [`GlyphMaskCache`] byte budget of the masks (outlines get a quarter of it on top).
pub const DEFAULT_GLYPH_MASK_BYTES: usize = 32 << 20;
/// Largest single mask kept in a [`GlyphMaskCache`] (about 512 × 512 px). Bigger glyphs (huge
/// zoom, giant titles) are rasterized directly, clipped to the visible area, and never cached.
pub const MAX_CACHED_MASK_BYTES: usize = 256 << 10;

/// Counters and occupancy of one cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
	pub hits: u64,
	pub misses: u64,
	pub entries: usize,
	/// Approximate heap bytes held by the entries.
	pub bytes: usize,
}

/// Canonical bit pattern of `value`: `-0.0` is `+0.0` and every NaN is the same NaN, so equal bits
/// mean the value behaves identically.
#[inline]
pub(crate) fn canonical_bits(value: f32) -> u32 {
	if value.is_nan() {
		0x7fc0_0000
	} else if value == 0.0 {
		0
	} else {
		value.to_bits()
	}
}

// ---------------------------------------------------------------------------------------------
// Generic LRU
// ---------------------------------------------------------------------------------------------

const NIL: usize = usize::MAX;

struct Slot<K, V> {
	key: K,
	value: V,
	bytes: usize,
	/// Towards the most recently used end.
	prev: usize,
	/// Towards the least recently used end.
	next: usize,
}

/// O(1) LRU map with an entry limit and a byte budget: a slab of slots in a doubly linked
/// recency list plus a key → slot index.
struct Lru<K, V> {
	index: HashMap<K, usize>,
	slots: Vec<Option<Slot<K, V>>>,
	free: Vec<usize>,
	/// Most recently used.
	head: usize,
	/// Least recently used.
	tail: usize,
	bytes: usize,
	max_entries: usize,
	max_bytes: usize,
	hits: u64,
	misses: u64,
}

impl<K: Eq + Hash + Clone, V: Clone> Lru<K, V> {
	fn new(max_entries: usize, max_bytes: usize) -> Self {
		Self {
			index: HashMap::new(),
			slots: Vec::new(),
			free: Vec::new(),
			head: NIL,
			tail: NIL,
			bytes: 0,
			max_entries: max_entries.max(1),
			max_bytes,
			hits: 0,
			misses: 0,
		}
	}

	fn slot(&self, index: usize) -> &Slot<K, V> {
		self.slots[index].as_ref().expect("linked LRU slot is occupied")
	}

	fn slot_mut(&mut self, index: usize) -> &mut Slot<K, V> {
		self.slots[index].as_mut().expect("linked LRU slot is occupied")
	}

	fn unlink(&mut self, index: usize) {
		let (prev, next) = {
			let slot = self.slot(index);
			(slot.prev, slot.next)
		};
		match prev {
			NIL => self.head = next,
			prev => self.slot_mut(prev).next = next,
		}
		match next {
			NIL => self.tail = prev,
			next => self.slot_mut(next).prev = prev,
		}
	}

	fn push_front(&mut self, index: usize) {
		let head = self.head;
		{
			let slot = self.slot_mut(index);
			slot.prev = NIL;
			slot.next = head;
		}
		match head {
			NIL => self.tail = index,
			head => self.slot_mut(head).prev = index,
		}
		self.head = index;
	}

	/// The value of `key`, marked most recently used. Counts a hit or a miss.
	fn get(&mut self, key: &K) -> Option<V> {
		let Some(&index) = self.index.get(key) else {
			self.misses += 1;
			return None;
		};
		self.hits += 1;
		if self.head != index {
			self.unlink(index);
			self.push_front(index);
		}
		Some(self.slot(index).value.clone())
	}

	/// Inserts (or replaces) `key` as most recently used, then evicts least recently used
	/// entries over the limits. Values bigger than the whole byte budget are not kept.
	fn insert(&mut self, key: K, value: V, bytes: usize) {
		if bytes > self.max_bytes {
			return;
		}
		if let Some(&index) = self.index.get(&key) {
			let slot = self.slot_mut(index);
			let old = std::mem::replace(&mut slot.bytes, bytes);
			slot.value = value;
			self.bytes = self.bytes - old + bytes;
			if self.head != index {
				self.unlink(index);
				self.push_front(index);
			}
		} else {
			let slot = Slot {
				key: key.clone(),
				value,
				bytes,
				prev: NIL,
				next: NIL,
			};
			let index = match self.free.pop() {
				Some(index) => {
					self.slots[index] = Some(slot);
					index
				}
				None => {
					self.slots.push(Some(slot));
					self.slots.len() - 1
				}
			};
			self.index.insert(key, index);
			self.bytes += bytes;
			self.push_front(index);
		}
		while (self.index.len() > self.max_entries || self.bytes > self.max_bytes) && self.tail != NIL {
			self.evict_tail();
		}
	}

	fn evict_tail(&mut self) {
		let index = self.tail;
		self.unlink(index);
		let slot = self.slots[index].take().expect("linked LRU slot is occupied");
		self.index.remove(&slot.key);
		self.bytes -= slot.bytes;
		self.free.push(index);
	}

	fn clear(&mut self) {
		*self = Self::new(self.max_entries, self.max_bytes);
	}

	fn stats(&self) -> CacheStats {
		CacheStats {
			hits: self.hits,
			misses: self.misses,
			entries: self.index.len(),
			bytes: self.bytes,
		}
	}

	#[cfg(test)]
	fn check_links(&self) {
		let mut count = 0;
		let mut previous = NIL;
		let mut cursor = self.head;
		let mut bytes = 0;
		while cursor != NIL {
			let slot = self.slot(cursor);
			assert_eq!(slot.prev, previous);
			assert_eq!(self.index.get(&slot.key), Some(&cursor));
			bytes += slot.bytes;
			count += 1;
			previous = cursor;
			cursor = slot.next;
		}
		assert_eq!(previous, self.tail);
		assert_eq!(count, self.index.len());
		assert_eq!(bytes, self.bytes);
	}
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	// A panic while holding the lock leaves the LRU consistent (every mutation completes before
	// anything that can panic), so a poisoned lock is still usable.
	mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// TextLayoutCache
// ---------------------------------------------------------------------------------------------

/// Exact key of [`layout_text`]'s inputs: the catalog identity plus a canonical encoding of every
/// layout-affecting field of an [`EvaluatedText`]: `text`, `default_style`, `spans`,
/// `kerning_overrides` and `paragraph`.
///
/// `time`, `appearance` and `animators` are left out on purpose: layout never reads them. The
/// fill color and decorations of the styles **are** included, since [`TextLayout`] stores them
/// ([`LaidOutGlyph::fill_color`], [`LaidOutCluster::decoration`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LayoutCacheKey {
	catalog: u64,
	data: Box<[u8]>,
}

impl LayoutCacheKey {
	pub fn new(evaluated: &EvaluatedText, catalog: &FontCatalog) -> Self {
		let EvaluatedText {
			time: _,
			text,
			default_style,
			spans,
			kerning_overrides,
			paragraph,
			appearance: _,
			animators: _,
		} = evaluated;
		let mut writer = KeyWriter::default();
		writer.str(text);
		writer.style(default_style);
		writer.len(spans.len());
		for StyleSpan { start, end, style } in spans {
			writer.len(*start);
			writer.len(*end);
			writer.patch(style);
		}
		writer.len(kerning_overrides.len());
		for KerningOverride { byte_offset, value } in kerning_overrides {
			writer.len(*byte_offset);
			writer.f32(*value);
		}
		writer.paragraph(paragraph);
		Self {
			catalog: catalog.id(),
			data: writer.bytes.into_boxed_slice(),
		}
	}
}

/// Injective, canonical byte encoding: fixed-size little-endian scalars, length-prefixed
/// sequences, tagged options and enums.
#[derive(Default)]
struct KeyWriter {
	bytes: Vec<u8>,
}

impl KeyWriter {
	fn u8(&mut self, value: u8) {
		self.bytes.push(value);
	}

	fn u16(&mut self, value: u16) {
		self.bytes.extend_from_slice(&value.to_le_bytes());
	}

	fn u32(&mut self, value: u32) {
		self.bytes.extend_from_slice(&value.to_le_bytes());
	}

	fn len(&mut self, value: usize) {
		self.bytes.extend_from_slice(&(value as u64).to_le_bytes());
	}

	fn bool(&mut self, value: bool) {
		self.u8(u8::from(value));
	}

	fn f32(&mut self, value: f32) {
		self.u32(canonical_bits(value));
	}

	fn color(&mut self, color: &[f32; 4]) {
		for channel in color {
			self.f32(*channel);
		}
	}

	fn raw(&mut self, bytes: &[u8]) {
		self.len(bytes.len());
		self.bytes.extend_from_slice(bytes);
	}

	fn str(&mut self, text: &str) {
		self.raw(text.as_bytes());
	}

	fn path(&mut self, path: &Path) {
		self.raw(path.as_os_str().as_encoded_bytes());
	}

	fn strings(&mut self, strings: &[String]) {
		self.len(strings.len());
		for string in strings {
			self.str(string);
		}
	}

	fn tag(&mut self, tag: FontTag) {
		self.bytes.extend_from_slice(&tag.to_bytes());
	}

	fn variations(&mut self, variations: &[FontVariationAxisValue]) {
		self.len(variations.len());
		for FontVariationAxisValue { tag, value } in variations {
			self.tag(*tag);
			self.f32(*value);
		}
	}

	/// `None` → `0`, `Some(value)` → `1` + `write(value)`.
	fn option<T>(&mut self, value: Option<&T>, write: impl FnOnce(&mut Self, &T)) {
		match value {
			None => self.u8(0),
			Some(value) => {
				self.u8(1);
				write(self, value);
			}
		}
	}

	fn font(&mut self, font: &FontSpec) {
		let FontSpec {
			family,
			weight,
			italic,
			custom_path,
			fallback_families,
			variations,
		} = font;
		self.str(family);
		self.u16(*weight);
		self.bool(*italic);
		self.option(custom_path.as_ref(), |writer, path| writer.path(path));
		self.strings(fallback_families);
		self.variations(variations);
	}

	fn features(&mut self, features: &OpenTypeFeatures) {
		let OpenTypeFeatures {
			kerning,
			proportional_metrics,
			tabular_figures,
			ligatures,
			small_caps,
		} = features;
		for flag in [kerning, proportional_metrics, tabular_figures, ligatures, small_caps] {
			self.bool(*flag);
		}
	}

	fn decoration(&mut self, decoration: &TextDecoration) {
		let TextDecoration {
			underline,
			strikethrough,
			color,
			thickness,
		} = decoration;
		self.bool(*underline);
		self.bool(*strikethrough);
		self.option(color.as_ref(), Self::color);
		self.f32(*thickness);
	}

	fn style(&mut self, style: &CharacterStyle) {
		let CharacterStyle {
			font,
			font_size,
			tracking,
			horizontal_scale,
			vertical_scale,
			baseline_shift,
			faux_bold,
			faux_italic,
			text_transform,
			features,
			text_orientation,
			tate_chu_yoko,
			decoration,
			fill_color,
		} = style;
		self.font(font);
		for value in [
			font_size,
			tracking,
			horizontal_scale,
			vertical_scale,
			baseline_shift,
			faux_bold,
			faux_italic,
		] {
			self.f32(*value);
		}
		self.u8(*text_transform as u8);
		self.features(features);
		self.u8(*text_orientation as u8);
		self.bool(*tate_chu_yoko);
		self.decoration(decoration);
		self.option(fill_color.as_ref(), Self::color);
	}

	fn patch(&mut self, patch: &CharacterStylePatch) {
		let CharacterStylePatch {
			font_family,
			font_weight,
			italic,
			font_custom_path,
			fallback_families,
			variations,
			font_size,
			tracking,
			horizontal_scale,
			vertical_scale,
			baseline_shift,
			faux_bold,
			faux_italic,
			text_transform,
			kerning,
			proportional_metrics,
			tabular_figures,
			ligatures,
			small_caps,
			text_orientation,
			tate_chu_yoko,
			underline,
			strikethrough,
			decoration_color,
			decoration_thickness,
			fill_color,
		} = patch;
		self.option(font_family.as_ref(), |writer, family| writer.str(family));
		self.option(font_weight.as_ref(), |writer, weight| writer.u16(*weight));
		self.option(italic.as_ref(), |writer, italic| writer.bool(*italic));
		self.option(font_custom_path.as_ref(), |writer, path| writer.path(path));
		self.option(fallback_families.as_ref(), |writer, families| writer.strings(families));
		self.option(variations.as_ref(), |writer, variations| writer.variations(variations));
		for value in [
			font_size,
			tracking,
			horizontal_scale,
			vertical_scale,
			baseline_shift,
			faux_bold,
			faux_italic,
			decoration_thickness,
		] {
			self.option(value.as_ref(), |writer, value| writer.f32(*value));
		}
		self.option(text_transform.as_ref(), |writer, transform| writer.u8(*transform as u8));
		for flag in [
			kerning,
			proportional_metrics,
			tabular_figures,
			ligatures,
			small_caps,
			tate_chu_yoko,
			underline,
			strikethrough,
		] {
			self.option(flag.as_ref(), |writer, flag| writer.bool(*flag));
		}
		self.option(text_orientation.as_ref(), |writer, orientation| {
			writer.u8(*orientation as u8)
		});
		self.option(decoration_color.as_ref(), Self::color);
		self.option(fill_color.as_ref(), Self::color);
	}

	fn paragraph(&mut self, paragraph: &ParagraphStyle) {
		let ParagraphStyle {
			writing_mode,
			box_mode,
			alignment,
			block_alignment,
			line_height,
			paragraph_spacing,
			line_break,
			auto_tate_chu_yoko_digits,
		} = paragraph;
		self.u8(*writing_mode as u8);
		match box_mode {
			BoxMode::Point => self.u8(0),
			BoxMode::Area {
				width,
				height,
				overflow,
			} => {
				self.u8(1);
				self.f32(*width);
				self.f32(*height);
				self.u8(*overflow as u8);
			}
		}
		self.u8(*alignment as u8);
		self.u8(*block_alignment as u8);
		match line_height {
			LineHeightMode::Auto(value) => {
				self.u8(0);
				self.f32(*value);
			}
			LineHeightMode::Fixed(value) => {
				self.u8(1);
				self.f32(*value);
			}
		}
		self.f32(*paragraph_spacing);
		self.u8(*line_break as u8);
		self.u8(*auto_tate_chu_yoko_digits);
	}
}

/// Approximate heap bytes of a layout (for [`CacheStats::bytes`]).
fn layout_bytes(layout: &TextLayout) -> usize {
	size_of::<TextLayout>()
		+ layout.lines.capacity() * size_of::<LaidOutLine>()
		+ layout.clusters.capacity() * size_of::<LaidOutCluster>()
		+ layout.glyphs.capacity() * size_of::<LaidOutGlyph>()
		+ layout
			.glyphs
			.iter()
			.map(|glyph| glyph.variations.capacity() * size_of::<FontVariationAxisValue>())
			.sum::<usize>()
}

/// Approximate bytes a [`LayoutCacheKey`] costs the cache: its encoded inputs (text, spans,
/// kerning, font names, variations, …) held twice, once by the slot and once by the index.
fn layout_key_bytes(key: &LayoutCacheKey) -> usize {
	2 * (size_of::<LayoutCacheKey>() + key.data.len())
}

/// Bounded LRU of shaped [`TextLayout`]s (see the [module docs](self)).
pub struct TextLayoutCache {
	inner: Mutex<Lru<LayoutCacheKey, Arc<TextLayout>>>,
}

impl Default for TextLayoutCache {
	fn default() -> Self {
		Self::new(DEFAULT_LAYOUT_CACHE_ENTRIES)
	}
}

impl std::fmt::Debug for TextLayoutCache {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("TextLayoutCache")
			.field("stats", &self.stats())
			.finish()
	}
}

impl TextLayoutCache {
	/// A cache keeping up to `max_entries` layouts (at least one) within
	/// [`DEFAULT_LAYOUT_CACHE_BYTES`].
	pub fn new(max_entries: usize) -> Self {
		Self::with_budget(max_entries, DEFAULT_LAYOUT_CACHE_BYTES)
	}

	/// A cache keeping up to `max_entries` layouts (at least one) within about `max_bytes` of
	/// layout data. A single layout bigger than `max_bytes` is returned but never kept.
	pub fn with_budget(max_entries: usize, max_bytes: usize) -> Self {
		Self {
			inner: Mutex::new(Lru::new(max_entries, max_bytes)),
		}
	}

	/// Process wide cache shared by UI measuring (gizmos, inline editing, hit testing).
	pub fn global() -> &'static Self {
		static GLOBAL: OnceLock<TextLayoutCache> = OnceLock::new();
		GLOBAL.get_or_init(Self::default)
	}

	/// The layout of `evaluated`, shaped with [`layout_text`] only when no layout with the same
	/// layout-affecting inputs ([`LayoutCacheKey`]) is cached.
	pub fn get_or_layout(&self, evaluated: &EvaluatedText, catalog: &FontCatalog) -> Arc<TextLayout> {
		let key = LayoutCacheKey::new(evaluated, catalog);
		if let Some(layout) = lock(&self.inner).get(&key) {
			return layout;
		}
		// Shaped outside the lock: other threads keep hitting meanwhile.
		let layout = Arc::new(layout_text(evaluated, catalog));
		let bytes = layout_bytes(&layout) + layout_key_bytes(&key);
		lock(&self.inner).insert(key, layout.clone(), bytes);
		layout
	}

	pub fn stats(&self) -> CacheStats {
		lock(&self.inner).stats()
	}

	/// Drops every layout and resets the counters.
	pub fn clear(&self) {
		lock(&self.inner).clear();
	}
}

// ---------------------------------------------------------------------------------------------
// GlyphMaskCache
// ---------------------------------------------------------------------------------------------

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

#[cfg(test)]
mod tests {
	use super::*;
	use crate::animator::TextAnimatorPreset;
	use crate::model::appearance::{FillStyle, TextStroke};
	use crate::model::document::TextDocument;
	use crate::model::paragraph::WritingMode;
	use crate::model::rich_text::StyleSpan;

	fn catalog() -> &'static FontCatalog {
		static CATALOG: OnceLock<FontCatalog> = OnceLock::new();
		CATALOG.get_or_init(FontCatalog::with_bundled_only)
	}

	fn evaluated(text: &str) -> EvaluatedText {
		TextDocument::new(text).evaluate(0.0)
	}

	#[test]
	fn canonical_bits_merge_zeroes_and_nans() {
		assert_eq!(canonical_bits(-0.0), canonical_bits(0.0));
		assert_eq!(canonical_bits(f32::NAN), canonical_bits(-f32::NAN));
		assert_eq!(canonical_bits(f32::from_bits(0x7fc0_1234)), canonical_bits(f32::NAN));
		assert_ne!(canonical_bits(1.0), canonical_bits(-1.0));
	}

	#[test]
	fn lru_evicts_least_recently_used() {
		let mut lru: Lru<u32, u32> = Lru::new(3, 100);
		for key in 0..3 {
			lru.insert(key, key * 10, 10);
		}
		assert_eq!(lru.get(&0), Some(0));
		lru.insert(3, 30, 10);
		lru.check_links();
		assert_eq!(lru.get(&1), None, "1 was least recently used");
		assert_eq!(lru.get(&0), Some(0));
		assert_eq!(lru.get(&3), Some(30));
		// Byte budget: a 70 byte entry pushes out the oldest ones.
		lru.insert(4, 40, 70);
		lru.check_links();
		assert!(lru.stats().bytes <= 100);
		assert_eq!(lru.get(&2), None);
		assert_eq!(lru.get(&4), Some(40));
		// Too big for the whole budget: not kept, nothing evicted for it.
		let before = lru.stats().entries;
		lru.insert(5, 50, 101);
		assert_eq!(lru.stats().entries, before);
		// Replacing keeps the byte count exact.
		lru.insert(4, 41, 20);
		lru.check_links();
		assert_eq!(lru.get(&4), Some(41));
		lru.clear();
		assert_eq!(lru.stats(), CacheStats::default());
		lru.check_links();
	}

	#[test]
	fn same_text_hits_and_shares_the_layout() {
		let cache = TextLayoutCache::new(8);
		let text = evaluated("Hello");
		let first = cache.get_or_layout(&text, catalog());
		let second = cache.get_or_layout(&text, catalog());
		assert!(Arc::ptr_eq(&first, &second));
		let stats = cache.stats();
		assert_eq!((stats.hits, stats.misses, stats.entries), (1, 1, 1));
		assert!(stats.bytes > 0);
		// Another catalog never shares layouts.
		let other = FontCatalog::with_bundled_only();
		let third = cache.get_or_layout(&text, &other);
		assert!(!Arc::ptr_eq(&first, &third));
	}

	#[test]
	fn layout_cache_evicts_by_byte_budget() {
		let default = TextLayoutCache::default();
		assert_eq!(lock(&default.inner).max_bytes, DEFAULT_LAYOUT_CACHE_BYTES);
		const { assert!(DEFAULT_LAYOUT_CACHE_BYTES < usize::MAX) };

		let first = evaluated("Hello 0");
		let one =
			layout_bytes(&layout_text(&first, catalog())) + layout_key_bytes(&LayoutCacheKey::new(&first, catalog()));
		// Room for about three layouts of this size, far fewer than the entry limit.
		let cache = TextLayoutCache::with_budget(64, one * 3 + one / 2);
		let texts: Vec<String> = (0..8).map(|index| format!("Hello {index}")).collect();
		for text in &texts {
			cache.get_or_layout(&evaluated(text), catalog());
			let stats = cache.stats();
			assert!(stats.bytes <= one * 3 + one / 2, "{stats:?}");
		}
		let stats = cache.stats();
		assert!(stats.entries <= 3, "{stats:?}");
		assert!(stats.entries >= 2, "{stats:?}");
		// The newest layout is still cached, the oldest was evicted.
		cache.get_or_layout(&evaluated(&texts[7]), catalog());
		assert_eq!(cache.stats().hits, 1);
		cache.get_or_layout(&evaluated(&texts[0]), catalog());
		assert_eq!(cache.stats().hits, 1);

		// A layout bigger than the whole budget is returned but never kept.
		let tiny = TextLayoutCache::with_budget(64, 16);
		let layout = tiny.get_or_layout(&evaluated("Hello"), catalog());
		assert_eq!(layout.glyphs.len(), 5);
		assert_eq!(tiny.stats().entries, 0);

		// Keys are accounted: a long text costs at least its bytes (twice) on top of the layout.
		let long = "x".repeat(4096);
		let cache = TextLayoutCache::default();
		let layout = cache.get_or_layout(&evaluated(&long), catalog());
		assert!(cache.stats().bytes >= layout_bytes(&layout) + 2 * long.len());
	}

	#[test]
	fn appearance_and_animators_still_hit() {
		let cache = TextLayoutCache::new(8);
		let mut document = TextDocument::new("Hello");
		let base = cache.get_or_layout(&document.evaluate(0.0), catalog());

		document.appearance.fill = FillStyle::Solid([1.0, 0.0, 0.0, 1.0]);
		document.appearance.add_stroke(TextStroke {
			width: 7.0,
			..TextStroke::default()
		});
		document.appearance.background.enabled = true;
		document.appearance.background.color = [0.0, 0.0, 1.0, 0.5];
		document.add_animator(TextAnimatorPreset::FadeUp.build(0));
		document.add_animator(TextAnimatorPreset::Typewriter.build(1));
		for time in [0.0, 0.5, 2.0] {
			let layout = cache.get_or_layout(&document.evaluate(time), catalog());
			assert!(Arc::ptr_eq(&base, &layout), "re-shaped at {time}");
		}
		assert_eq!(cache.stats().misses, 1);
	}

	#[test]
	fn layout_inputs_miss() {
		let cache = TextLayoutCache::new(64);
		let base = TextDocument::new("Hello");
		let mut variants = vec![base.clone()];
		let mut push = |change: &dyn Fn(&mut TextDocument)| {
			let mut document = base.clone();
			change(&mut document);
			variants.push(document);
		};
		push(&|document| document.text = "Hellp".into());
		push(&|document| document.default_style.font_size = 50.0);
		push(&|document| document.default_style.tracking = 100.0);
		push(&|document| document.paragraph.writing_mode = WritingMode::VerticalRl);
		push(&|document| {
			document.spans.push(StyleSpan::new(
				0,
				2,
				CharacterStylePatch {
					font_size: Some(30.0),
					..CharacterStylePatch::default()
				},
			))
		});
		push(&|document| {
			document.spans.push(StyleSpan::new(
				0,
				2,
				CharacterStylePatch {
					fill_color: Some([1.0, 0.0, 0.0, 1.0]),
					..CharacterStylePatch::default()
				},
			))
		});
		push(&|document| document.default_style.decoration.underline = true);
		push(&|document| document.default_style.fill_color = Some([0.0, 1.0, 0.0, 1.0]));
		push(&|document| document.kerning_overrides.push(KerningOverride::new(1, 200.0)));
		let layouts: Vec<Arc<TextLayout>> = variants
			.iter()
			.map(|document| cache.get_or_layout(&document.evaluate(0.0), catalog()))
			.collect();
		assert_eq!(cache.stats().misses as usize, variants.len());
		assert_eq!(cache.stats().hits, 0);
		for (index, layout) in layouts.iter().enumerate() {
			assert!(layouts[..index].iter().all(|other| !Arc::ptr_eq(layout, other)));
		}
		// The recomputed layout really follows the change.
		assert!(layouts[2].layout_bounds.height() > layouts[0].layout_bounds.height());
		assert!(layouts[4].layout_bounds.height() > layouts[4].layout_bounds.width());
		assert_eq!(layouts[7].glyphs[0].fill_color, None);
		assert_eq!(layouts[6].glyphs[0].fill_color, Some([1.0, 0.0, 0.0, 1.0]));
	}

	#[test]
	fn negative_zero_and_nan_are_canonical() {
		let cache = TextLayoutCache::new(8);
		let mut document = TextDocument::new("Hi");
		document.default_style.tracking = 0.0;
		let positive = cache.get_or_layout(&document.evaluate(0.0), catalog());
		document.default_style.tracking = -0.0;
		let negative = cache.get_or_layout(&document.evaluate(0.0), catalog());
		assert!(Arc::ptr_eq(&positive, &negative));
		let a = LayoutCacheKey::new(
			&{
				let mut text = evaluated("x");
				text.default_style.baseline_shift = f32::NAN;
				text
			},
			catalog(),
		);
		let b = LayoutCacheKey::new(
			&{
				let mut text = evaluated("x");
				text.default_style.baseline_shift = f32::from_bits(0xffc0_0001);
				text
			},
			catalog(),
		);
		assert_eq!(a, b);
	}

	#[test]
	fn layout_cache_respects_its_capacity() {
		let cache = TextLayoutCache::new(4);
		let texts: Vec<EvaluatedText> = (0..6).map(|index| evaluated(&format!("text {index}"))).collect();
		for text in &texts {
			cache.get_or_layout(text, catalog());
		}
		assert_eq!(cache.stats().entries, 4);
		// The two oldest were evicted, the newest are still there.
		let misses = cache.stats().misses;
		cache.get_or_layout(&texts[5], catalog());
		cache.get_or_layout(&texts[2], catalog());
		assert_eq!(cache.stats().misses, misses);
		cache.get_or_layout(&texts[0], catalog());
		assert_eq!(cache.stats().misses, misses + 1);
		assert_eq!(cache.stats().entries, 4);
		lock(&cache.inner).check_links();
		cache.clear();
		assert_eq!(cache.stats(), CacheStats::default());
	}

	#[test]
	fn concurrent_access_is_consistent() {
		let cache = TextLayoutCache::new(6);
		let texts: Vec<EvaluatedText> = (0..10).map(|index| evaluated(&format!("t{index}"))).collect();
		let threads = 8;
		let rounds = 40;
		std::thread::scope(|scope| {
			for thread in 0..threads {
				let (cache, texts) = (&cache, &texts);
				scope.spawn(move || {
					for round in 0..rounds {
						let text = &texts[(thread * 7 + round * 3) % texts.len()];
						let layout = cache.get_or_layout(text, catalog());
						assert_eq!(layout.text_len, text.text.len());
					}
				});
			}
		});
		let stats = cache.stats();
		assert_eq!(stats.hits + stats.misses, (threads * rounds) as u64);
		assert!(stats.entries <= 6);
		lock(&cache.inner).check_links();
	}
}
