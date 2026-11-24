//! Logical-axis text layout: shaped runs → positioned lines, clusters and glyphs.
//!
//! Layout runs in logical `(inline, block)` coordinates and converts to layer-local physical
//! coordinates (+X right, +Y down) at the end:
//!
//! * [`WritingMode::HorizontalTb`]: `x = inline`, `y = block` (lines advance downward);
//! * [`WritingMode::VerticalRl`]: `x = -block`, `y = inline` (lines advance leftward).
//!
//! The block coordinate of a line is its baseline (horizontal) or its center axis (vertical).
//! Point text is positioned around the layer origin by [`TextAlign`] (inline axis, per line) and
//! [`BlockAlign`] (block axis); area text is aligned inside its box, centered on the origin.
//! Area text does not wrap yet: lines only break at explicit newlines.

use std::ops::Range;

use skrifa::instance::Size;
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use unicode_segmentation::UnicodeSegmentation;

use nade_core::Affine;

use crate::font_catalog::{FontBytes, FontCatalog, FontKey, ResolvedFontData};
use crate::model::document::EvaluatedText;
use crate::model::font::{FontSpec, FontVariationAxisValue};
use crate::model::paragraph::{BlockAlign, BoxMode, TextAlign, WritingMode};
pub use crate::shaper::GlyphOrientation;
use crate::shaper::{
	ShapeContext, ShapedLine, StyleTable, effective_variations, sanitize_size, shape_line, skrifa_location,
};

/// Axis-aligned rectangle in layer-local px (+Y down).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
	pub min_x: f32,
	pub min_y: f32,
	pub max_x: f32,
	pub max_y: f32,
}

impl Rect {
	pub const fn new(min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Self {
		Self {
			min_x,
			min_y,
			max_x,
			max_y,
		}
	}

	/// Smallest rect containing every point; `None` for no points.
	pub fn from_points(points: impl IntoIterator<Item = [f32; 2]>) -> Option<Self> {
		points.into_iter().fold(None, |rect: Option<Self>, [x, y]| {
			let point = Self::new(x, y, x, y);
			Some(rect.map_or(point, |rect| rect.union(&point)))
		})
	}

	pub fn width(&self) -> f32 {
		self.max_x - self.min_x
	}

	pub fn height(&self) -> f32 {
		self.max_y - self.min_y
	}

	pub fn center(&self) -> [f32; 2] {
		[(self.min_x + self.max_x) * 0.5, (self.min_y + self.max_y) * 0.5]
	}

	/// No area (zero or negative width or height).
	pub fn is_empty(&self) -> bool {
		self.width() <= 0.0 || self.height() <= 0.0
	}

	/// Bounding rect of both, including degenerate (zero width / height) rects.
	pub fn union(&self, other: &Self) -> Self {
		Self {
			min_x: self.min_x.min(other.min_x),
			min_y: self.min_y.min(other.min_y),
			max_x: self.max_x.max(other.max_x),
			max_y: self.max_y.max(other.max_y),
		}
	}

	/// Grown by `amount` on every side (negative shrinks).
	pub fn expand(&self, amount: f32) -> Self {
		Self {
			min_x: self.min_x - amount,
			min_y: self.min_y - amount,
			max_x: self.max_x + amount,
			max_y: self.max_y + amount,
		}
	}

	pub fn contains(&self, point: [f32; 2]) -> bool {
		(self.min_x..=self.max_x).contains(&point[0]) && (self.min_y..=self.max_y).contains(&point[1])
	}
}

/// One positioned glyph.
///
/// `x`, `y` is the glyph's outline origin (horizontal baseline origin, `(0, 0)` of the font's
/// outline) in layer-local px. For vertical text the vertical origin offset is already baked into
/// `x`, `y`, so every glyph is drawn the same way:
///
/// `layer = translate(x, y) · rotate(rotation_deg) · scale(scale_xy) · skew(faux_italic) · outline`
///
/// with the outline at `font_size` px and +Y down (see [`LaidOutGlyph::local_transform`]).
#[derive(Clone)]
pub struct LaidOutGlyph {
	pub font_key: FontKey,
	pub font_bytes: FontBytes,
	pub face_index: u32,
	pub glyph_id: u32,
	/// Px (ppem) the outline is scaled to before `scale_xy`.
	pub font_size: f32,
	/// Variable font coordinates (user space) of this glyph's face.
	pub variations: Vec<FontVariationAxisValue>,
	pub x: f32,
	pub y: f32,
	/// Advance along the line's inline axis, px (scales applied, tracking excluded).
	pub advance: f32,
	/// Clockwise, degrees. `90.0` for sideways glyphs in vertical text.
	pub rotation_deg: f32,
	/// `[horizontal_scale, vertical_scale]` in the glyph's own (unrotated) frame.
	pub scale_xy: [f32; 2],
	/// Outline expansion, px.
	pub faux_bold: f32,
	/// Slant, degrees (positive leans right).
	pub faux_italic: f32,
	pub cluster_index: usize,
	pub line_index: usize,
	/// Per-character fill override (`CharacterStyle::fill_color`).
	pub fill_color: Option<[f32; 4]>,
	/// Placed with a vertical origin (upright glyph in vertical text).
	pub is_vertical_origin: bool,
	/// Offset already added to `x`, `y` from the glyph's pen point on the line's center axis
	/// (vertical text). `[0, 0]` in horizontal text.
	pub vertical_origin_offset: [f32; 2],
}

impl std::fmt::Debug for LaidOutGlyph {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_struct("LaidOutGlyph")
			.field("font_key", &self.font_key)
			.field("font_bytes", &self.font_bytes.len())
			.field("face_index", &self.face_index)
			.field("glyph_id", &self.glyph_id)
			.field("font_size", &self.font_size)
			.field("variations", &self.variations)
			.field("x", &self.x)
			.field("y", &self.y)
			.field("advance", &self.advance)
			.field("rotation_deg", &self.rotation_deg)
			.field("scale_xy", &self.scale_xy)
			.field("faux_bold", &self.faux_bold)
			.field("faux_italic", &self.faux_italic)
			.field("cluster_index", &self.cluster_index)
			.field("line_index", &self.line_index)
			.field("fill_color", &self.fill_color)
			.field("is_vertical_origin", &self.is_vertical_origin)
			.field("vertical_origin_offset", &self.vertical_origin_offset)
			.finish()
	}
}

impl LaidOutGlyph {
	/// Rotation, scale and slant (no translation): glyph outline px (+Y down) → layer px.
	pub fn linear_transform(&self) -> Affine {
		let skew = Affine {
			c: -self.faux_italic.to_radians().tan(),
			..Affine::IDENTITY
		};
		Affine::rotate(self.rotation_deg)
			.then_apply(Affine::scale(self.scale_xy[0], self.scale_xy[1]))
			.then_apply(skew)
	}

	/// Full glyph outline → layer-local transform.
	pub fn local_transform(&self) -> Affine {
		Affine::translate(self.x, self.y).then_apply(self.linear_transform())
	}

	pub fn font_ref(&self) -> Option<FontRef<'_>> {
		FontRef::from_index(&self.font_bytes, self.face_index).ok()
	}
}

/// One shaping cluster (usually one grapheme; a ligature can span several).
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutCluster {
	/// Bytes in [`EvaluatedText::text`].
	pub byte_range: Range<usize>,
	/// Index of the first grapheme of the cluster among every grapheme of the text (newlines
	/// excluded).
	pub grapheme_index: usize,
	/// Index of the word the cluster belongs to (whitespace belongs to the preceding word).
	pub word_index: usize,
	pub line_index: usize,
	pub is_whitespace: bool,
	/// Line box slice of the cluster (inline advance × line ascent/descent), layer px.
	pub bounds: Rect,
	/// Middle of the advance on the baseline (horizontal) / center axis (vertical), layer px.
	pub anchor_point: [f32; 2],
	/// Indices into [`TextLayout::glyphs`].
	pub glyph_range: Range<usize>,
	/// Start along the inline axis, relative to the line start.
	pub inline_pos: f32,
	/// Advance including tracking and manual kerning after the cluster.
	pub inline_advance: f32,
}

/// One line (in this milestone: one `\n`-delimited paragraph).
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutLine {
	pub line_index: usize,
	/// Bytes in [`EvaluatedText::text`], without the newline.
	pub byte_range: Range<usize>,
	/// Indices into [`TextLayout::clusters`], in visual order.
	pub cluster_range: Range<usize>,
	pub glyph_range: Range<usize>,
	/// Block coordinate of the baseline (horizontal) or center axis (vertical).
	pub baseline_or_center: f32,
	/// Inline coordinate where the line starts (after alignment).
	pub inline_start: f32,
	/// Inline length (no trailing tracking).
	pub inline_length: f32,
	/// Extent towards the block start (above the baseline / right of the axis), px.
	pub ascent: f32,
	/// Extent towards the block end (below the baseline / left of the axis), px.
	pub descent: f32,
	/// Line box, layer px.
	pub bounds: Rect,
}

/// Positioned text, ready for rasterization, hit testing and animators.
#[derive(Debug, Clone)]
pub struct TextLayout {
	pub writing_mode: WritingMode,
	pub lines: Vec<LaidOutLine>,
	/// Line by line, in visual order inside each line.
	pub clusters: Vec<LaidOutCluster>,
	pub glyphs: Vec<LaidOutGlyph>,
	pub word_count: usize,
	/// Union of line boxes (point text) or the area box (area text).
	pub layout_bounds: Rect,
	/// Union of glyph ink bounds; `layout_bounds` when nothing has ink.
	pub visual_bounds: Rect,
	/// Physical translation applied for block alignment (logical block offset mapped to x / y).
	pub origin_offset: [f32; 2],
	/// A requested font was not found or some character is drawn as `.notdef`.
	pub has_missing_font: bool,
}

impl TextLayout {
	/// `[width, height]` of [`TextLayout::layout_bounds`].
	pub fn size(&self) -> [f32; 2] {
		[self.layout_bounds.width(), self.layout_bounds.height()]
	}
}

/// Glyph before line alignment: `inline` along the line, `cross` across it (physical units: +Y
/// down for horizontal text, +X right for vertical text).
struct PendingGlyph {
	run: usize,
	glyph_id: u32,
	inline: f32,
	cross: f32,
	advance: f32,
	rotation_deg: f32,
	vertical_origin_offset: [f32; 2],
	cluster: usize,
}

struct PendingCluster {
	byte_range: Range<usize>,
	glyphs: Range<usize>,
	inline_pos: f32,
	inline_advance: f32,
	is_whitespace: bool,
}

struct PendingLine {
	shaped: ShapedLine,
	glyphs: Vec<PendingGlyph>,
	clusters: Vec<PendingCluster>,
	inline_length: f32,
	ascent: f32,
	descent: f32,
	/// Largest font size, for `LineHeightMode::Auto`.
	font_size: f32,
}

/// Lays out `evaluated` with fonts from `catalog`.
pub fn layout_text(evaluated: &EvaluatedText, catalog: &FontCatalog) -> TextLayout {
	let text = evaluated.text.as_str();
	let paragraph = &evaluated.paragraph;
	let mode = paragraph.writing_mode;
	let vertical = mode.is_vertical();
	let styles = StyleTable::new(evaluated);
	let mut context = ShapeContext::new(catalog);
	let index = TextIndex::new(text);

	let mut has_missing_font = false;
	let mut pending: Vec<PendingLine> = Vec::new();
	for range in line_ranges(text) {
		let shaped = shape_line(evaluated, &styles, range.clone(), &mut context);
		has_missing_font |= shaped.missing_font;
		let mut line = place_line(shaped, evaluated, vertical);
		if line.shaped.runs.is_empty() {
			// Empty line: a strut from the style the line would be typed in.
			let style = styles.style_at(range.start);
			let font = context.resolve_font(&style.font);
			has_missing_font |= font.is_missing;
			let size = sanitize_size(style.font_size);
			let (ascent, descent) = if vertical {
				(size * 0.5, size * 0.5)
			} else {
				font_extents(&font.data, size, &style.font)
			};
			line.ascent = ascent * if vertical { 1.0 } else { style.vertical_scale };
			line.descent = descent * if vertical { 1.0 } else { style.vertical_scale };
			line.font_size = size;
		}
		pending.push(line);
	}

	// Block positions: first line at 0, then line pitch + paragraph spacing.
	let mut blocks = Vec::with_capacity(pending.len());
	let mut block = 0.0_f32;
	for (line_index, line) in pending.iter().enumerate() {
		if line_index > 0 {
			block += paragraph.line_height.resolve(line.font_size) + paragraph.paragraph_spacing;
		}
		blocks.push(block);
	}
	let block_min = pending
		.iter()
		.zip(&blocks)
		.map(|(line, block)| block - line.ascent)
		.fold(f32::INFINITY, f32::min);
	let block_max = pending
		.iter()
		.zip(&blocks)
		.map(|(line, block)| block + line.descent)
		.fold(f32::NEG_INFINITY, f32::max);
	let first_baseline = blocks.first().copied().unwrap_or(0.0);
	let first_ascent = pending.first().map_or(0.0, |line| line.ascent);

	let area = match paragraph.box_mode {
		BoxMode::Point => None,
		BoxMode::Area { width, height, .. } => {
			let (width, height) = (width.max(0.0), height.max(0.0));
			Some(if vertical { (height, width) } else { (width, height) })
		}
	};
	let block_offset = match area {
		None => match paragraph.block_alignment {
			BlockAlign::Start => -block_min,
			BlockAlign::Center => -(block_min + block_max) * 0.5,
			BlockAlign::End => -block_max,
			BlockAlign::FirstBaseline => -first_baseline,
		},
		Some((_, block_limit)) => {
			let top = -block_limit * 0.5;
			match paragraph.block_alignment {
				BlockAlign::Start => top - block_min,
				BlockAlign::Center => -(block_min + block_max) * 0.5,
				BlockAlign::End => block_limit * 0.5 - block_max,
				BlockAlign::FirstBaseline => top + first_ascent - first_baseline,
			}
		}
	};
	let inline_start_for = |length: f32| match (area, paragraph.alignment) {
		(None, TextAlign::Start | TextAlign::Justify) => 0.0,
		(None, TextAlign::Center) => -length * 0.5,
		(None, TextAlign::End) => -length,
		(Some((limit, _)), TextAlign::Start | TextAlign::Justify) => -limit * 0.5,
		(Some(_), TextAlign::Center) => -length * 0.5,
		(Some((limit, _)), TextAlign::End) => limit * 0.5 - length,
	};
	let physical = |inline: f32, block: f32| -> [f32; 2] { if vertical { [-block, inline] } else { [inline, block] } };
	let logical_rect = |inline: Range<f32>, block: Range<f32>| -> Rect {
		if vertical {
			Rect::new(-block.end, inline.start, -block.start, inline.end)
		} else {
			Rect::new(inline.start, block.start, inline.end, block.end)
		}
	};

	let mut lines = Vec::with_capacity(pending.len());
	let mut clusters = Vec::new();
	let mut glyphs: Vec<LaidOutGlyph> = Vec::new();
	let mut layout_bounds: Option<Rect> = None;
	for (line_index, (line, block)) in pending.into_iter().zip(blocks).enumerate() {
		let baseline = block + block_offset;
		let inline_start = inline_start_for(line.inline_length);
		let line_block = baseline - line.ascent..baseline + line.descent;
		let line_bounds = logical_rect(inline_start..inline_start + line.inline_length, line_block.clone());
		layout_bounds = Some(layout_bounds.map_or(line_bounds, |bounds| bounds.union(&line_bounds)));

		let cluster_start = clusters.len();
		let glyph_start = glyphs.len();
		for pending_cluster in &line.clusters {
			let cluster_index = clusters.len();
			let first_glyph = glyphs.len();
			for pending_glyph in &line.glyphs[pending_cluster.glyphs.clone()] {
				let run = &line.shaped.runs[pending_glyph.run];
				let style = &run.style;
				let [x, y] = if vertical {
					[-baseline + pending_glyph.cross, inline_start + pending_glyph.inline]
				} else {
					[inline_start + pending_glyph.inline, baseline + pending_glyph.cross]
				};
				glyphs.push(LaidOutGlyph {
					font_key: run.font.key.clone(),
					font_bytes: run.font.data.clone(),
					face_index: run.font.face_index,
					glyph_id: pending_glyph.glyph_id,
					font_size: run.font_size,
					variations: run.variations.clone(),
					x,
					y,
					advance: pending_glyph.advance,
					rotation_deg: pending_glyph.rotation_deg,
					scale_xy: [style.horizontal_scale, style.vertical_scale],
					faux_bold: style.faux_bold.max(0.0),
					faux_italic: style.faux_italic,
					cluster_index,
					line_index,
					fill_color: style.fill_color,
					is_vertical_origin: vertical && run.vertical,
					vertical_origin_offset: pending_glyph.vertical_origin_offset,
				});
				debug_assert_eq!(pending_glyph.cluster, pending_cluster.byte_range.start);
			}
			let inline = inline_start + pending_cluster.inline_pos;
			let byte = pending_cluster.byte_range.start;
			clusters.push(LaidOutCluster {
				byte_range: pending_cluster.byte_range.clone(),
				grapheme_index: index.grapheme_index(byte),
				word_index: index.word_index(byte),
				line_index,
				is_whitespace: pending_cluster.is_whitespace,
				bounds: logical_rect(inline..inline + pending_cluster.inline_advance, line_block.clone()),
				anchor_point: physical(inline + pending_cluster.inline_advance * 0.5, baseline),
				glyph_range: first_glyph..glyphs.len(),
				inline_pos: pending_cluster.inline_pos,
				inline_advance: pending_cluster.inline_advance,
			});
		}
		lines.push(LaidOutLine {
			line_index,
			byte_range: line.shaped.range.clone(),
			cluster_range: cluster_start..clusters.len(),
			glyph_range: glyph_start..glyphs.len(),
			baseline_or_center: baseline,
			inline_start,
			inline_length: line.inline_length,
			ascent: line.ascent,
			descent: line.descent,
			bounds: line_bounds,
		});
	}

	let layout_bounds = match area {
		Some((inline_limit, block_limit)) => logical_rect(
			-inline_limit * 0.5..inline_limit * 0.5,
			-block_limit * 0.5..block_limit * 0.5,
		),
		None => layout_bounds.unwrap_or_default(),
	};
	let visual_bounds = glyphs
		.iter()
		.filter_map(glyph_ink_bounds)
		.reduce(|a, b| a.union(&b))
		.unwrap_or(layout_bounds);

	TextLayout {
		writing_mode: mode,
		lines,
		clusters,
		glyphs,
		word_count: index.word_count(),
		layout_bounds,
		visual_bounds,
		origin_offset: physical(0.0, block_offset),
		has_missing_font,
	}
}

/// Positions the glyphs of one shaped line along its inline axis (line start = 0).
fn place_line(shaped: ShapedLine, evaluated: &EvaluatedText, vertical: bool) -> PendingLine {
	let text = evaluated.text.as_str();
	let mut glyphs = Vec::new();
	let mut clusters: Vec<PendingCluster> = Vec::new();
	let mut ascent = 0.0_f32;
	let mut descent = 0.0_f32;
	let mut font_size = 0.0_f32;
	let mut pen = 0.0_f32;

	for (run_index, run) in shaped.runs.iter().enumerate() {
		let style = &run.style;
		let [h_scale, v_scale] = [style.horizontal_scale, style.vertical_scale];
		font_size = font_size.max(sanitize_size(style.font_size));
		let sideways = vertical && !run.vertical;
		if vertical {
			let half = if sideways {
				(run.ascent + run.descent) * v_scale * 0.5
			} else {
				run.font_size * h_scale * 0.5
			};
			ascent = ascent.max(half);
			descent = descent.max(half);
		} else {
			ascent = ascent.max(run.ascent * v_scale);
			descent = descent.max(run.descent * v_scale);
		}

		// Logical cluster starts of this run, to find each cluster's byte end.
		let mut starts: Vec<usize> = run.glyphs.iter().map(|glyph| glyph.cluster).collect();
		starts.sort_unstable();
		starts.dedup();
		let cluster_end = |start: usize| {
			let next = starts.partition_point(|candidate| *candidate <= start);
			starts.get(next).copied().unwrap_or(run.range.end)
		};

		let mut glyph_index = 0;
		while glyph_index < run.glyphs.len() {
			let cluster = run.glyphs[glyph_index].cluster;
			let first_glyph = glyphs.len();
			let cluster_pen = pen;
			while glyph_index < run.glyphs.len() && run.glyphs[glyph_index].cluster == cluster {
				let glyph = &run.glyphs[glyph_index];
				let (inline, cross, advance, rotation, origin_offset) = if !vertical {
					(
						pen + glyph.x_offset * h_scale,
						-glyph.y_offset * v_scale - style.baseline_shift,
						glyph.x_advance * h_scale,
						0.0,
						[0.0, 0.0],
					)
				} else if sideways {
					// Rotated 90° clockwise: glyph +X runs down the line, glyph "up" points right.
					// The em box (ascent..descent) is centered on the line axis.
					let center = (run.ascent - run.descent) * v_scale * 0.5;
					let offset = [-center + glyph.y_offset * v_scale, glyph.x_offset * h_scale];
					(
						pen + offset[1],
						offset[0] + style.baseline_shift,
						glyph.x_advance * h_scale,
						90.0,
						offset,
					)
				} else {
					// harfrust offsets already subtract the vertical origin (+Y up).
					let offset = [glyph.x_offset * h_scale, -glyph.y_offset * v_scale];
					(
						pen + offset[1],
						offset[0] + style.baseline_shift,
						-glyph.y_advance * v_scale,
						0.0,
						offset,
					)
				};
				glyphs.push(PendingGlyph {
					run: run_index,
					glyph_id: glyph.glyph_id,
					inline,
					cross,
					advance,
					rotation_deg: rotation,
					vertical_origin_offset: origin_offset,
					cluster,
				});
				pen += advance;
				glyph_index += 1;
			}
			let byte_range = cluster..cluster_end(cluster).max(cluster);
			let is_whitespace = text
				.get(byte_range.clone())
				.is_some_and(|slice| !slice.is_empty() && slice.chars().all(char::is_whitespace));
			clusters.push(PendingCluster {
				byte_range,
				glyphs: first_glyph..glyphs.len(),
				inline_pos: cluster_pen,
				inline_advance: pen - cluster_pen,
				is_whitespace,
			});
		}
	}

	// Tracking and manual kerning go between clusters, never after the last one of the line.
	let mut shift = 0.0_f32;
	let cluster_count = clusters.len();
	for (index, cluster) in clusters.iter_mut().enumerate() {
		cluster.inline_pos += shift;
		for glyph in &mut glyphs[cluster.glyphs.clone()] {
			glyph.inline += shift;
		}
		if index + 1 < cluster_count {
			let style = evaluated.style_at(cluster.byte_range.start);
			let size = sanitize_size(style.font_size);
			let kerning: f32 = evaluated
				.kerning_overrides
				.iter()
				.filter(|kerning| cluster.byte_range.contains(&kerning.byte_offset))
				.map(|kerning| kerning.value)
				.sum();
			let extra = (style.tracking + kerning) * size / 1000.0;
			cluster.inline_advance += extra;
			shift += extra;
		}
	}

	PendingLine {
		inline_length: pen + shift,
		shaped,
		glyphs,
		clusters,
		ascent,
		descent,
		font_size,
	}
}

/// Byte ranges of the lines of `text` (split at `\n`; a trailing `\r` is dropped).
fn line_ranges(text: &str) -> Vec<Range<usize>> {
	let mut ranges = Vec::new();
	let mut start = 0;
	for (index, _) in text.match_indices('\n') {
		ranges.push(trim_cr(text, start..index));
		start = index + 1;
	}
	ranges.push(trim_cr(text, start..text.len()));
	ranges
}

fn trim_cr(text: &str, range: Range<usize>) -> Range<usize> {
	if text[range.clone()].ends_with('\r') {
		range.start..range.end - 1
	} else {
		range
	}
}

/// Positive `(ascent, descent)` of `font` at `size` px.
fn font_extents(font: &ResolvedFontData, size: f32, spec: &FontSpec) -> (f32, f32) {
	let Some(font_ref) = font.font_ref() else {
		return (size * 0.8, size * 0.2);
	};
	let location = skrifa_location(&font_ref, &effective_variations(&font_ref, spec));
	let metrics = font_ref.metrics(Size::unscaled(), &location);
	let scale = size / f32::from(metrics.units_per_em.max(1));
	(metrics.ascent * scale, -metrics.descent * scale)
}

/// Ink bounds of a glyph in layer px (outline control box through the glyph transform).
pub fn glyph_ink_bounds(glyph: &LaidOutGlyph) -> Option<Rect> {
	if glyph.font_size <= 0.0 {
		return None;
	}
	let font = glyph.font_ref()?;
	let location = skrifa_location(&font, &glyph.variations);
	let outline = font.outline_glyphs().get(GlyphId::new(glyph.glyph_id))?;
	let mut pen = BoundsPen::default();
	outline
		.draw(DrawSettings::unhinted(Size::new(glyph.font_size), &location), &mut pen)
		.ok()?;
	let [min_x, min_y, max_x, max_y] = pen.bounds?;
	let transform = glyph.local_transform();
	// Outline +Y is up; layer +Y is down.
	let corners = [[min_x, -max_y], [max_x, -max_y], [max_x, -min_y], [min_x, -min_y]];
	Rect::from_points(corners.map(|corner| transform.apply(corner))).map(|rect| rect.expand(glyph.faux_bold))
}

/// Control-point bounds of an outline.
#[derive(Default)]
struct BoundsPen {
	bounds: Option<[f32; 4]>,
}

impl BoundsPen {
	fn add(&mut self, x: f32, y: f32) {
		self.bounds = Some(match self.bounds {
			None => [x, y, x, y],
			Some([min_x, min_y, max_x, max_y]) => [min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y)],
		});
	}
}

impl OutlinePen for BoundsPen {
	fn move_to(&mut self, x: f32, y: f32) {
		self.add(x, y);
	}

	fn line_to(&mut self, x: f32, y: f32) {
		self.add(x, y);
	}

	fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
		self.add(cx0, cy0);
		self.add(x, y);
	}

	fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
		self.add(cx0, cy0);
		self.add(cx1, cy1);
		self.add(x, y);
	}

	fn close(&mut self) {}
}

/// Grapheme and word numbering of the whole text, for animators and selection.
struct TextIndex {
	/// Start byte of every grapheme except newlines.
	graphemes: Vec<usize>,
	/// Start byte of every word.
	words: Vec<usize>,
}

impl TextIndex {
	fn new(text: &str) -> Self {
		let graphemes = text
			.grapheme_indices(true)
			.filter(|(_, grapheme)| !matches!(*grapheme, "\n" | "\r\n" | "\r"))
			.map(|(start, _)| start)
			.collect();

		// UAX #29 word segments; punctuation directly attached to a word joins it, whitespace
		// separates words.
		let mut words = Vec::new();
		let mut attached = false;
		for (start, segment) in text.split_word_bound_indices() {
			if segment.chars().all(char::is_whitespace) {
				attached = false;
			} else if segment.chars().any(char::is_alphanumeric) || !attached {
				words.push(start);
				attached = true;
			}
		}
		Self { graphemes, words }
	}

	fn grapheme_index(&self, byte: usize) -> usize {
		self.graphemes.partition_point(|start| *start <= byte).saturating_sub(1)
	}

	fn word_index(&self, byte: usize) -> usize {
		self.words.partition_point(|start| *start <= byte).saturating_sub(1)
	}

	fn word_count(&self) -> usize {
		self.words.len()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::document::TextDocument;
	use crate::model::font::OpenTypeFeatures;
	use crate::model::paragraph::LineHeightMode;
	use crate::model::rich_text::KerningOverride;
	use crate::model::style::TextOrientation;

	fn bundled() -> FontCatalog {
		FontCatalog::with_bundled_only()
	}

	fn layout(document: &TextDocument, catalog: &FontCatalog) -> TextLayout {
		layout_text(&document.evaluate(0.0), catalog)
	}

	fn horizontal(text: &str) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.paragraph.block_alignment = BlockAlign::FirstBaseline;
		document
	}

	fn close(a: f32, b: f32) -> bool {
		(a - b).abs() < 1e-3
	}

	#[test]
	fn basic_ascii_line() {
		let catalog = bundled();
		let result = layout(&horizontal("Hello"), &catalog);
		assert_eq!(result.lines.len(), 1);
		assert_eq!(result.glyphs.len(), 5);
		assert_eq!(result.clusters.len(), 5);
		assert!(!result.has_missing_font);
		assert!(result.glyphs.iter().all(|glyph| glyph.glyph_id != 0));
		for pair in result.glyphs.windows(2) {
			assert!(pair[1].x > pair[0].x);
			assert!(close(pair[1].y, 0.0) && close(pair[0].y, 0.0));
		}
		let line = &result.lines[0];
		assert!(close(line.baseline_or_center, 0.0));
		assert!(line.ascent > 0.0 && line.descent > 0.0);
		let [width, height] = result.size();
		assert!(close(width, line.inline_length));
		assert!(close(height, line.ascent + line.descent));
		assert_eq!(result.word_count, 1);
		assert!(!result.visual_bounds.is_empty());
		let graphemes: Vec<usize> = result.clusters.iter().map(|cluster| cluster.grapheme_index).collect();
		assert_eq!(graphemes, vec![0, 1, 2, 3, 4]);
	}

	#[test]
	fn multiple_lines_advance_downward() {
		let catalog = bundled();
		let mut document = horizontal("ab\ncd\n\nlast");
		document.paragraph.line_height = LineHeightMode::Fixed(60.0);
		document.paragraph.paragraph_spacing = 5.0;
		let result = layout(&document, &catalog);
		assert_eq!(result.lines.len(), 4);
		let baselines: Vec<f32> = result.lines.iter().map(|line| line.baseline_or_center).collect();
		assert!(close(baselines[0], 0.0));
		for pair in baselines.windows(2) {
			assert!(close(pair[1] - pair[0], 65.0), "{baselines:?}");
		}
		assert!(result.lines[2].cluster_range.is_empty());
		assert!(result.lines[2].ascent > 0.0, "empty lines keep a strut");
		assert_eq!(result.lines[1].byte_range, 3..5);
		assert_eq!(result.clusters[2].line_index, 1);
		assert_eq!(result.glyphs[2].line_index, 1);
		// Newlines are not counted as graphemes: "c" is the 3rd grapheme.
		assert_eq!(result.clusters[2].grapheme_index, 2);
		assert_eq!(result.word_count, 3);
	}

	#[test]
	fn inline_alignment() {
		let catalog = bundled();
		for (align, expected) in [
			(TextAlign::Start, 0.0_f32),
			(TextAlign::Center, -0.5),
			(TextAlign::End, -1.0),
		] {
			let mut document = horizontal("wide line\nab");
			document.paragraph.alignment = align;
			let result = layout(&document, &catalog);
			for line in &result.lines {
				assert!(close(line.inline_start, expected * line.inline_length), "{align:?}");
				assert!(close(line.bounds.min_x, line.inline_start));
				let first = &result.glyphs[line.glyph_range.start];
				assert!(first.x >= line.inline_start - 1e-3);
			}
		}
	}

	#[test]
	fn block_alignment() {
		let catalog = bundled();
		let lay_text = |text: &str, block: BlockAlign| {
			let mut document = TextDocument::new(text);
			document.paragraph.block_alignment = block;
			layout(&document, &catalog)
		};
		let lay = |block: BlockAlign| lay_text("one\ntwo", block);
		let start = lay(BlockAlign::Start);
		assert!(close(start.layout_bounds.min_y, 0.0));
		let center = lay(BlockAlign::Center);
		assert!(close(center.layout_bounds.center()[1], 0.0));
		let end = lay(BlockAlign::End);
		assert!(close(end.layout_bounds.max_y, 0.0));
		let baseline = lay(BlockAlign::FirstBaseline);
		assert!(close(baseline.lines[0].baseline_or_center, 0.0));
		assert!(close(baseline.origin_offset[1], 0.0));
		assert!(close(start.origin_offset[1], start.lines[0].ascent));

		// Start stays pinned when more lines are added.
		let longer = lay_text("one\ntwo\nthree", BlockAlign::Start);
		assert!(close(
			longer.lines[0].baseline_or_center,
			start.lines[0].baseline_or_center
		));
	}

	#[test]
	fn area_box_is_centered_on_the_origin() {
		let catalog = bundled();
		let mut document = TextDocument::new("ab");
		document.paragraph.box_mode = BoxMode::Area {
			width: 400.0,
			height: 200.0,
			overflow: crate::model::paragraph::OverflowMode::Visible,
		};
		document.paragraph.block_alignment = BlockAlign::Start;
		let result = layout(&document, &catalog);
		assert_eq!(result.size(), [400.0, 200.0]);
		assert!(close(result.layout_bounds.min_x, -200.0));
		assert!(close(result.lines[0].inline_start, -200.0));
		assert!(close(result.lines[0].bounds.min_y, -100.0));
	}

	#[test]
	fn no_trailing_tracking() {
		let catalog = bundled();
		let plain = layout(&horizontal("abc"), &catalog);
		let mut document = horizontal("abc");
		document.default_style.tracking = 100.0;
		let tracked = layout(&document, &catalog);
		let tracking_px = 100.0 * 48.0 / 1000.0;
		// Two gaps for three clusters, not three.
		assert!(close(
			tracked.lines[0].inline_length,
			plain.lines[0].inline_length + 2.0 * tracking_px
		));
		assert!(close(tracked.glyphs[2].x, plain.glyphs[2].x + 2.0 * tracking_px));
		let last = tracked.clusters.last().unwrap();
		assert!(close(
			last.inline_pos + last.inline_advance,
			tracked.lines[0].inline_length
		));
	}

	#[test]
	fn kerning_overrides_shift_following_glyphs() {
		let catalog = bundled();
		let plain = layout(&horizontal("abcd"), &catalog);
		let mut document = horizontal("abcd");
		document.kerning_overrides.push(KerningOverride::new(1, -200.0));
		let kerned = layout(&document, &catalog);
		let shift = -200.0 * 48.0 / 1000.0;
		assert!(close(kerned.glyphs[1].x, plain.glyphs[1].x));
		assert!(close(kerned.glyphs[2].x, plain.glyphs[2].x + shift));
		assert!(close(kerned.glyphs[3].x, plain.glyphs[3].x + shift));
	}

	fn advances(text: &str, features: OpenTypeFeatures, family: &str, catalog: &FontCatalog) -> Vec<f32> {
		let mut document = horizontal(text);
		document.default_style.font = FontSpec::new(family);
		document.default_style.features = features;
		layout(&document, catalog)
			.glyphs
			.iter()
			.map(|glyph| glyph.advance)
			.collect()
	}

	#[test]
	fn opentype_features_toggle() {
		let catalog = bundled();
		let on = OpenTypeFeatures::default();
		let off = OpenTypeFeatures {
			kerning: false,
			ligatures: false,
			..OpenTypeFeatures::default()
		};
		// Kerning: "AV" tightens with `kern` in Inter / Rubik.
		let kerned: f32 = advances("AVAV", on, "Inter", &catalog).iter().sum();
		let unkerned: f32 = advances("AVAV", off, "Inter", &catalog).iter().sum();
		assert!(kerned < unkerned, "kern {kerned} vs {unkerned}");

		// Tabular figures: every digit gets the same advance.
		let tabular = OpenTypeFeatures {
			tabular_figures: true,
			..OpenTypeFeatures::default()
		};
		let digits = advances("1234567890", tabular, "Inter", &catalog);
		assert!(digits.windows(2).all(|pair| close(pair[0], pair[1])), "{digits:?}");

		// `palt` on fonts without it shapes cleanly.
		let palt = OpenTypeFeatures {
			proportional_metrics: true,
			..OpenTypeFeatures::default()
		};
		assert_eq!(advances("abc", palt, "Rubik", &catalog).len(), 3);
	}

	#[test]
	fn palt_tightens_japanese_with_a_system_font() {
		let catalog = FontCatalog::global();
		let Some(font) = catalog.resolve_for_char('あ', &FontSpec::default()) else {
			return;
		};
		let has_palt = font.font_ref().is_some_and(|font| {
			use skrifa::raw::TableProvider;
			font.gpos()
				.ok()
				.and_then(|gpos| gpos.feature_list().ok())
				.is_some_and(|list| {
					list.feature_records()
						.iter()
						.any(|record| record.feature_tag().to_be_bytes() == *b"palt")
				})
		});
		if !has_palt {
			return;
		}
		let palt = OpenTypeFeatures {
			proportional_metrics: true,
			..OpenTypeFeatures::default()
		};
		let tight: f32 = advances("「あ」、", palt, "Rubik", catalog).iter().sum();
		let solid: f32 = advances("「あ」、", OpenTypeFeatures::default(), "Rubik", catalog)
			.iter()
			.sum();
		assert!(tight < solid, "palt {tight} vs {solid}");
	}

	#[test]
	fn mixed_script_fallback() {
		let catalog = FontCatalog::global();
		let result = layout(&horizontal("Hello 日本語"), catalog);
		if catalog.resolve_for_char('日', &FontSpec::default()).is_none() {
			assert!(result.has_missing_font);
			return;
		}
		assert!(!result.has_missing_font);
		assert!(result.glyphs.iter().all(|glyph| glyph.glyph_id != 0));
		let latin = &result.glyphs[0].font_key;
		let cjk = &result.glyphs.last().unwrap().font_key;
		assert_ne!(latin, cjk);
		// The space stays with the Latin run.
		assert_eq!(&result.glyphs[5].font_key, latin);
		for pair in result.glyphs.windows(2) {
			assert!(pair[1].x > pair[0].x);
		}
	}

	fn vertical(text: &str) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.block_alignment = BlockAlign::Start;
		document
	}

	#[test]
	fn vertical_lines_advance_leftward() {
		let catalog = bundled();
		let result = layout(&vertical("abc\ndef"), &catalog);
		assert_eq!(result.writing_mode, WritingMode::VerticalRl);
		assert_eq!(result.lines.len(), 2);
		assert!(result.lines[1].bounds.max_x < result.lines[0].bounds.min_x);
		// BlockAlign::Start pins the right edge of the first line to the origin.
		assert!(close(result.lines[0].bounds.max_x, 0.0));
		for line in &result.lines {
			let glyphs = &result.glyphs[line.glyph_range.clone()];
			for pair in glyphs.windows(2) {
				assert!(pair[1].y > pair[0].y, "inline advances downward");
			}
		}
		assert!(result.layout_bounds.height() > 0.0 && result.layout_bounds.width() > 0.0);
	}

	#[test]
	fn vertical_orientation_modes() {
		let catalog = bundled();
		let mixed = layout(&vertical("AB"), &catalog);
		assert!(mixed.glyphs.iter().all(|glyph| glyph.rotation_deg == 90.0));
		assert!(mixed.glyphs.iter().all(|glyph| !glyph.is_vertical_origin));

		let mut document = vertical("AB");
		document.default_style.text_orientation = TextOrientation::Upright;
		let upright = layout(&document, &catalog);
		assert!(upright.glyphs.iter().all(|glyph| glyph.rotation_deg == 0.0));
		assert!(upright.glyphs.iter().all(|glyph| glyph.is_vertical_origin));
		// Upright glyphs are centered on the line axis: origin at -advance_width / 2.
		let line_axis = -upright.lines[0].baseline_or_center;
		for glyph in &upright.glyphs {
			assert!(glyph.x < line_axis);
			assert!(glyph.vertical_origin_offset[0] < 0.0);
		}
		assert!(upright.glyphs[1].y > upright.glyphs[0].y);
	}

	#[test]
	fn vertical_mixed_keeps_japanese_upright() {
		let catalog = FontCatalog::global();
		if catalog.resolve_for_char('日', &FontSpec::default()).is_none() {
			return;
		}
		let result = layout(&vertical("日本A1"), catalog);
		assert_eq!(result.glyphs.len(), 4);
		assert!(
			result.glyphs[..2]
				.iter()
				.all(|glyph| glyph.rotation_deg == 0.0 && glyph.is_vertical_origin)
		);
		assert!(result.glyphs[2..].iter().all(|glyph| glyph.rotation_deg == 90.0));
		for pair in result.glyphs.windows(2) {
			assert!(pair[1].y > pair[0].y);
		}
		// Upright CJK glyphs sit left of the axis by half their width, ink spans the axis.
		let axis = -result.lines[0].baseline_or_center;
		let ink = glyph_ink_bounds(&result.glyphs[0]).unwrap();
		assert!(ink.min_x < axis && ink.max_x > axis);
	}

	#[test]
	fn empty_text_has_a_line() {
		let catalog = bundled();
		let result = layout(&TextDocument::new(""), &catalog);
		assert_eq!(result.lines.len(), 1);
		assert!(result.glyphs.is_empty());
		assert!(result.size()[1] > 0.0);
		assert_eq!(result.size()[0], 0.0);
		assert_eq!(result.word_count, 0);
	}

	#[test]
	fn rect_helpers() {
		let a = Rect::new(0.0, 0.0, 10.0, 20.0);
		let b = Rect::new(5.0, -5.0, 15.0, 5.0);
		assert_eq!(a.union(&b), Rect::new(0.0, -5.0, 15.0, 20.0));
		assert_eq!(a.center(), [5.0, 10.0]);
		assert_eq!(a.expand(1.0), Rect::new(-1.0, -1.0, 11.0, 21.0));
		assert!(Rect::new(0.0, 0.0, 0.0, 10.0).is_empty());
		assert!(!a.is_empty());
		assert_eq!(
			Rect::from_points([[1.0, 2.0], [-1.0, 4.0]]),
			Some(Rect::new(-1.0, 2.0, 1.0, 4.0))
		);
	}

	#[test]
	fn word_indices() {
		let index = TextIndex::new("Hello, world  foo");
		assert_eq!(index.word_count(), 3);
		assert_eq!(index.word_index(0), 0);
		assert_eq!(index.word_index(5), 0, "comma joins the word");
		assert_eq!(index.word_index(6), 0, "space belongs to the previous word");
		assert_eq!(index.word_index(7), 1);
		assert_eq!(index.word_index(14), 2);
	}
}
