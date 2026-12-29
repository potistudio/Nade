//! Color glyphs of a font: which table draws a glyph in color, and the `CPAL` palettes.
//!
//! Only lookups live here; drawing the glyphs is the text renderer's job (`nade_text_render`).

use std::collections::BTreeSet;

use skrifa::bitmap::{BitmapData, BitmapFormat, BitmapGlyph, BitmapStrikes};
use skrifa::color::{Brush, ColorPainter, CompositeMode, Transform};
use skrifa::instance::LocationRef;
use skrifa::raw::TableProvider;
use skrifa::raw::types::BoundingBox;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::layout::TextLayout;
use crate::model::appearance::ColorGlyphStyle;

/// The table a color glyph is drawn from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorGlyphFormat {
	/// `COLR` v0 (flat layers) or v1 (gradients, compositing).
	Colr,
	/// An OpenType-SVG document.
	Svg,
	/// Apple's `sbix` bitmaps.
	Sbix,
	/// Google's `CBDT` / `CBLC` bitmaps.
	Cbdt,
}

impl ColorGlyphFormat {
	/// The table of `glyph`, scalable formats first. `None` for plain outline glyphs.
	pub fn of(font: &FontRef<'_>, glyph: u32) -> Option<Self> {
		let glyph = GlyphId::new(glyph);
		let has_bitmap = |format| color_bitmap(font, glyph, format).is_some();
		if font.color_glyphs().get(glyph).is_some() {
			Some(Self::Colr)
		} else if matches!(font.svg().map(|svg| svg.glyph_data(glyph)), Ok(Ok(Some(_)))) {
			Some(Self::Svg)
		} else if has_bitmap(BitmapFormat::Sbix) {
			Some(Self::Sbix)
		} else if has_bitmap(BitmapFormat::Cbdt) {
			Some(Self::Cbdt)
		} else {
			None
		}
	}
}

/// Largest accepted side of a bitmap in a font, px.
pub const MAX_BITMAP_SIDE: u32 = 4096;

/// The largest bitmap of `glyph` that can be drawn in color: a PNG or BGRA picture of at most
/// [`MAX_BITMAP_SIDE`]. Grey bitmaps have no colors of their own.
pub fn color_bitmap<'a>(font: &FontRef<'a>, glyph: GlyphId, format: BitmapFormat) -> Option<BitmapGlyph<'a>> {
	let is_drawable = |bitmap: &BitmapGlyph<'a>| {
		let size = match &bitmap.data {
			BitmapData::Png(data) => png_size(data),
			BitmapData::Bgra(_) => Some([bitmap.width, bitmap.height]),
			BitmapData::Mask(_) => None,
		};
		bitmap.ppem_x > 0.0
			&& bitmap.ppem_y > 0.0
			&& size.is_some_and(|size| size.iter().all(|side| (1..=MAX_BITMAP_SIDE).contains(side)))
	};
	BitmapStrikes::with_format(font, format)?
		.iter()
		.filter_map(|strike| strike.get(glyph))
		.filter(is_drawable)
		.max_by(|a, b| a.ppem_y.total_cmp(&b.ppem_y))
}

/// `[width, height]` in the header of a PNG file.
fn png_size(data: &[u8]) -> Option<[u32; 2]> {
	let header = data.strip_prefix(b"\x89PNG\r\n\x1A\n\0\0\0\x0DIHDR")?;
	let side = |at: usize| Some(u32::from_be_bytes(*header.get(at..)?.first_chunk()?));
	Some([side(0)?, side(4)?])
}

/// The font has a table that can draw glyphs in color.
pub fn has_color_tables(font: &FontRef<'_>) -> bool {
	[*b"COLR", *b"SVG ", *b"sbix", *b"CBDT"]
		.iter()
		.any(|tag| font.table_data(skrifa::Tag::new(tag)).is_some())
}

/// Straight sRGB color of palette `entry` under `style`: its override, else the font's color in
/// the chosen palette (between two palettes for a fractional [`ColorGlyphStyle::palette`]).
/// `None` when the font has no such entry and nothing overrides it.
pub fn palette_color(font: &FontRef<'_>, style: &ColorGlyphStyle, entry: u16) -> Option<[f32; 4]> {
	if let Some(color) = style.override_of(entry) {
		return Some(color);
	}
	let palettes = font.color_palettes();
	let last = palettes.len().checked_sub(1)?;
	let color = |index: u16| {
		let palette = palettes.get(index)?;
		let record = palette.colors().get(usize::from(entry))?;
		Some([record.red, record.green, record.blue, record.alpha].map(|channel| f32::from(channel) / 255.0))
	};
	let position = if style.palette.is_finite() {
		style.palette.clamp(0.0, f32::from(last))
	} else {
		0.0
	};
	let (index, amount) = (position.floor(), position.fract());
	let from = color(index as u16)?;
	if amount <= 0.0 {
		return Some(from);
	}
	let to = color(index as u16 + 1)?;
	// Premultiplied, so a transparent entry fades without dragging its color in.
	let alpha = from[3] + (to[3] - from[3]) * amount;
	if alpha <= 0.0 {
		return Some([0.0; 4]);
	}
	let mix = |channel: usize| (from[channel] * from[3] * (1.0 - amount) + to[channel] * to[3] * amount) / alpha;
	Some([mix(0), mix(1), mix(2), alpha])
}

/// Color glyphs of a text [`ColorFontInfo`] looks at, and palette entries it lists, at most: it
/// feeds controls, and a page of emoji should not slow them down.
const MAX_INFO_GLYPHS: usize = 256;
const MAX_INFO_ENTRIES: usize = 64;

/// What the color glyph controls need to know about a laid out text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ColorFontInfo {
	/// `CPAL` palettes of the first color font with any (`0`: its colors are fixed).
	pub palettes: u16,
	/// Palette entries the text's glyphs are drawn with in that font, sorted, with their colors
	/// under the style.
	pub entries: Vec<(u16, [f32; 4])>,
}

impl ColorFontInfo {
	/// `None` when no glyph of `layout` has colors of its own.
	pub fn of(layout: &TextLayout, style: &ColorGlyphStyle) -> Option<Self> {
		let mut plain_faces = Vec::new();
		let mut seen = BTreeSet::new();
		let mut palette_face = None;
		let mut colored = 0;
		let mut info = Self::default();
		let mut entries = BTreeSet::new();
		for glyph in &layout.glyphs {
			let face = (glyph.font_bytes.address(), glyph.face_index);
			if plain_faces.contains(&face) || !seen.insert((face, glyph.glyph_id)) {
				continue;
			}
			let Some(font) = glyph.font_ref().filter(has_color_tables) else {
				plain_faces.push(face);
				continue;
			};
			let Some(format) = ColorGlyphFormat::of(&font, glyph.glyph_id) else {
				continue;
			};
			colored += 1;
			if colored > MAX_INFO_GLYPHS {
				break;
			}
			let palettes = font.color_palettes();
			if palettes.is_empty() || *palette_face.get_or_insert(face) != face {
				continue;
			}
			info.palettes = palettes.len();
			match format {
				ColorGlyphFormat::Colr => {
					if let Some(glyph) = font.color_glyphs().get(GlyphId::new(glyph.glyph_id)) {
						// A broken glyph lists what was read of it.
						let _ = glyph.paint(LocationRef::default(), &mut EntryCollector(&mut entries));
					}
				}
				// Documents name their entries in (compressed) style sheets: offer the whole palette.
				ColorGlyphFormat::Svg => {
					let count = palettes.get(0).map_or(0, |palette| palette.colors().len());
					entries.extend(0..count.min(MAX_INFO_ENTRIES) as u16);
				}
				ColorGlyphFormat::Sbix | ColorGlyphFormat::Cbdt => {}
			}
			if let Some(last) = entries.iter().nth(MAX_INFO_ENTRIES).copied() {
				entries.split_off(&last);
			}
			info.entries = entries
				.iter()
				.filter_map(|entry| Some((*entry, palette_color(&font, style, *entry)?)))
				.collect();
		}
		(colored > 0).then_some(info)
	}
}

/// Collects the palette entries a `COLR` glyph paints with (without the text color, `0xFFFF`).
struct EntryCollector<'a>(&'a mut BTreeSet<u16>);

impl ColorPainter for EntryCollector<'_> {
	fn push_transform(&mut self, _: Transform) {}
	fn pop_transform(&mut self) {}
	fn push_clip_glyph(&mut self, _: GlyphId) {}
	fn push_clip_box(&mut self, _: BoundingBox<f32>) {}
	fn pop_clip(&mut self) {}
	fn push_layer(&mut self, _: CompositeMode) {}

	fn fill(&mut self, brush: Brush<'_>) {
		let mut add = |entry: u16| {
			if entry != u16::MAX {
				self.0.insert(entry);
			}
		};
		match brush {
			Brush::Solid { palette_index, .. } => add(palette_index),
			Brush::LinearGradient { color_stops, .. }
			| Brush::RadialGradient { color_stops, .. }
			| Brush::SweepGradient { color_stops, .. } => color_stops.iter().for_each(|stop| add(stop.palette_index)),
		}
	}
}
