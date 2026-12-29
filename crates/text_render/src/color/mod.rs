//! Color glyphs: `COLR` v0 / v1 ([`colr`]), OpenType-SVG ([`svg`]) and `sbix` / `CBDT` bitmaps
//! ([`bitmap`]), all drawn to premultiplied sRGB pictures.
//!
//! * [`ColorSource`] is what the font says about a glyph, whatever its size and colors.
//! * [`ColorGlyph`] is a source with its palette colors settled, ready to be drawn through any
//!   transform or traced into a [silhouette](ColorGlyph::silhouette) for the strokes.
//! * [`ColorPicture`] is the drawn glyph. Its alpha is the glyph's fill coverage, so color glyphs
//!   go through the same compositing as outline glyphs (see `rasterizer::layer`).
//!
//! Glyph space here is the em square: 1 unit per em, +Y down, origin at the glyph origin.

use std::sync::Arc;

use nade_core::Affine;
use nade_typography::color_font::has_color_tables;
use nade_typography::{ColorGlyphFormat, ColorGlyphStyle, LaidOutGlyph, Rect, palette_color};
use skrifa::FontRef;
use skrifa::bitmap::BitmapFormat;
use zeno::Command;

use crate::cache::GlyphMaskCache;
use crate::rasterizer::{intersect, pixel_rect};

mod bitmap;
mod blend;
mod colr;
pub(crate) mod svg;
mod trace;

use bitmap::BitmapSource;
use colr::ColrSource;
use svg::SvgSource;

/// Palette entry standing for the text color.
const FOREGROUND: u16 = 0xFFFF;
/// Longest side, in px, of the picture a silhouette is traced from.
const TRACE_SIZE: std::ops::RangeInclusive<f32> = 128.0..=1024.0;

/// Colors of a glyph's palette entries, sorted by entry (straight sRGB).
pub(crate) type EntryColors = Box<[(u16, [f32; 4])]>;

/// A drawn color glyph: premultiplied sRGB, row major, `data[0]` at canvas pixel `(left, top)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColorPicture {
	pub left: i32,
	pub top: i32,
	pub width: u32,
	pub height: u32,
	pub data: Vec<[u8; 4]>,
}

impl ColorPicture {
	pub fn bytes(&self) -> usize {
		size_of::<Self>() + self.data.len() * size_of::<[u8; 4]>()
	}
}

/// How the text wants a color glyph painted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ColorPaint<'a> {
	pub style: &'a ColorGlyphStyle,
	/// Text color (straight RGBA) of the layers that ask for it.
	pub foreground: [f32; 4],
}

/// The color glyph data of a font, independent of size and colors.
#[derive(Debug)]
pub(crate) enum ColorSource {
	Colr(ColrSource),
	Svg(SvgSource),
	Bitmap(BitmapSource),
}

impl ColorSource {
	/// `None` for glyphs without (readable) color data.
	pub fn load(glyph: &LaidOutGlyph, cache: Option<&GlyphMaskCache>) -> Option<Self> {
		let font = glyph.font_ref()?;
		match ColorGlyphFormat::of(&font, glyph.glyph_id)? {
			ColorGlyphFormat::Colr => ColrSource::load(glyph, &font).map(Self::Colr),
			ColorGlyphFormat::Svg => SvgSource::load(glyph, &font, cache).map(Self::Svg),
			ColorGlyphFormat::Sbix => BitmapSource::load(glyph, &font, BitmapFormat::Sbix).map(Self::Bitmap),
			ColorGlyphFormat::Cbdt => BitmapSource::load(glyph, &font, BitmapFormat::Cbdt).map(Self::Bitmap),
		}
	}

	/// Palette entries the glyph is drawn with ([`FOREGROUND`] included), sorted.
	fn entries(&self) -> &[u16] {
		match self {
			Self::Colr(source) => source.entries(),
			Self::Svg(source) => source.entries(),
			Self::Bitmap(_) => &[],
		}
	}

	/// Approximate heap bytes (shared SVG documents are counted by their own cache).
	pub fn bytes(&self) -> usize {
		size_of::<Self>()
			+ match self {
				Self::Bitmap(source) => source.bytes(),
				Self::Colr(_) | Self::Svg(_) => 0,
			}
	}
}

/// A color glyph ready to be drawn.
#[derive(Debug, Clone)]
pub(crate) struct ColorGlyph {
	source: Arc<ColorSource>,
	colors: EntryColors,
	/// The parsed document of an SVG glyph in `colors`.
	tree: Option<Arc<svg::SvgTree>>,
	/// Em box everything drawn lies in.
	bounds: Rect,
}

impl ColorGlyph {
	/// `None` when `glyph` has no colors of its own.
	pub fn new(glyph: &LaidOutGlyph, paint: &ColorPaint<'_>, cache: Option<&GlyphMaskCache>) -> Option<Self> {
		let font = glyph.font_ref()?;
		if !has_color_tables(&font) {
			return None;
		}
		let source = match cache {
			Some(cache) => cache.color_source(glyph, || ColorSource::load(glyph, Some(cache)))?,
			None => Arc::new(ColorSource::load(glyph, None)?),
		};
		let colors = entry_colors(&font, source.entries(), paint);
		let (tree, bounds) = match &*source {
			ColorSource::Colr(source) => (None, source.bounds()),
			ColorSource::Bitmap(source) => (None, source.bounds()),
			ColorSource::Svg(source) => {
				let tree = source.tree(&colors)?;
				let bounds = source.bounds(&tree)?;
				(Some(tree), bounds)
			}
		};
		Some(Self {
			source,
			colors,
			tree,
			bounds,
		})
	}

	pub fn colors(&self) -> &EntryColors {
		&self.colors
	}

	/// Em box everything drawn lies in.
	pub fn bounds(&self) -> &Rect {
		&self.bounds
	}

	/// Pixels the glyph can touch when drawn through `matrix` (em → px).
	pub fn pixel_bounds(&self, matrix: &Affine) -> Option<[i32; 4]> {
		map_rect(&self.bounds, matrix).map(|rect| pixel_rect(&rect.expand(1.0)))
	}

	/// Draws the part of the glyph inside the pixels `area`, through `matrix` (em → px).
	pub fn draw(&self, matrix: &Affine, area: [i32; 4]) -> Option<ColorPicture> {
		let region = intersect(self.pixel_bounds(matrix)?, area)?;
		let data = match &*self.source {
			ColorSource::Colr(source) => source.draw(&self.colors, matrix, region),
			ColorSource::Svg(source) => source.draw(self.tree.as_deref()?, matrix, region),
			ColorSource::Bitmap(source) => source.draw(matrix, region),
		}?;
		Some(ColorPicture {
			left: region[0],
			top: region[1],
			width: (region[2] - region[0]) as u32,
			height: (region[3] - region[1]) as u32,
			data,
		})
	}

	/// The outer and inner edges of the drawn glyph as closed polygons through `matrix`
	/// (em → outline px), for strokes: traced from the alpha of a picture, so every format gets
	/// the same treatment and overlapping layers never show their hidden edges.
	pub fn silhouette(&self, matrix: &Affine) -> Vec<Command> {
		let Some(rect) = map_rect(&self.bounds, matrix) else {
			return Vec::new();
		};
		let size = rect.width().max(rect.height());
		if !(size.is_finite() && size > 0.0) {
			return Vec::new();
		}
		let scale = size.clamp(*TRACE_SIZE.start(), *TRACE_SIZE.end()) / size;
		let scaled = Affine::scale(scale, scale).then_apply(*matrix);
		self.draw(&scaled, [i32::MIN, i32::MIN, i32::MAX, i32::MAX])
			.map(|picture| trace::outline(&picture, 1.0 / scale))
			.unwrap_or_default()
	}
}

/// Colors of `entries`. Entries the font does not define are drawn in the text color.
fn entry_colors(font: &FontRef<'_>, entries: &[u16], paint: &ColorPaint<'_>) -> EntryColors {
	entries
		.iter()
		.map(|entry| {
			let color = (*entry != FOREGROUND)
				.then(|| palette_color(font, paint.style, *entry))
				.flatten()
				.unwrap_or(paint.foreground);
			let color = color.map(|value| if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 });
			(*entry, color)
		})
		.collect()
}

/// Bounding box of `rect` through `matrix`.
fn map_rect(rect: &Rect, matrix: &Affine) -> Option<Rect> {
	let corners = [
		[rect.min_x, rect.min_y],
		[rect.max_x, rect.min_y],
		[rect.max_x, rect.max_y],
		[rect.min_x, rect.max_y],
	];
	Rect::from_points(corners.map(|corner| matrix.apply(corner))).filter(|rect| {
		[rect.min_x, rect.min_y, rect.max_x, rect.max_y]
			.iter()
			.all(|value| value.is_finite())
	})
}

/// Premultiplied `0..=1` → 8 bit, keeping every channel within the alpha.
fn to_bytes(color: [f32; 4]) -> [u8; 4] {
	let alpha = (color[3].clamp(0.0, 1.0) * 255.0).round();
	let channel = |value: f32| (value * 255.0).round().clamp(0.0, alpha) as u8;
	[channel(color[0]), channel(color[1]), channel(color[2]), alpha as u8]
}
