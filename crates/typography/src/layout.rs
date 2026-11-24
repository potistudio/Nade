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
//!
//! Text is split into paragraphs at hard line breaks (`\n`, `\r\n`, `\r`, `U+2028`, `U+2029`).
//! In area text every paragraph wraps at the box's inline extent (`width` horizontally, `height`
//! vertically): UAX #14 break opportunities restricted by Japanese kinsoku (禁則) rules, with
//! push-out (追い出し) and hanging punctuation (ぶら下げ; not with [`OverflowMode::Clip`], whose
//! clip would erase the hanging mark), or at any grapheme boundary for
//! [`LineBreakMode::Anywhere`]. A word wider than the box is broken at grapheme boundaries, so
//! every line holds at least one cluster.
//!
//! Horizontal text is bidirectional (UAX #9): every paragraph gets one base direction (its first
//! strong character), which every wrapped line keeps. [`TextAlign::Start`] / [`TextAlign::End`]
//! follow it (right / left for right-to-left paragraphs). Tracking is uniform space between
//! visually adjacent clusters; manual kerning goes after a cluster in logical order (on the left
//! of a right-to-left cluster).
//!
//! In vertical text a tate-chu-yoko (縦中横) unit is shaped horizontally and set upright inside
//! one em of the column (`font_size · vertical_scale` along the line): centered on the line
//! axis, its ascent / descent centered in the slot, compressed horizontally (down to
//! [`MIN_TATE_CHU_YOKO_COMPRESS`]) when wider than `font_size · horizontal_scale`. A unit is never
//! split by line wrapping. Each of its clusters keeps its own byte range and a horizontal slice
//! of the slot as bounds.

use std::ops::Range;

use skrifa::instance::Size;
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use unicode_linebreak::linebreaks;
use unicode_segmentation::UnicodeSegmentation;

use nade_core::Affine;

use crate::font_catalog::{FontBytes, FontCatalog, FontKey, ResolvedFontData};
use crate::model::document::EvaluatedText;
use crate::model::font::{FontSpec, FontVariationAxisValue};
use crate::model::paragraph::{
	BlockAlign, BoxMode, LineBreakMode, LineHeightMode, OverflowMode, ParagraphStyle, TextAlign, WritingMode,
};
use crate::model::style::TextDecoration;
pub use crate::shaper::GlyphOrientation;
use crate::shaper::{
	ParagraphBidi, ShapeContext, ShapedLine, StyleTable, effective_variations, sanitize_size, shape_line,
	skrifa_location,
};

/// Smallest horizontal compression applied to fit a tate-chu-yoko unit into one em.
pub const MIN_TATE_CHU_YOKO_COMPRESS: f32 = 0.4;
/// Smallest uniform scale [`OverflowMode::ShrinkToFit`] applies.
pub const MIN_SHRINK_SCALE: f32 = 0.1;
/// Binary search steps of [`OverflowMode::ShrinkToFit`] (precision ≈ 0.9 / 2¹²).
const SHRINK_ITERATIONS: usize = 12;
/// Slack for fit comparisons, px.
const FIT_EPSILON: f32 = 1e-3;

/// Cannot start a line (行頭禁則文字), plus ASCII closing punctuation.
const KINSOKU_START: &str = "、。，．・：；？！）」』】〉》〕｝］ぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶー〜‐–—…‥々ゝゞヽヾ゛゜’”.,:;?!)]}";
/// Cannot end a line (行末禁則文字), plus ASCII opening brackets.
const KINSOKU_END: &str = "（「『【〈《〔｛［‘“([{";
/// Punctuation that may hang past the line end (ぶら下げ).
const HANGING_PUNCTUATION: &str = "、。，．";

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
	/// Advance along the line's inline axis, px (scales applied, tracking excluded). For
	/// tate-chu-yoko glyphs: the (compressed) horizontal advance inside the unit.
	pub advance: f32,
	/// Clockwise, degrees. `90.0` for sideways glyphs in vertical text.
	pub rotation_deg: f32,
	/// How the glyph stands in its line.
	pub orientation: GlyphOrientation,
	/// `[horizontal_scale, vertical_scale]` in the glyph's own (unrotated) frame. The
	/// horizontal factor includes the compression of a tate-chu-yoko unit.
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
	/// (vertical text; for tate-chu-yoko glyphs the pen point is the start of the unit's slot).
	/// `[0, 0]` in horizontal text.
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
			.field("orientation", &self.orientation)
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
	/// Right-to-left run (BiDi): the cluster's logical start is its right edge.
	pub is_rtl: bool,
	/// Orientation of the cluster's glyphs.
	pub orientation: GlyphOrientation,
	/// Line box slice of the cluster (inline advance × line ascent/descent, grown by the
	/// cluster's baseline shift), layer px. Tate-chu-yoko clusters: their horizontal slice of the
	/// unit × the unit's one-em slot.
	pub bounds: Rect,
	/// Middle of the advance on the baseline (horizontal) / center axis (vertical), layer px.
	/// Tate-chu-yoko clusters: center of `bounds`.
	pub anchor_point: [f32; 2],
	/// Indices into [`TextLayout::glyphs`].
	pub glyph_range: Range<usize>,
	/// Start along the inline axis, relative to the line start. Every cluster of a
	/// tate-chu-yoko unit starts at the unit's slot.
	pub inline_pos: f32,
	/// Advance including tracking (on the cluster's visual right / +inline side), manual kerning
	/// (after the cluster in logical order: on its left for right-to-left clusters) and
	/// justification space after the cluster.
	/// In a tate-chu-yoko unit the first cluster carries the slot, the others only what follows
	/// the unit (last cluster) or nothing.
	pub inline_advance: f32,
	/// Style font size of the cluster (after [`OverflowMode::ShrinkToFit`] scaling), px.
	pub font_size: f32,
	/// Underline / strikethrough of the cluster's style.
	pub decoration: TextDecoration,
}

impl LaidOutCluster {
	pub fn is_tate_chu_yoko(&self) -> bool {
		self.orientation == GlyphOrientation::TateChuYoko
	}
}

/// One line: a `\n`-delimited paragraph, or a soft-wrapped part of one (area text).
#[derive(Debug, Clone, PartialEq)]
pub struct LaidOutLine {
	pub line_index: usize,
	/// Index of the `\n`-delimited paragraph the line belongs to.
	pub paragraph_index: usize,
	/// The line ends its paragraph (explicit newline or end of text) rather than at a soft wrap.
	pub is_hard_break_end: bool,
	/// Bytes in [`EvaluatedText::text`], without the line break.
	pub byte_range: Range<usize>,
	/// The line's paragraph has a right-to-left base direction (horizontal text only).
	pub is_rtl: bool,
	/// Indices into [`TextLayout::clusters`], in visual order.
	pub cluster_range: Range<usize>,
	pub glyph_range: Range<usize>,
	/// Block coordinate of the baseline (horizontal) or center axis (vertical).
	pub baseline_or_center: f32,
	/// Inline coordinate where the line starts (after alignment).
	pub inline_start: f32,
	/// Inline length (no trailing tracking; trailing spaces and hanging punctuation included).
	pub inline_length: f32,
	/// Extent towards the block start (above the baseline / right of the axis), px. Font
	/// metrics only; baseline shifts are reflected in `bounds`.
	pub ascent: f32,
	/// Extent towards the block end (below the baseline / left of the axis), px.
	pub descent: f32,
	/// Line box (including baseline-shifted clusters), layer px.
	pub bounds: Rect,
}

/// Positioned text, ready for rasterization, hit testing and animators.
#[derive(Debug, Clone)]
pub struct TextLayout {
	pub writing_mode: WritingMode,
	/// Byte length of the laid out text (caret offsets range over `0..=text_len`).
	pub text_len: usize,
	pub lines: Vec<LaidOutLine>,
	/// Line by line, in visual order inside each line.
	pub clusters: Vec<LaidOutCluster>,
	pub glyphs: Vec<LaidOutGlyph>,
	pub word_count: usize,
	/// Union of line boxes (point text) or the area box (area text).
	pub layout_bounds: Rect,
	/// Cheap visual extent: union of the boxes of non-whitespace clusters, grown by faux bold;
	/// `layout_bounds` when nothing is drawn. No glyph outline is read to compute it; see
	/// [`TextLayout::compute_ink_bounds`] for exact ink bounds.
	pub visual_bounds: Rect,
	/// Physical translation applied for block alignment (logical block offset mapped to x / y).
	pub origin_offset: [f32; 2],
	/// A requested font was not found or some character is drawn as `.notdef`.
	pub has_missing_font: bool,
	/// Area text with [`OverflowMode::Clip`]: drawing is limited to this rect (the area box).
	pub clip_rect: Option<Rect>,
	/// Uniform scale applied by [`OverflowMode::ShrinkToFit`]; `1.0` when not shrunk.
	pub shrink_scale: f32,
}

impl TextLayout {
	/// `[width, height]` of [`TextLayout::layout_bounds`].
	pub fn size(&self) -> [f32; 2] {
		[self.layout_bounds.width(), self.layout_bounds.height()]
	}

	/// Exact union of glyph ink bounds (reads every glyph outline); `visual_bounds` when
	/// nothing has ink.
	pub fn compute_ink_bounds(&self) -> Rect {
		self.glyphs
			.iter()
			.filter_map(glyph_ink_bounds)
			.reduce(|a, b| a.union(&b))
			.unwrap_or(self.visual_bounds)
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
	orientation: GlyphOrientation,
	/// Tate-chu-yoko horizontal compression (`1.0` otherwise).
	compress: f32,
	vertical_origin_offset: [f32; 2],
	cluster: usize,
}

/// Tate-chu-yoko part of a [`PendingCluster`].
#[derive(Debug, Clone, Copy)]
struct TcySlice {
	/// Horizontal extent of the cluster relative to the line axis (+X right), baseline shift
	/// excluded.
	cross: (f32, f32),
	/// Inline length of the unit's slot (starting at the cluster's `inline_pos`).
	slot: f32,
	/// Last cluster of its unit (a line may break after it).
	unit_end: bool,
}

struct PendingCluster {
	byte_range: Range<usize>,
	glyphs: Range<usize>,
	inline_pos: f32,
	inline_advance: f32,
	/// Manual kerning included in `inline_advance` on the cluster's visual leading (−inline) side,
	/// before its ink (right-to-left clusters).
	space_before: f32,
	/// Tracking and manual kerning included in `inline_advance` on the cluster's visual trailing
	/// (+inline) side (no tracking after the line's visually last cluster).
	space_after: f32,
	/// Tracking the cluster puts before its visual neighbour, px, wherever it ends up on a line
	/// (`space_after` drops it for the line's visually last cluster). Line breaking adds it
	/// between the cluster and its logical successor: the gap count of a line is the same in
	/// either visual order.
	tracking_gap: f32,
	/// Manual kerning between the cluster and its logical successor, px, wherever it ends up on
	/// a line (`space_before` / `space_after` drop it for the line's logical last cluster).
	manual_kerning: f32,
	is_whitespace: bool,
	is_rtl: bool,
	/// Font extents of the cluster's run (towards the block start / end), baseline shift excluded.
	ascent: f32,
	descent: f32,
	/// Baseline shift towards the block start, px.
	shift: f32,
	/// Style font size, for `LineHeightMode::Auto`.
	font_size: f32,
	orientation: GlyphOrientation,
	tcy: Option<TcySlice>,
}

impl PendingCluster {
	/// No line break, tracking or justification space may follow the cluster: it is inside a
	/// tate-chu-yoko unit.
	fn continues_unit(&self) -> bool {
		self.tcy.is_some_and(|tcy| !tcy.unit_end)
	}

	/// Block extents `(towards start, towards end)` including the baseline shift.
	fn shifted_extents(&self) -> (f32, f32) {
		(self.ascent + self.shift, self.descent - self.shift)
	}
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
	missing_font: bool,
}

/// A line of the final layout before block positioning.
struct LineSlot {
	line: PendingLine,
	paragraph_index: usize,
	hard_end: bool,
	/// Clusters starting at or after this byte hang past the line end (trailing spaces of soft
	/// wraps, hanging punctuation): excluded from alignment and justification.
	hang_from: usize,
}

/// A hard-break-delimited paragraph shaped as a single line.
struct Paragraph {
	range: Range<usize>,
	line: PendingLine,
	/// UAX #9 levels resolved once over the whole paragraph (`None` in vertical text); wrapped
	/// lines take their slice instead of resolving their text from scratch.
	bidi: Option<ParagraphBidi>,
	/// Indices into `line.clusters`, in logical (byte) order.
	logical: Vec<usize>,
}

/// One wrapped line of a paragraph.
#[derive(Debug, Clone, PartialEq)]
struct WrapLine {
	/// Indices into [`Paragraph::logical`].
	clusters: Range<usize>,
	byte_range: Range<usize>,
	hang_from: usize,
	hard_end: bool,
	/// A word had to be broken (or a single cluster is wider than the line).
	overflow: bool,
}

/// Area box extents in logical axes.
#[derive(Debug, Clone, Copy)]
struct AreaBox {
	inline: f32,
	block: f32,
	overflow: OverflowMode,
}

impl AreaBox {
	fn new(paragraph: &ParagraphStyle) -> Option<Self> {
		let BoxMode::Area {
			width,
			height,
			overflow,
		} = paragraph.box_mode
		else {
			return None;
		};
		let clean = |value: f32| if value.is_finite() { value.max(0.0) } else { 0.0 };
		let (width, height) = (clean(width), clean(height));
		let (inline, block) = if paragraph.writing_mode.is_vertical() {
			(height, width)
		} else {
			(width, height)
		};
		Some(Self {
			inline,
			block,
			overflow,
		})
	}

	/// Inline limit lines wrap at, `None` when the box has no inline extent.
	fn wrap_limit(&self) -> Option<f32> {
		(self.inline > 0.0).then_some(self.inline)
	}
}

/// Lays out `evaluated` with fonts from `catalog`.
///
/// Never reads glyph outlines (see [`TextLayout::compute_ink_bounds`]).
pub fn layout_text(evaluated: &EvaluatedText, catalog: &FontCatalog) -> TextLayout {
	let mut context = ShapeContext::new(catalog);
	let area = AreaBox::new(&evaluated.paragraph);
	let styles = StyleTable::new(evaluated);
	let paragraphs = shape_paragraphs(evaluated, &styles, &mut context);

	if let Some(area) = area
		&& area.overflow == OverflowMode::ShrinkToFit
		&& area.inline > 0.0
		&& area.block > 0.0
	{
		let scale = shrink_scale(&evaluated.text, &paragraphs, &evaluated.paragraph, area);
		if scale < 1.0 {
			let scaled = scale_evaluated(evaluated, scale);
			let styles = StyleTable::new(&scaled);
			let paragraphs = shape_paragraphs(&scaled, &styles, &mut context);
			let mut layout = build_layout(&scaled, &styles, &mut context, paragraphs, Some(area));
			layout.shrink_scale = scale;
			return layout;
		}
	}
	build_layout(evaluated, &styles, &mut context, paragraphs, area)
}

fn shape_paragraphs(evaluated: &EvaluatedText, styles: &StyleTable, context: &mut ShapeContext<'_>) -> Vec<Paragraph> {
	let vertical = evaluated.paragraph.writing_mode.is_vertical();
	line_ranges(&evaluated.text)
		.into_iter()
		.map(|range| {
			let bidi = (!vertical).then(|| ParagraphBidi::new(&evaluated.text[range.clone()]));
			let levels = bidi.as_ref().map(|bidi| bidi.line_levels(0..range.len()));
			let paragraph_bidi = bidi.as_ref().zip(levels.as_deref());
			let line = build_line(
				evaluated,
				styles,
				context,
				range.clone(),
				paragraph_bidi.map(|(bidi, levels)| (levels, bidi.base_level)),
				vertical,
			);
			let mut logical: Vec<usize> = (0..line.clusters.len()).collect();
			logical.sort_by_key(|index| line.clusters[*index].byte_range.start);
			Paragraph {
				range,
				bidi,
				line,
				logical,
			}
		})
		.collect()
}

/// Shapes and places `range` (no line break) as one line of a paragraph with the paragraph's
/// resolved bidi levels of the line and its base level (`None`: resolved from the line alone);
/// empty lines get a strut.
fn build_line(
	evaluated: &EvaluatedText,
	styles: &StyleTable,
	context: &mut ShapeContext<'_>,
	range: Range<usize>,
	paragraph_bidi: Option<(&[unicode_bidi::Level], unicode_bidi::Level)>,
	vertical: bool,
) -> PendingLine {
	let shaped = shape_line(evaluated, styles, range.clone(), paragraph_bidi, context);
	let mut line = place_line(shaped, evaluated, vertical);
	if line.shaped.runs.is_empty() {
		// Empty line: a strut from the style the line would be typed in.
		let style = styles.style_at(range.start);
		let font = context.resolve_font(&style.font);
		line.missing_font |= font.is_missing;
		let size = sanitize_size(style.font_size);
		let (ascent, descent) = if vertical {
			(size * 0.5, size * 0.5)
		} else {
			let scale = sanitize_scale(style.vertical_scale);
			let (ascent, descent) = font_extents(&font.data, size, &style.font);
			(ascent * scale, descent * scale)
		};
		line.ascent = ascent;
		line.descent = descent;
		line.font_size = size;
	}
	line
}

fn build_layout(
	evaluated: &EvaluatedText,
	styles: &StyleTable,
	context: &mut ShapeContext<'_>,
	paragraphs: Vec<Paragraph>,
	area: Option<AreaBox>,
) -> TextLayout {
	let text = evaluated.text.as_str();
	let paragraph = &evaluated.paragraph;
	let mode = paragraph.writing_mode;
	let vertical = mode.is_vertical();
	let index = TextIndex::new(text);
	let wrap_limit = area.and_then(|area| area.wrap_limit());
	// A clipped box would erase punctuation hanging past its edge: wrap it inside instead.
	let hanging = area.is_none_or(|area| area.overflow != OverflowMode::Clip);

	// Wrap paragraphs into lines; wrapped lines are reshaped on their own (BiDi reordering and
	// contextual shaping are per line, with the paragraph's base direction).
	let mut slots: Vec<LineSlot> = Vec::with_capacity(paragraphs.len());
	for (paragraph_index, shaped) in paragraphs.into_iter().enumerate() {
		let wraps = match wrap_limit {
			Some(limit) => wrap_paragraph(text, &shaped, limit, paragraph.line_break, hanging),
			None => vec![whole_paragraph(&shaped)],
		};
		if let [only] = wraps.as_slice() {
			slots.push(LineSlot {
				hang_from: only.hang_from,
				hard_end: true,
				paragraph_index,
				line: shaped.line,
			});
			continue;
		}
		for wrap in wraps {
			// The paragraph's levels of this line (rule L1 applied at its own end).
			let levels = shaped.bidi.as_ref().map(|bidi| {
				let start = wrap.byte_range.start - shaped.range.start;
				bidi.line_levels(start..start + wrap.byte_range.len())
			});
			let paragraph_bidi = shaped.bidi.as_ref().zip(levels.as_deref());
			slots.push(LineSlot {
				line: build_line(
					evaluated,
					styles,
					context,
					wrap.byte_range.clone(),
					paragraph_bidi.map(|(bidi, levels)| (levels, bidi.base_level)),
					vertical,
				),
				paragraph_index,
				hard_end: wrap.hard_end,
				hang_from: wrap.hang_from,
			});
		}
	}

	// Justification: soft-wrapped lines of area text stretch to the box's inline extent.
	if paragraph.alignment == TextAlign::Justify
		&& let Some(limit) = wrap_limit
	{
		for slot in slots.iter_mut().filter(|slot| !slot.hard_end) {
			justify_line(&mut slot.line, slot.hang_from, limit, text);
		}
	}

	// Block positions: first line at 0, then line pitch (+ paragraph spacing after a paragraph).
	let mut blocks = Vec::with_capacity(slots.len());
	let mut block = 0.0_f32;
	for (line_index, slot) in slots.iter().enumerate() {
		if line_index > 0 {
			block += line_pitch(paragraph, slot.line.font_size, slots[line_index - 1].hard_end);
		}
		blocks.push(block);
	}
	let (first, last) = (&slots[0].line, &slots[slots.len() - 1].line);
	let first_top = blocks[0] - first.ascent;
	let last_bottom = blocks[blocks.len() - 1] + last.descent;

	// Anchored on the first line's top (Start), the first baseline (FirstBaseline) or the last
	// line's bottom (End), so adding lines never moves the anchored edge.
	let block_offset = match area {
		None => match paragraph.block_alignment {
			BlockAlign::Start => -first_top,
			BlockAlign::Center => -(first_top + last_bottom) * 0.5,
			BlockAlign::End => -last_bottom,
			BlockAlign::FirstBaseline => -blocks[0],
		},
		Some(area) => match paragraph.block_alignment {
			BlockAlign::Start | BlockAlign::FirstBaseline => -area.block * 0.5 - first_top,
			BlockAlign::Center => -(first_top + last_bottom) * 0.5,
			BlockAlign::End => area.block * 0.5 - last_bottom,
		},
	};
	let physical = |inline: f32, block: f32| -> [f32; 2] { if vertical { [-block, inline] } else { [inline, block] } };
	let logical_rect = |inline: Range<f32>, block: Range<f32>| -> Rect {
		if vertical {
			Rect::new(-block.end, inline.start, -block.start, inline.end)
		} else {
			Rect::new(inline.start, block.start, inline.end, block.end)
		}
	};

	let mut lines = Vec::with_capacity(slots.len());
	let mut clusters = Vec::new();
	let mut glyphs: Vec<LaidOutGlyph> = Vec::new();
	let mut layout_bounds: Option<Rect> = None;
	let mut visual_bounds: Option<Rect> = None;
	let mut has_missing_font = false;
	for (line_index, (slot, block)) in slots.into_iter().zip(blocks).enumerate() {
		let line = slot.line;
		has_missing_font |= line.missing_font;
		let baseline = block + block_offset;
		let (content_start, content_end) = content_extent(&line, slot.hang_from);
		// Start / End are logical: the right / left edge in a right-to-left paragraph.
		let rtl = line.shaped.is_rtl;
		let to_left = match paragraph.alignment {
			TextAlign::Start | TextAlign::Justify => Some(!rtl),
			TextAlign::End => Some(rtl),
			TextAlign::Center => None,
		};
		let inline_start = match (area, to_left) {
			(None, Some(true)) => -content_start,
			(Some(area), Some(true)) => -area.inline * 0.5 - content_start,
			(_, None) => -(content_start + content_end) * 0.5,
			(None, Some(false)) => -content_end,
			(Some(area), Some(false)) => area.inline * 0.5 - content_end,
		};
		let line_block = baseline - line.ascent..baseline + line.descent;
		let mut line_bounds = logical_rect(inline_start..inline_start + line.inline_length, line_block.clone());

		let cluster_start = clusters.len();
		let glyph_start = glyphs.len();
		for pending_cluster in &line.clusters {
			let cluster_index = clusters.len();
			let first_glyph = glyphs.len();
			let mut faux_bold = 0.0_f32;
			for pending_glyph in &line.glyphs[pending_cluster.glyphs.clone()] {
				let run = &line.shaped.runs[pending_glyph.run];
				let style = &run.style;
				let [x, y] = if vertical {
					[-baseline + pending_glyph.cross, inline_start + pending_glyph.inline]
				} else {
					[inline_start + pending_glyph.inline, baseline + pending_glyph.cross]
				};
				let glyph_bold = finite_or(style.faux_bold, 0.0).max(0.0);
				faux_bold = faux_bold.max(glyph_bold);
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
					orientation: pending_glyph.orientation,
					scale_xy: [
						sanitize_scale(style.horizontal_scale) * pending_glyph.compress,
						sanitize_scale(style.vertical_scale),
					],
					faux_bold: glyph_bold,
					faux_italic: finite_or(style.faux_italic, 0.0),
					cluster_index,
					line_index,
					fill_color: style.fill_color,
					is_vertical_origin: vertical && run.vertical,
					vertical_origin_offset: pending_glyph.vertical_origin_offset,
				});
				debug_assert_eq!(pending_glyph.cluster, pending_cluster.byte_range.start);
			}
			let inline = inline_start + pending_cluster.inline_pos;
			let (bounds, anchor_point) = match pending_cluster.tcy {
				Some(tcy) => {
					// Vertical text only: block axis = -x.
					let axis = -baseline + pending_cluster.shift;
					let (left, right) = tcy.cross;
					let bounds = Rect::new(axis + left, inline, axis + right, inline + tcy.slot);
					(bounds, bounds.center())
				}
				None => {
					let (ascent, descent) = pending_cluster.shifted_extents();
					let cluster_block = baseline - line.ascent.max(ascent)..baseline + line.descent.max(descent);
					let bounds = logical_rect(inline..inline + pending_cluster.inline_advance, cluster_block);
					(
						bounds,
						physical(inline + pending_cluster.inline_advance * 0.5, baseline),
					)
				}
			};
			line_bounds = line_bounds.union(&bounds);
			if !pending_cluster.is_whitespace && !pending_cluster.glyphs.is_empty() {
				let ink = bounds.expand(faux_bold);
				visual_bounds = Some(visual_bounds.map_or(ink, |visual| visual.union(&ink)));
			}
			let byte = pending_cluster.byte_range.start;
			let style = styles.style_at(byte);
			clusters.push(LaidOutCluster {
				byte_range: pending_cluster.byte_range.clone(),
				grapheme_index: index.grapheme_index(byte),
				word_index: index.word_index(byte),
				line_index,
				is_whitespace: pending_cluster.is_whitespace,
				is_rtl: pending_cluster.is_rtl,
				orientation: pending_cluster.orientation,
				bounds,
				anchor_point,
				glyph_range: first_glyph..glyphs.len(),
				inline_pos: pending_cluster.inline_pos,
				inline_advance: pending_cluster.inline_advance,
				font_size: sanitize_size(style.font_size),
				decoration: style.decoration,
			});
		}
		layout_bounds = Some(layout_bounds.map_or(line_bounds, |bounds| bounds.union(&line_bounds)));
		lines.push(LaidOutLine {
			line_index,
			paragraph_index: slot.paragraph_index,
			is_hard_break_end: slot.hard_end,
			byte_range: line.shaped.range.clone(),
			is_rtl: rtl,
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
		Some(area) => logical_rect(
			-area.inline * 0.5..area.inline * 0.5,
			-area.block * 0.5..area.block * 0.5,
		),
		None => layout_bounds.unwrap_or_default(),
	};
	let clip_rect = area
		.is_some_and(|area| area.overflow == OverflowMode::Clip)
		.then_some(layout_bounds);

	TextLayout {
		writing_mode: mode,
		text_len: text.len(),
		lines,
		clusters,
		glyphs,
		word_count: index.word_count(),
		layout_bounds,
		visual_bounds: visual_bounds.unwrap_or(layout_bounds),
		origin_offset: physical(0.0, block_offset),
		has_missing_font,
		clip_rect,
		shrink_scale: 1.0,
	}
}

/// Distance from the previous line's block position to this line's.
fn line_pitch(paragraph: &ParagraphStyle, font_size: f32, after_paragraph_end: bool) -> f32 {
	let pitch = paragraph.line_height.resolve(font_size);
	let pitch = finite_or(pitch, LineHeightMode::default().resolve(font_size));
	if after_paragraph_end {
		pitch + finite_or(paragraph.paragraph_spacing, 0.0)
	} else {
		pitch
	}
}

/// Inline span `(start, end)` of the line's non-hanging clusters, relative to the line start
/// (the space around each cluster's ink excluded). `(0, 0)` when everything hangs.
fn content_extent(line: &PendingLine, hang_from: usize) -> (f32, f32) {
	line.clusters
		.iter()
		.filter(|cluster| cluster.byte_range.start < hang_from)
		.map(|cluster| {
			let end = cluster.inline_pos + cluster.inline_advance;
			(cluster.inline_pos + cluster.space_before, end - cluster.space_after)
		})
		.reduce(|(start, end), (cluster_start, cluster_end)| (start.min(cluster_start), end.max(cluster_end)))
		.unwrap_or((0.0, 0.0))
}

/// Stretches a soft-wrapped line to `target` px: extra space goes to the word spaces between
/// the line's first and last visible clusters, or (no word spaces, e.g. Japanese) evenly to the
/// gaps between its clusters. Hanging clusters keep their advance.
fn justify_line(line: &mut PendingLine, hang_from: usize, target: f32, text: &str) {
	let (start, end) = content_extent(line, hang_from);
	let remaining = target - (end - start);
	if remaining.is_nan() || remaining <= FIT_EPSILON {
		return;
	}
	let content: Vec<usize> = (0..line.clusters.len())
		.filter(|index| line.clusters[*index].byte_range.start < hang_from)
		.collect();
	if content.len() < 2 {
		return;
	}
	let visible = |index: &&usize| !line.clusters[**index].is_whitespace;
	let first_visible = content.iter().find(visible).copied();
	let last_visible = content.iter().rev().find(visible).copied();
	let mut expand = vec![false; line.clusters.len()];
	// Never open a gap inside a tate-chu-yoko unit.
	let can_expand = |index: usize| !line.clusters[index].continues_unit();
	if let (Some(first), Some(last)) = (first_visible, last_visible) {
		for index in content.iter().copied().filter(|index| (first..last).contains(index)) {
			let cluster = &line.clusters[index];
			if can_expand(index) && is_word_space(&text[cluster.byte_range.clone()]) {
				expand[index] = true;
			}
		}
	}
	if !expand.contains(&true) {
		for index in &content[..content.len() - 1] {
			expand[*index] = can_expand(*index);
		}
	}
	if !expand.contains(&true) {
		return;
	}
	let per_gap = remaining / expand.iter().filter(|flag| **flag).count() as f32;
	let mut shift = 0.0_f32;
	for (index, cluster) in line.clusters.iter_mut().enumerate() {
		cluster.inline_pos += shift;
		for glyph in &mut line.glyphs[cluster.glyphs.clone()] {
			glyph.inline += shift;
		}
		if expand[index] {
			cluster.inline_advance += per_gap;
			shift += per_gap;
		}
	}
	line.inline_length += shift;
}

/// `U+0020` / `U+00A0` only (justification opportunities).
fn is_word_space(cluster: &str) -> bool {
	!cluster.is_empty() && cluster.chars().all(|ch| matches!(ch, ' ' | '\u{00A0}'))
}

/// Spaces that hang at a soft wrap and are excluded from alignment.
fn is_collapsible_space(cluster: &str) -> bool {
	!cluster.is_empty() && cluster.chars().all(|ch| matches!(ch, ' ' | '\t'))
}

fn whole_paragraph(paragraph: &Paragraph) -> WrapLine {
	WrapLine {
		clusters: 0..paragraph.logical.len(),
		byte_range: paragraph.range.clone(),
		hang_from: paragraph.range.end,
		hard_end: true,
		overflow: false,
	}
}

/// Greedy line breaking of one paragraph at `limit` px.
///
/// Per line: take the longest prefix that fits (trailing spaces hang), then break at
/// 1. a hanging punctuation mark (ぶら下げ) overflowing by one cluster (only with `hanging`), else
/// 2. the last allowed break inside the prefix — kinsoku rules remove opportunities, which pushes
///    the offending characters to the next line (追い出し), else
/// 3. a break inside the word (at least one cluster), marked as `overflow`.
fn wrap_paragraph(text: &str, paragraph: &Paragraph, limit: f32, mode: LineBreakMode, hanging: bool) -> Vec<WrapLine> {
	let line = &paragraph.line;
	let clusters: Vec<&PendingCluster> = paragraph.logical.iter().map(|index| &line.clusters[*index]).collect();
	let count = clusters.len();
	if count == 0 {
		return vec![whole_paragraph(paragraph)];
	}
	let slice = |cluster: &PendingCluster| &text[cluster.byte_range.clone()];
	let collapsible: Vec<bool> = clusters
		.iter()
		.map(|cluster| is_collapsible_space(slice(cluster)))
		.collect();
	let hangable = |index: usize| {
		hanging
			&& mode == LineBreakMode::Normal
			&& slice(clusters[index])
				.chars()
				.next()
				.is_some_and(|ch| HANGING_PUNCTUATION.contains(ch))
	};

	// allowed[k]: a line may start at logical cluster k (UAX #14 opportunity, kinsoku permitting).
	// kinsoku_ok[k]: breaking before k leaves no prohibited character at a line edge.
	let mut allowed = vec![mode == LineBreakMode::Anywhere; count + 1];
	let mut kinsoku_ok = vec![true; count + 1];
	allowed[count] = true;
	if mode == LineBreakMode::Normal {
		let paragraph_text = &text[paragraph.range.clone()];
		let opportunities: Vec<usize> = linebreaks(paragraph_text)
			.map(|(offset, _)| paragraph.range.start + offset)
			.collect();
		for k in 1..count {
			let start = clusters[k].byte_range.start;
			let opportunity = opportunities.binary_search(&start).is_ok();
			let starts_prohibited = slice(clusters[k]).chars().next().is_some_and(is_kinsoku_start);
			let ends_prohibited = slice(clusters[k - 1]).chars().last().is_some_and(is_kinsoku_end);
			kinsoku_ok[k] = !starts_prohibited && !ends_prohibited;
			allowed[k] = opportunity && kinsoku_ok[k];
		}
	}
	// A tate-chu-yoko unit is indivisible.
	let inside_unit = |k: usize| k > 0 && k < count && clusters[k - 1].continues_unit();
	for k in 1..count {
		if inside_unit(k) {
			allowed[k] = false;
			kinsoku_ok[k] = false;
		}
	}

	let byte_at = |k: usize| {
		if k == 0 {
			paragraph.range.start
		} else if k >= count {
			paragraph.range.end
		} else {
			clusters[k].byte_range.start
		}
	};
	let mut lines = Vec::new();
	let mut start = 0;
	while start < count {
		// Longest fitting prefix start..fit_end (trailing spaces never overflow). Measured in
		// logical order and independently of the paragraph's visual order: the clusters' own
		// advances plus one tracking / manual kerning gap between each logically adjacent pair,
		// none after the line's logical last cluster (the reshaped line drops the tracking after
		// its visually last cluster and the kerning after its logical last one, the same count).
		let mut sum = 0.0_f32;
		let mut pending_gap = 0.0_f32;
		let mut fit_end = start;
		while fit_end < count {
			let cluster = clusters[fit_end];
			let base = cluster.inline_advance - cluster.space_before - cluster.space_after;
			let width_with_this = sum + pending_gap + base;
			if !collapsible[fit_end] && width_with_this > limit + FIT_EPSILON {
				break;
			}
			sum = width_with_this;
			pending_gap = cluster.tracking_gap + cluster.manual_kerning;
			fit_end += 1;
		}
		if fit_end == count {
			lines.push(WrapLine {
				clusters: start..count,
				byte_range: byte_at(start)..paragraph.range.end,
				hang_from: paragraph.range.end,
				hard_end: true,
				overflow: false,
			});
			break;
		}

		// Hanging punctuation (with the spaces after it) stays on this line.
		let hang = |at: usize| -> Option<usize> {
			if !hangable(at) {
				return None;
			}
			let mut end = at + 1;
			while end < count && collapsible[end] {
				end += 1;
			}
			allowed[end].then_some(end)
		};
		let (end, hang_at, overflow) = if fit_end > start
			&& let Some(end) = hang(fit_end)
		{
			(end, Some(fit_end), false)
		} else if let Some(end) = (start + 1..=fit_end).rev().find(|k| allowed[*k]) {
			(end, None, false)
		} else {
			// Nothing breakable fits: break inside the word, still keeping prohibited characters
			// off the line edges when possible (inside the prefix, else overflowing by up to
			// two clusters), and always taking at least one cluster.
			let mut end = (start + 1..=fit_end)
				.rev()
				.find(|k| kinsoku_ok[*k])
				.or_else(|| (fit_end + 1..=(fit_end + 2).min(count)).find(|k| kinsoku_ok[*k]))
				.unwrap_or(fit_end)
				.max(start + 1);
			while inside_unit(end) {
				end += 1;
			}
			(end, None, true)
		};

		let hang_from = match hang_at {
			Some(at) => byte_at(at),
			None => {
				let mut trailing = end;
				while trailing > start && collapsible[trailing - 1] {
					trailing -= 1;
				}
				if trailing < end {
					byte_at(trailing)
				} else {
					byte_at(end)
				}
			}
		};
		lines.push(WrapLine {
			clusters: start..end,
			byte_range: byte_at(start)..byte_at(end),
			hang_from,
			hard_end: end == count,
			overflow,
		});
		start = end;
	}
	lines
}

fn is_kinsoku_start(ch: char) -> bool {
	KINSOKU_START.contains(ch)
}

fn is_kinsoku_end(ch: char) -> bool {
	KINSOKU_END.contains(ch)
}

/// Largest scale in `[MIN_SHRINK_SCALE, 1]` at which the text fits `area` (the minimum when
/// nothing fits).
///
/// Every layout metric (advances, tracking, font extents, fixed line height, paragraph spacing,
/// baseline shift) is linear in the font scale, so "fits at scale `s`" is evaluated on the
/// unscaled paragraphs against the box divided by `s`: only line breaking reruns, no shaping.
fn shrink_scale(text: &str, paragraphs: &[Paragraph], paragraph: &ParagraphStyle, area: AreaBox) -> f32 {
	let fits = |scale: f32| fits_box(text, paragraphs, paragraph, area.inline / scale, area.block / scale);
	if fits(1.0) {
		return 1.0;
	}
	if !fits(MIN_SHRINK_SCALE) {
		return MIN_SHRINK_SCALE;
	}
	let (mut low, mut high) = (MIN_SHRINK_SCALE, 1.0_f32);
	for _ in 0..SHRINK_ITERATIONS {
		let middle = (low + high) * 0.5;
		if fits(middle) {
			low = middle;
		} else {
			high = middle;
		}
	}
	low
}

/// Wraps at `inline_limit` without breaking words and stays within `block_limit`.
fn fits_box(
	text: &str,
	paragraphs: &[Paragraph],
	paragraph: &ParagraphStyle,
	inline_limit: f32,
	block_limit: f32,
) -> bool {
	let mut first_top: Option<f32> = None;
	let mut block = 0.0_f32;
	let mut bottom = 0.0_f32;
	let mut previous_hard_end = false;
	for shaped in paragraphs {
		let wraps = wrap_paragraph_for_fit(text, shaped, inline_limit, paragraph.line_break);
		let Some(wraps) = wraps else {
			return false;
		};
		for wrap in wraps {
			let (ascent, descent, font_size) = wrap_metrics(shaped, &wrap);
			if first_top.is_some() {
				block += line_pitch(paragraph, font_size, previous_hard_end);
			} else {
				first_top = Some(-ascent);
			}
			bottom = block + descent;
			previous_hard_end = wrap.hard_end;
		}
	}
	bottom - first_top.unwrap_or(0.0) <= block_limit + FIT_EPSILON
}

/// `None` when some word had to be broken.
fn wrap_paragraph_for_fit(text: &str, paragraph: &Paragraph, limit: f32, mode: LineBreakMode) -> Option<Vec<WrapLine>> {
	let wraps = wrap_paragraph(text, paragraph, limit, mode, true);
	(!wraps.iter().any(|wrap| wrap.overflow)).then_some(wraps)
}

/// `(ascent, descent, font_size)` of a wrapped line from its clusters' runs.
fn wrap_metrics(paragraph: &Paragraph, wrap: &WrapLine) -> (f32, f32, f32) {
	let line = &paragraph.line;
	if paragraph.logical.is_empty() {
		return (line.ascent, line.descent, line.font_size);
	}
	paragraph.logical[wrap.clusters.clone()]
		.iter()
		.map(|index| &line.clusters[*index])
		.fold((0.0_f32, 0.0_f32, 0.0_f32), |(ascent, descent, size), cluster| {
			(
				ascent.max(cluster.ascent),
				descent.max(cluster.descent),
				size.max(cluster.font_size),
			)
		})
}

/// `evaluated` with every font size, baseline shift, faux bold, decoration thickness, fixed
/// line height and paragraph spacing multiplied by `scale` (tracking and kerning are
/// em-relative and follow the font size; the renderer scales stroke widths by
/// [`TextLayout::shrink_scale`]).
fn scale_evaluated(evaluated: &EvaluatedText, scale: f32) -> EvaluatedText {
	let mut scaled = evaluated.clone();
	let style = &mut scaled.default_style;
	style.font_size *= scale;
	style.baseline_shift *= scale;
	style.faux_bold *= scale;
	style.decoration.thickness *= scale;
	for span in &mut scaled.spans {
		let patch = &mut span.style;
		for value in [
			&mut patch.font_size,
			&mut patch.baseline_shift,
			&mut patch.faux_bold,
			&mut patch.decoration_thickness,
		]
		.into_iter()
		.flatten()
		{
			*value *= scale;
		}
	}
	let paragraph = &mut scaled.paragraph;
	if let LineHeightMode::Fixed(pixels) = paragraph.line_height {
		paragraph.line_height = LineHeightMode::Fixed(pixels * scale);
	}
	paragraph.paragraph_spacing *= scale;
	scaled
}

/// Positions the glyphs of one shaped line along its inline axis (line start = 0).
fn place_line(shaped: ShapedLine, evaluated: &EvaluatedText, vertical: bool) -> PendingLine {
	let text = evaluated.text.as_str();
	let mut glyphs = Vec::new();
	let mut clusters: Vec<PendingCluster> = Vec::new();
	let mut cluster_runs: Vec<usize> = Vec::new();
	let mut ascent = 0.0_f32;
	let mut descent = 0.0_f32;
	let mut font_size = 0.0_f32;
	let mut pen = 0.0_f32;

	let mut run_index = 0;
	while run_index < shaped.runs.len() {
		let run = &shaped.runs[run_index];
		if let Some(unit) = run.tcy_unit {
			let mut unit_end = run_index + 1;
			while shaped
				.runs
				.get(unit_end)
				.is_some_and(|next| next.tcy_unit == Some(unit))
			{
				unit_end += 1;
			}
			let mut sink = LineSink {
				glyphs: &mut glyphs,
				clusters: &mut clusters,
				cluster_runs: &mut cluster_runs,
			};
			let extents = place_tate_chu_yoko(&shaped, run_index..unit_end, text, pen, &mut sink);
			if let Some((slot, half_block, style_size)) = extents {
				pen += slot;
				ascent = ascent.max(half_block);
				descent = descent.max(half_block);
				font_size = font_size.max(style_size);
			}
			run_index = unit_end;
			continue;
		}
		let style = &run.style;
		let [h_scale, v_scale] = [
			sanitize_scale(style.horizontal_scale),
			sanitize_scale(style.vertical_scale),
		];
		let shift = finite_or(style.baseline_shift, 0.0);
		let style_size = sanitize_size(style.font_size);
		font_size = font_size.max(style_size);
		let sideways = vertical && !run.vertical;
		let (run_ascent, run_descent) = if vertical {
			let half = if sideways {
				(run.ascent + run.descent) * v_scale.abs() * 0.5
			} else {
				run.font_size * h_scale.abs() * 0.5
			};
			(half, half)
		} else {
			(run.ascent * v_scale.abs(), run.descent * v_scale.abs())
		};
		ascent = ascent.max(run_ascent);
		descent = descent.max(run_descent);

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
						-glyph.y_offset * v_scale - shift,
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
						offset[0] + shift,
						glyph.x_advance * h_scale,
						90.0,
						offset,
					)
				} else {
					// harfrust offsets already subtract the vertical origin (+Y up).
					let offset = [glyph.x_offset * h_scale, -glyph.y_offset * v_scale];
					(
						pen + offset[1],
						offset[0] + shift,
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
					orientation: run.orientation,
					compress: 1.0,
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
				space_before: 0.0,
				space_after: 0.0,
				tracking_gap: 0.0,
				manual_kerning: 0.0,
				is_whitespace,
				is_rtl: run.is_rtl(),
				ascent: run_ascent,
				descent: run_descent,
				shift,
				font_size: style_size,
				orientation: run.orientation,
				tcy: None,
			});
			cluster_runs.push(run_index);
		}
		run_index += 1;
	}

	// Tracking is uniform space between visually adjacent clusters: on the visual trailing
	// (+inline) side of every cluster but the line's visually last, so mixed-direction lines get
	// exactly one gap at every direction boundary. Manual kerning opens the pair of a cluster and
	// its logical successor: after it (left to right) or before it (on its left, right to left),
	// never after the line's logical last non-collapsible cluster (nor after the trailing
	// collapsible spaces that follow it and hang at a soft wrap, which line breaking never
	// measures). Both are 1/1000 em of the run's effective size (synthetic small caps track
	// proportionally).
	let kerning = &evaluated.kerning_overrides;
	let last_logical_start = clusters
		.iter()
		.filter(|cluster| {
			text.get(cluster.byte_range.clone())
				.is_none_or(|slice| !is_collapsible_space(slice))
		})
		.map(|cluster| cluster.byte_range.start)
		.max();
	let cluster_count = clusters.len();
	let mut shift = 0.0_f32;
	for (index, cluster) in clusters.iter_mut().enumerate() {
		let em = |value: f32| finite_or(value * shaped.runs[cluster_runs[index]].font_size / 1000.0, 0.0);
		let (tracking_gap, manual_kerning) = if cluster.continues_unit() {
			(0.0, 0.0)
		} else {
			let first = kerning.partition_point(|kerning| kerning.byte_offset < cluster.byte_range.start);
			let manual = kerning[first..]
				.iter()
				.take_while(|kerning| kerning.byte_offset < cluster.byte_range.end)
				.map(|kerning| finite_or(kerning.value, 0.0))
				.sum();
			(
				em(finite_or(shaped.runs[cluster_runs[index]].style.tracking, 0.0)),
				em(manual),
			)
		};
		cluster.tracking_gap = tracking_gap;
		cluster.manual_kerning = manual_kerning;
		let tracking = if index + 1 < cluster_count { tracking_gap } else { 0.0 };
		let manual = if last_logical_start.is_some_and(|last| cluster.byte_range.start < last) {
			manual_kerning
		} else {
			0.0
		};
		let (space_before, space_after) = if cluster.is_rtl {
			(manual, tracking)
		} else {
			(0.0, tracking + manual)
		};
		cluster.inline_pos += shift;
		// Space before the cluster moves its ink away from its leading (left) edge.
		for glyph in &mut glyphs[cluster.glyphs.clone()] {
			glyph.inline += shift + space_before;
		}
		cluster.inline_advance += space_before + space_after;
		cluster.space_before = space_before;
		cluster.space_after = space_after;
		shift += space_before + space_after;
	}

	PendingLine {
		inline_length: pen + shift,
		missing_font: shaped.missing_font,
		shaped,
		glyphs,
		clusters,
		ascent,
		descent,
		font_size,
	}
}

/// Output buffers of [`place_line`].
struct LineSink<'a> {
	glyphs: &'a mut Vec<PendingGlyph>,
	clusters: &'a mut Vec<PendingCluster>,
	cluster_runs: &'a mut Vec<usize>,
}

/// Places the tate-chu-yoko unit made of `shaped.runs[runs]` (horizontally shaped) in a one-em
/// slot starting at `pen` on the inline axis (vertical text, physical +Y down; cross axis +X
/// right of the line axis).
///
/// The unit is compressed horizontally to fit `font_size · horizontal_scale` (not below
/// [`MIN_TATE_CHU_YOKO_COMPRESS`]), centered on the line axis, and its ascent / descent are
/// centered in the slot of `font_size · vertical_scale`: with `+Y` down and the slot starting at
/// `0`, the baseline sits at `(slot + ascent - descent) / 2`. Size, scales and baseline shift
/// come from the unit's first run.
///
/// Returns `(slot, half block extent, style font size)`, `None` when the unit has no glyph.
fn place_tate_chu_yoko(
	shaped: &ShapedLine,
	runs: Range<usize>,
	text: &str,
	pen: f32,
	sink: &mut LineSink<'_>,
) -> Option<(f32, f32, f32)> {
	let unit_runs = &shaped.runs[runs.clone()];
	if unit_runs.iter().all(|run| run.glyphs.is_empty()) {
		return None;
	}
	let first = &unit_runs[0];
	let style = &first.style;
	let [h_scale, v_scale] = [
		sanitize_scale(style.horizontal_scale),
		sanitize_scale(style.vertical_scale),
	];
	let shift = finite_or(style.baseline_shift, 0.0);
	let em = sanitize_size(style.font_size);
	let slot = em * v_scale.abs();
	let em_width = em * h_scale.abs();

	let run_scales = |run: &crate::shaper::ShapedRun| {
		[
			sanitize_scale(run.style.horizontal_scale),
			sanitize_scale(run.style.vertical_scale),
		]
	};
	let width: f32 = unit_runs
		.iter()
		.map(|run| {
			let [run_h, _] = run_scales(run);
			run.glyphs.iter().map(|glyph| glyph.x_advance * run_h).sum::<f32>()
		})
		.sum();
	let compress = if width.abs() > em_width && width.abs() > 0.0 {
		(em_width / width.abs()).max(MIN_TATE_CHU_YOKO_COMPRESS)
	} else {
		1.0
	};
	let fitted = width * compress;
	let (run_ascent, run_descent) = unit_runs.iter().fold((0.0_f32, 0.0_f32), |(ascent, descent), run| {
		let [_, run_v] = run_scales(run);
		(
			ascent.max(run.ascent * run_v.abs()),
			descent.max(run.descent * run_v.abs()),
		)
	});
	let baseline = (slot + run_ascent - run_descent) * 0.5;
	let half_block = em_width.max(fitted.abs()) * 0.5;
	let left = -fitted * 0.5;

	let mut pen_x = 0.0_f32;
	let unit_start = sink.clusters.len();
	for (offset, run) in unit_runs.iter().enumerate() {
		let run_index = runs.start + offset;
		let [run_h, run_v] = run_scales(run);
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
			let first_glyph = sink.glyphs.len();
			let cluster_x = pen_x;
			while glyph_index < run.glyphs.len() && run.glyphs[glyph_index].cluster == cluster {
				let glyph = &run.glyphs[glyph_index];
				let cross = left + (pen_x + glyph.x_offset * run_h) * compress;
				let inline = baseline - glyph.y_offset * run_v;
				let advance = glyph.x_advance * run_h * compress;
				sink.glyphs.push(PendingGlyph {
					run: run_index,
					glyph_id: glyph.glyph_id,
					inline: pen + inline,
					cross: cross + shift,
					advance,
					rotation_deg: 0.0,
					orientation: GlyphOrientation::TateChuYoko,
					compress,
					vertical_origin_offset: [cross, inline],
					cluster,
				});
				pen_x += glyph.x_advance * run_h;
				glyph_index += 1;
			}
			let byte_range = cluster..cluster_end(cluster).max(cluster);
			let is_whitespace = text
				.get(byte_range.clone())
				.is_some_and(|slice| !slice.is_empty() && slice.chars().all(char::is_whitespace));
			let (start_x, end_x) = (left + cluster_x * compress, left + pen_x * compress);
			let is_first = sink.clusters.len() == unit_start;
			sink.clusters.push(PendingCluster {
				byte_range,
				glyphs: first_glyph..sink.glyphs.len(),
				inline_pos: pen,
				inline_advance: if is_first { slot } else { 0.0 },
				space_before: 0.0,
				space_after: 0.0,
				tracking_gap: 0.0,
				manual_kerning: 0.0,
				is_whitespace,
				is_rtl: false,
				ascent: half_block,
				descent: half_block,
				shift,
				font_size: em,
				orientation: GlyphOrientation::TateChuYoko,
				tcy: Some(TcySlice {
					cross: (start_x.min(end_x), start_x.max(end_x)),
					slot,
					unit_end: false,
				}),
			});
			sink.cluster_runs.push(run_index);
		}
	}
	if let Some(tcy) = sink.clusters.last_mut().and_then(|cluster| cluster.tcy.as_mut()) {
		tcy.unit_end = true;
	}
	Some((slot, half_block, em))
}

/// `value`, or `fallback` when it is NaN / infinite.
fn finite_or(value: f32, fallback: f32) -> f32 {
	if value.is_finite() { value } else { fallback }
}

/// Glyph scale factors: non-finite values act as `1.0`.
fn sanitize_scale(scale: f32) -> f32 {
	finite_or(scale, 1.0)
}

/// Byte ranges of the paragraphs of `text`, split at hard line breaks: `\n`, `\r\n`, a lone
/// `\r`, `U+2028` (line separator) and `U+2029` (paragraph separator). Breaks are excluded.
fn line_ranges(text: &str) -> Vec<Range<usize>> {
	let mut ranges = Vec::new();
	let mut start = 0;
	let mut chars = text.char_indices().peekable();
	while let Some((index, ch)) = chars.next() {
		let end = match ch {
			'\r' if chars.peek().is_some_and(|(_, next)| *next == '\n') => {
				chars.next();
				index + 2
			}
			'\n' | '\r' | '\u{2028}' | '\u{2029}' => index + ch.len_utf8(),
			_ => continue,
		};
		ranges.push(start..index);
		start = end;
	}
	ranges.push(start..text.len());
	ranges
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

#[cfg(test)]
thread_local! {
	/// Glyph outline reads on this thread (tests assert layout never reads outlines).
	pub(crate) static OUTLINE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts an outline read (tests only).
#[inline]
pub(crate) fn note_outline_read() {
	#[cfg(test)]
	OUTLINE_READS.with(|reads| reads.set(reads.get() + 1));
}

/// Ink bounds of a glyph in layer px (outline control box through the glyph transform).
pub fn glyph_ink_bounds(glyph: &LaidOutGlyph) -> Option<Rect> {
	if glyph.font_size <= 0.0 {
		return None;
	}
	let font = glyph.font_ref()?;
	let location = skrifa_location(&font, &glyph.variations);
	let outline = font.outline_glyphs().get(GlyphId::new(glyph.glyph_id))?;
	note_outline_read();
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
	/// Start byte of every grapheme except line breaks.
	graphemes: Vec<usize>,
	/// Start byte of every word.
	words: Vec<usize>,
}

impl TextIndex {
	fn new(text: &str) -> Self {
		let graphemes = text
			.grapheme_indices(true)
			.filter(|(_, grapheme)| !matches!(*grapheme, "\n" | "\r\n" | "\r" | "\u{2028}" | "\u{2029}"))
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

	// ---- Area text: wrapping, kinsoku, justification, overflow ----------------------------

	fn area(text: &str, width: f32, height: f32, overflow: OverflowMode) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.paragraph.box_mode = BoxMode::Area {
			width,
			height,
			overflow,
		};
		document.paragraph.block_alignment = BlockAlign::Start;
		document
	}

	fn line_text<'a>(result: &TextLayout, text: &'a str, line: usize) -> &'a str {
		&text[result.lines[line].byte_range.clone()]
	}

	/// Inline span (physical x in horizontal text) of a line's non-whitespace clusters.
	fn ink_span(result: &TextLayout, line: usize) -> (f32, f32) {
		result.clusters[result.lines[line].cluster_range.clone()]
			.iter()
			.filter(|cluster| !cluster.is_whitespace)
			.fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), cluster| {
				(min.min(cluster.bounds.min_x), max.max(cluster.bounds.max_x))
			})
	}

	/// Advance of one bundled-font kana cluster (`.notdef`: every CJK char has the same width).
	fn cjk_width(catalog: &FontCatalog) -> f32 {
		layout(&horizontal("あ"), catalog).lines[0].inline_length
	}

	const PANGRAM: &str = "The quick brown fox jumps over the lazy dog";

	#[test]
	fn area_wraps_words_within_width() {
		let catalog = bundled();
		let result = layout(&area(PANGRAM, 300.0, 600.0, OverflowMode::Visible), &catalog);
		assert!(result.lines.len() > 1);
		for (index, line) in result.lines.iter().enumerate() {
			let text = line_text(&result, PANGRAM, index);
			assert!(!text.starts_with(' '), "line {index} starts with a space: {text:?}");
			assert_eq!(line.paragraph_index, 0);
			assert_eq!(line.is_hard_break_end, index + 1 == result.lines.len());
			assert!(close(line.inline_start, -150.0));
			let (_, max) = ink_span(&result, index);
			assert!(max <= 150.0 + 1e-3, "line {index} {text:?} overflows: {max}");
		}
		// Soft wraps keep the space on the previous line.
		assert!(line_text(&result, PANGRAM, 0).ends_with(' '));
		let rejoined: String = (0..result.lines.len())
			.map(|index| line_text(&result, PANGRAM, index))
			.collect();
		assert_eq!(rejoined, PANGRAM);
		// Lines advance downward from the box top.
		assert!(close(result.lines[0].bounds.min_y, -300.0));
		for pair in result.lines.windows(2) {
			assert!(pair[1].baseline_or_center > pair[0].baseline_or_center);
		}
	}

	#[test]
	fn paragraphs_record_hard_breaks() {
		let catalog = bundled();
		let text = "one two three four five\nsix";
		let mut document = area(text, 200.0, 600.0, OverflowMode::Visible);
		document.paragraph.line_height = LineHeightMode::Fixed(50.0);
		document.paragraph.paragraph_spacing = 10.0;
		let result = layout(&document, &catalog);
		let last = result.lines.len() - 1;
		assert_eq!(result.lines[last].paragraph_index, 1);
		assert!(result.lines[last].is_hard_break_end && result.lines[last - 1].is_hard_break_end);
		assert!(!result.lines[0].is_hard_break_end);
		// Paragraph spacing only after paragraph ends.
		let pitch = |line: usize| result.lines[line].baseline_or_center - result.lines[line - 1].baseline_or_center;
		assert!(close(pitch(1), 50.0));
		assert!(close(pitch(last), 60.0));
	}

	#[test]
	fn trailing_spaces_are_excluded_from_alignment() {
		let catalog = bundled();
		let mut document = area(PANGRAM, 300.0, 600.0, OverflowMode::Visible);
		document.paragraph.alignment = TextAlign::End;
		let result = layout(&document, &catalog);
		let line = &result.lines[0];
		assert!(line_text(&result, PANGRAM, 0).ends_with(' '));
		let (_, max) = ink_span(&result, 0);
		assert!(close(max, 150.0), "visible text ends at the box edge: {max}");
		// The hanging space sticks out past the edge.
		assert!(line.bounds.max_x > 150.0 + 1.0);

		document.paragraph.alignment = TextAlign::Center;
		let centered = layout(&document, &catalog);
		let (min, max) = ink_span(&centered, 0);
		assert!(close(min + max, 0.0), "centered without the space: {min}..{max}");
	}

	#[test]
	fn anywhere_breaks_inside_words() {
		let catalog = bundled();
		let text = "hello wonderful world";
		let normal = layout(&area(text, 260.0, 600.0, OverflowMode::Visible), &catalog);
		let mut document = area(text, 260.0, 600.0, OverflowMode::Visible);
		document.paragraph.line_break = LineBreakMode::Anywhere;
		let anywhere = layout(&document, &catalog);
		assert_eq!(line_text(&normal, text, 0), "hello ");
		let first = line_text(&anywhere, text, 0);
		assert!(first.len() > "hello ".len(), "{first:?}");
		assert!(!first.ends_with(' ') && first.starts_with("hello w"), "{first:?}");
		for index in 0..anywhere.lines.len() {
			let (_, max) = ink_span(&anywhere, index);
			assert!(max <= 130.0 + 1e-3);
		}
	}

	#[test]
	fn overlong_words_break_without_looping() {
		let catalog = bundled();
		let text = "supercalifragilistic";
		for width in [0.5, 1.0, 20.0, 50.0, 120.0] {
			let result = layout(&area(text, width, 100.0, OverflowMode::Visible), &catalog);
			assert!(result.lines.len() > 1, "width {width}");
			assert_eq!(result.clusters.len(), text.len());
			assert!(result.lines.iter().all(|line| !line.cluster_range.is_empty()));
		}
		// Zero width: no wrapping at all.
		let result = layout(&area(text, 0.0, 100.0, OverflowMode::Visible), &catalog);
		assert_eq!(result.lines.len(), 1);
	}

	#[test]
	fn kinsoku_keeps_closing_punctuation_off_line_starts() {
		let catalog = bundled();
		let text = "あいうえお。";
		let width = cjk_width(&catalog);
		for chars in [0.5_f32, 1.0, 1.5, 2.5, 3.5, 4.5, 5.0, 5.5] {
			let result = layout(
				&area(text, width * chars + 0.01, 1000.0, OverflowMode::Visible),
				&catalog,
			);
			for index in 1..result.lines.len() {
				let line = line_text(&result, text, index);
				assert!(!line.starts_with('。'), "{chars} chars: line {index} = {line:?}");
			}
		}
		// Pushed out (追い出し): "お" moves down with "。".
		let pushed = layout(&area(text, width * 4.5, 1000.0, OverflowMode::Visible), &catalog);
		assert_eq!(line_text(&pushed, text, 0), "あいうえ");
		assert_eq!(line_text(&pushed, text, 1), "お。");
		// Hanging (ぶら下げ): "。" hangs past the edge of a 5 character line.
		let hung = layout(&area(text, width * 5.0 + 0.01, 1000.0, OverflowMode::Visible), &catalog);
		assert_eq!(hung.lines.len(), 1);
		assert!(hung.lines[0].bounds.max_x > hung.layout_bounds.max_x);
	}

	#[test]
	fn kinsoku_keeps_opening_brackets_off_line_ends() {
		let catalog = bundled();
		let text = "あいう「えお";
		let width = cjk_width(&catalog);
		for chars in [1.5_f32, 2.5, 3.5, 4.5, 5.5] {
			let result = layout(
				&area(text, width * chars + 0.01, 1000.0, OverflowMode::Visible),
				&catalog,
			);
			for index in 0..result.lines.len() - 1 {
				let line = line_text(&result, text, index);
				assert!(!line.ends_with('「'), "{chars} chars: line {index} = {line:?}");
			}
		}
		let result = layout(&area(text, width * 4.5, 1000.0, OverflowMode::Visible), &catalog);
		assert_eq!(line_text(&result, text, 0), "あいう");
		assert_eq!(line_text(&result, text, 1), "「えお");
	}

	#[test]
	fn small_kana_and_long_vowel_mark_never_start_lines() {
		let catalog = bundled();
		let text = "あいうっーぁ";
		let width = cjk_width(&catalog);
		let result = layout(&area(text, width * 4.5, 1000.0, OverflowMode::Visible), &catalog);
		assert_eq!(line_text(&result, text, 0), "あい");
		for index in 1..result.lines.len() {
			let first = line_text(&result, text, index).chars().next().unwrap();
			assert!(!"っーぁ".contains(first), "line {index} starts with {first}");
		}
	}

	#[test]
	fn vertical_area_wraps_along_height_into_columns_to_the_left() {
		let catalog = bundled();
		let text = "あいうえおかきくけこ";
		let advance = layout(&vertical("あ"), &catalog).lines[0].inline_length;
		let height = advance * 3.5;
		let mut document = area(text, 400.0, height, OverflowMode::Visible);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		let result = layout(&document, &catalog);
		assert_eq!(result.lines.len(), 4, "3 + 3 + 3 + 1 characters");
		assert!(
			close(result.lines[0].bounds.max_x, 200.0),
			"first column at the box's right edge"
		);
		for pair in result.lines.windows(2) {
			assert!(
				pair[1].bounds.max_x <= pair[0].bounds.min_x + 1e-3,
				"columns advance leftward"
			);
		}
		for cluster in &result.clusters {
			assert!(cluster.bounds.min_y >= -height * 0.5 - 1e-3);
			assert!(cluster.bounds.max_y <= height * 0.5 + 1e-3);
		}
		assert!(close(result.layout_bounds.height(), height));
	}

	#[test]
	fn justify_stretches_soft_wrapped_lines() {
		let catalog = bundled();
		let mut document = area(PANGRAM, 300.0, 600.0, OverflowMode::Visible);
		document.paragraph.alignment = TextAlign::Justify;
		let result = layout(&document, &catalog);
		let last = result.lines.len() - 1;
		assert!(last >= 1);
		for index in 0..last {
			let (min, max) = ink_span(&result, index);
			assert!(close(min, -150.0) && close(max, 150.0), "line {index}: {min}..{max}");
		}
		// The paragraph's last line stays start aligned.
		let (min, max) = ink_span(&result, last);
		assert!(close(min, -150.0) && max < 150.0 - 1.0);
		// Only word spaces grew.
		let plain = layout(&area(PANGRAM, 300.0, 600.0, OverflowMode::Visible), &catalog);
		let line = &result.lines[0];
		for (justified, start) in result.clusters[line.cluster_range.clone()]
			.iter()
			.zip(&plain.clusters[plain.lines[0].cluster_range.clone()])
		{
			if !justified.is_whitespace {
				assert!(close(justified.inline_advance, start.inline_advance));
			}
		}
	}

	#[test]
	fn justify_spreads_cjk_between_clusters() {
		let catalog = bundled();
		let text = "あいうえおかきくけこさ";
		let width = cjk_width(&catalog) * 4.5;
		let mut document = area(text, width, 1000.0, OverflowMode::Visible);
		document.paragraph.alignment = TextAlign::Justify;
		let result = layout(&document, &catalog);
		assert!(result.lines.len() >= 2);
		let (min, max) = ink_span(&result, 0);
		assert!(close(min, -width * 0.5) && close(max, width * 0.5), "{min}..{max}");
		let line = &result.lines[0];
		let clusters = &result.clusters[line.cluster_range.clone()];
		let gaps: Vec<f32> = clusters
			.windows(2)
			.map(|pair| pair[1].bounds.min_x - pair[0].bounds.min_x)
			.collect();
		assert!(
			gaps.windows(2).all(|pair| close(pair[0], pair[1])),
			"even gaps: {gaps:?}"
		);
		let last = result.lines.len() - 1;
		let (min, _) = ink_span(&result, last);
		assert!(close(min, -width * 0.5));
	}

	#[test]
	fn clip_records_the_area_box() {
		let catalog = bundled();
		let clipped = layout(&area(PANGRAM, 200.0, 50.0, OverflowMode::Clip), &catalog);
		assert_eq!(clipped.clip_rect, Some(clipped.layout_bounds));
		let visible = layout(&area(PANGRAM, 200.0, 50.0, OverflowMode::Visible), &catalog);
		assert_eq!(visible.clip_rect, None);
		assert_eq!(layout(&horizontal(PANGRAM), &catalog).clip_rect, None);
		// Visible overflow still lays out every line.
		assert_eq!(visible.lines.len(), clipped.lines.len());
		assert!(visible.lines.last().unwrap().bounds.max_y > visible.layout_bounds.max_y);
	}

	fn assert_inside(result: &TextLayout) {
		let bounds = result.layout_bounds;
		for line in &result.lines {
			let (min, max) = ink_span(result, line.line_index);
			assert!(min >= bounds.min_x - 0.05 && max <= bounds.max_x + 0.05, "{line:?}");
			assert!(line.bounds.min_y >= bounds.min_y - 0.05, "{line:?}");
			assert!(line.bounds.max_y <= bounds.max_y + 0.05, "{line:?}");
		}
	}

	#[test]
	fn shrink_to_fit_scales_overflowing_text() {
		let catalog = bundled();
		let result = layout(&area(PANGRAM, 300.0, 120.0, OverflowMode::ShrinkToFit), &catalog);
		assert!(result.shrink_scale < 1.0 && result.shrink_scale >= MIN_SHRINK_SCALE);
		assert!(result.glyphs.iter().all(|glyph| glyph.font_size < 48.0));
		assert_inside(&result);
		// Not much smaller than needed: 5 % larger text overflows.
		let mut document = area(PANGRAM, 300.0, 120.0, OverflowMode::Visible);
		document.default_style.font_size = 48.0 * result.shrink_scale * 1.05;
		let larger = layout(&document, &catalog);
		let overflows = larger.lines.last().unwrap().bounds.max_y > 60.0
			|| (0..larger.lines.len()).any(|line| ink_span(&larger, line).1 > 150.0);
		assert!(overflows);

		// An unbreakable word wider than the box shrinks too.
		let word = layout(&area("Typography", 120.0, 400.0, OverflowMode::ShrinkToFit), &catalog);
		assert!(word.shrink_scale < 1.0);
		assert_eq!(word.lines.len(), 1);
		assert_inside(&word);

		// Text that fits is untouched.
		let fits = layout(&area("ab", 300.0, 120.0, OverflowMode::ShrinkToFit), &catalog);
		assert_eq!(fits.shrink_scale, 1.0);
		assert_eq!(layout(&horizontal("ab"), &catalog).shrink_scale, 1.0);
	}

	#[test]
	fn shrink_to_fit_scales_faux_bold_and_decorations() {
		let catalog = bundled();
		let mut document = area(PANGRAM, 300.0, 120.0, OverflowMode::ShrinkToFit);
		document.default_style.faux_bold = 4.0;
		document.default_style.decoration.underline = true;
		document.default_style.decoration.thickness = 6.0;
		document.spans.push(crate::model::rich_text::StyleSpan::new(
			4,
			9,
			crate::model::style::CharacterStylePatch {
				faux_bold: Some(2.0),
				decoration_thickness: Some(3.0),
				..Default::default()
			},
		));
		let result = layout(&document, &catalog);
		let scale = result.shrink_scale;
		assert!(scale < 1.0);
		let glyph_at = |byte: usize| {
			let cluster = result
				.clusters
				.iter()
				.find(|cluster| cluster.byte_range.start == byte)
				.unwrap();
			(&result.glyphs[cluster.glyph_range.start], cluster)
		};
		let (glyph, cluster) = glyph_at(0);
		assert!(close(glyph.faux_bold, 4.0 * scale), "{}", glyph.faux_bold);
		assert!(close(cluster.decoration.thickness, 6.0 * scale));
		let (glyph, cluster) = glyph_at(4);
		assert!(close(glyph.faux_bold, 2.0 * scale), "{}", glyph.faux_bold);
		assert!(close(cluster.decoration.thickness, 3.0 * scale));
	}

	#[test]
	fn clip_wraps_hanging_punctuation_inside_the_box() {
		let catalog = bundled();
		let text = "あいうえお。";
		for mode in [WritingMode::HorizontalTb, WritingMode::VerticalRl] {
			let vertical = mode.is_vertical();
			let advance = if vertical {
				layout(&vertical_document("あ"), &catalog).lines[0].inline_length
			} else {
				cjk_width(&catalog)
			};
			let inline = advance * 5.0 + 0.01;
			let lay = |overflow: OverflowMode| {
				let mut document = if vertical {
					area(text, 1000.0, inline, overflow)
				} else {
					area(text, inline, 1000.0, overflow)
				};
				document.paragraph.writing_mode = mode;
				document
			};
			// Visible overflow: "。" hangs past the box edge (ぶら下げ).
			let hung = layout(&lay(OverflowMode::Visible), &catalog);
			assert_eq!(hung.lines.len(), 1, "{mode:?}");
			// Clip: it would be erased, so it is pushed in with "お" (追い出し) instead.
			let document = lay(OverflowMode::Clip);
			let clipped = layout(&document, &catalog);
			assert_eq!(clipped.lines.len(), 2, "{mode:?}");
			assert_eq!(line_text(&clipped, text, 0), "あいうえ", "{mode:?}");
			assert_eq!(line_text(&clipped, text, 1), "お。", "{mode:?}");
			let clip = clipped.clip_rect.expect("clip rect");
			let mark = clipped
				.clusters
				.iter()
				.find(|cluster| &text[cluster.byte_range.clone()] == "。")
				.unwrap();
			let bounds = mark.bounds;
			assert!(
				clip.expand(0.01).contains([bounds.min_x, bounds.min_y])
					&& clip.expand(0.01).contains([bounds.max_x, bounds.max_y]),
				"{mode:?}: {bounds:?} outside {clip:?}"
			);
			// And it renders with ink.
			let evaluated = document.evaluate(0.0);
			let size = 1200_u32;
			let center = clipped.layout_bounds.center();
			let matrix = Affine::translate(size as f32 * 0.5 - center[0], size as f32 * 0.5 - center[1]);
			let layer = crate::rasterizer::render_text_layer(&clipped, &evaluated, &matrix, [size, size]).unwrap();
			let [x0, y0] = matrix.apply([bounds.min_x, bounds.min_y]);
			let [x1, y1] = matrix.apply([bounds.max_x, bounds.max_y]);
			let ink: f32 = (y0 as i32..y1 as i32)
				.flat_map(|y| (x0 as i32..x1 as i32).map(move |x| [x, y]))
				.map(|[x, y]| layer.pixel(x, y)[3])
				.sum();
			assert!(ink > 10.0, "{mode:?}: 。 is invisible ({ink})");
		}
	}

	fn vertical_document(text: &str) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document
	}

	#[test]
	fn every_hard_line_break_starts_a_paragraph() {
		let catalog = bundled();
		let text = "a\r\nb\rc\u{2028}d\u{2029}e\nf";
		let result = layout(&horizontal(text), &catalog);
		let lines: Vec<&str> = result.lines.iter().map(|line| &text[line.byte_range.clone()]).collect();
		assert_eq!(lines, vec!["a", "b", "c", "d", "e", "f"]);
		assert!(result.lines.iter().all(|line| line.is_hard_break_end));
		let paragraphs: Vec<usize> = result.lines.iter().map(|line| line.paragraph_index).collect();
		assert_eq!(paragraphs, vec![0, 1, 2, 3, 4, 5]);
		// Breaks are not drawn and not counted as graphemes.
		assert_eq!(result.clusters.len(), 6);
		let graphemes: Vec<usize> = result.clusters.iter().map(|cluster| cluster.grapheme_index).collect();
		assert_eq!(graphemes, vec![0, 1, 2, 3, 4, 5]);
		assert!(!result.has_missing_font);
		// A trailing break still opens an empty last line.
		assert_eq!(layout(&horizontal("a\u{2029}"), &catalog).lines.len(), 2);
		assert_eq!(layout(&horizontal("a\r"), &catalog).lines.len(), 2);
		assert_eq!(layout(&horizontal("a\r\n"), &catalog).lines.len(), 2);
	}

	// ---- Bidirectional text -----------------------------------------------------------------

	/// `[min_x, max_x]` of the clusters of `range` on their line.
	fn span_x(result: &TextLayout, range: Range<usize>) -> (f32, f32) {
		result
			.clusters
			.iter()
			.filter(|cluster| range.contains(&cluster.byte_range.start))
			.fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), cluster| {
				(min.min(cluster.bounds.min_x), max.max(cluster.bounds.max_x))
			})
	}

	#[test]
	fn wrapped_right_to_left_lines_keep_the_paragraph_direction() {
		let catalog = bundled();
		// שלום 0..8, " " 8, עולם 9..17, " " 17, abc 18..21, " " 21, שלום 22..30.
		let text = "שלום עולם abc שלום";
		let first_words = layout(&horizontal("שלום עולם"), &catalog).lines[0].inline_length;
		let result = layout(&area(text, first_words + 1.0, 600.0, OverflowMode::Visible), &catalog);
		assert_eq!(result.lines.len(), 2, "{:?}", result.lines);
		assert_eq!(line_text(&result, text, 1), "abc שלום");
		assert!(result.lines.iter().all(|line| line.is_rtl));
		// Line 2 starts (on the right) with "abc", the paragraph being right to left: the Hebrew
		// word follows on its left.
		let (abc_min, _) = span_x(&result, 18..21);
		let (_, hebrew_max) = span_x(&result, 22..30);
		assert!(hebrew_max <= abc_min + 1e-3, "שלום {hebrew_max} left of abc {abc_min}");
		// Start alignment is the right edge of the box for a right-to-left paragraph.
		let (_, line_max) = span_x(&result, 18..30);
		assert!(close(line_max, (first_words + 1.0) * 0.5), "{line_max}");
		let (first_min, first_max) = ink_span(&result, 0);
		assert!(close(first_max, (first_words + 1.0) * 0.5), "{first_min}..{first_max}");
	}

	#[test]
	fn text_align_follows_the_paragraph_direction() {
		let catalog = bundled();
		for (text, rtl) in [("abc", false), ("שלום", true), ("שלום abc", true), ("abc שלום", false)] {
			for align in [TextAlign::Start, TextAlign::End, TextAlign::Justify, TextAlign::Center] {
				let mut document = horizontal(text);
				document.paragraph.alignment = align;
				let result = layout(&document, &catalog);
				let line = &result.lines[0];
				assert_eq!(line.is_rtl, rtl, "{text}");
				let (min, max) = (line.bounds.min_x, line.bounds.max_x);
				let expected_left = match align {
					TextAlign::Start | TextAlign::Justify => !rtl,
					TextAlign::End => rtl,
					TextAlign::Center => {
						assert!(close(min + max, 0.0), "{text} {align:?}: {min}..{max}");
						continue;
					}
				};
				if expected_left {
					assert!(close(min, 0.0), "{text} {align:?}: starts at the origin: {min}");
				} else {
					assert!(close(max, 0.0), "{text} {align:?}: ends at the origin: {max}");
				}
			}
			// Area text: Start hugs the box's start edge.
			let mut document = area(text, 400.0, 200.0, OverflowMode::Visible);
			document.paragraph.alignment = TextAlign::Start;
			let result = layout(&document, &catalog);
			let line = &result.lines[0];
			if rtl {
				assert!(close(line.bounds.max_x, 200.0), "{text}: {:?}", line.bounds);
			} else {
				assert!(close(line.bounds.min_x, -200.0), "{text}: {:?}", line.bounds);
			}
		}
	}

	#[test]
	fn right_to_left_tracking_and_kerning_follow_logical_order() {
		let catalog = bundled();
		// ש 0..2, ל 2..4, ו 4..6, ם 6..8: visually ם ו ל ש from left to right.
		let text = "שלום";
		let x = |result: &TextLayout, byte: usize| {
			result
				.clusters
				.iter()
				.find(|cluster| cluster.byte_range.start == byte)
				.map(|cluster| result.glyphs[cluster.glyph_range.start].x)
				.unwrap()
		};
		let plain = layout(&horizontal(text), &catalog);
		let mut document = horizontal(text);
		document.kerning_overrides.push(KerningOverride::new(0, 200.0));
		let kerned = layout(&document, &catalog);
		let shift = 200.0 * 48.0 / 1000.0;
		// The pair ש|ל opens; ל|ו and ו|ם keep their distance.
		let gap = |result: &TextLayout, right: usize, left: usize| x(result, right) - x(result, left);
		assert!(close(gap(&kerned, 0, 2), gap(&plain, 0, 2) + shift), "ש|ל");
		assert!(close(gap(&kerned, 2, 4), gap(&plain, 2, 4)), "ל|ו");
		assert!(close(gap(&kerned, 4, 6), gap(&plain, 4, 6)), "ו|ם");
		assert!(close(
			kerned.lines[0].inline_length,
			plain.lines[0].inline_length + shift
		));

		// Tracking: three gaps for four clusters, none at either end of the line.
		let mut document = horizontal(text);
		document.default_style.tracking = 100.0;
		let tracked = layout(&document, &catalog);
		let tracking = 100.0 * 48.0 / 1000.0;
		assert!(close(
			tracked.lines[0].inline_length,
			plain.lines[0].inline_length + 3.0 * tracking
		));
		// Start (right) aligned: the line's right edge is the first letter's ink edge.
		let first = tracked
			.clusters
			.iter()
			.find(|cluster| cluster.byte_range.start == 0)
			.unwrap();
		assert!(close(first.bounds.max_x, 0.0), "{:?}", first.bounds);
		let last = tracked
			.clusters
			.iter()
			.find(|cluster| cluster.byte_range.start == 6)
			.unwrap();
		assert!(close(last.bounds.min_x, tracked.lines[0].bounds.min_x));
	}

	/// Inline span of the glyph advances of the non-space clusters of `line` (the tracking and
	/// kerning around the line's content excluded).
	fn content_span(result: &TextLayout, line: usize) -> (f32, f32) {
		result.clusters[result.lines[line].cluster_range.clone()]
			.iter()
			.filter(|cluster| !cluster.is_whitespace)
			.flat_map(|cluster| &result.glyphs[cluster.glyph_range.clone()])
			.fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), glyph| {
				(min.min(glyph.x), max.max(glyph.x + glyph.advance))
			})
	}

	/// Every line's content lies inside an area box `width` wide (centered on the origin).
	fn assert_lines_fit(result: &TextLayout, width: f32) {
		for line in 0..result.lines.len() {
			let (min, max) = content_span(result, line);
			assert!(
				max - min <= width + 0.5,
				"{width}: line {line} is {} px wide",
				max - min
			);
			assert!(
				min >= -width * 0.5 - 0.5 && max <= width * 0.5 + 0.5,
				"{width}: {min}..{max}"
			);
		}
	}

	/// Wraps of right-to-left area text measure each line in logical order: the visually last
	/// (logical first) cluster's tracking still separates it from its logical successor, so the
	/// first line never overflows by one tracking gap.
	#[test]
	fn right_to_left_wrap_counts_every_tracking_gap() {
		let catalog = bundled();
		let text = "אב גד הו";
		let tracked = |document: &mut TextDocument| document.default_style.tracking = 500.0;
		let mut first = horizontal("אב גד");
		tracked(&mut first);
		let (min, max) = content_span(&layout(&first, &catalog), 0);
		let first_width = max - min;
		assert_eq!(first.default_style.font_size, 48.0);
		let tracking = 500.0 * 48.0 / 1000.0;

		// Just wide enough: the first two words share the line (no premature wrap).
		let mut document = area(text, first_width + 1.0, 600.0, OverflowMode::Visible);
		tracked(&mut document);
		let result = layout(&document, &catalog);
		assert_eq!(line_text(&result, text, 0).trim_end(), "אב גד", "{:?}", result.lines);
		assert_lines_fit(&result, first_width + 1.0);
		// Narrower than the two words: they no longer share the line, which used to overflow by
		// the one tracking gap left uncounted.
		for width in [first_width - tracking * 0.5, first_width - tracking + 1.0] {
			let mut document = area(text, width, 600.0, OverflowMode::Visible);
			tracked(&mut document);
			let result = layout(&document, &catalog);
			assert_eq!(
				line_text(&result, text, 0).trim_end(),
				"אב",
				"{width}: {:?}",
				result.lines
			);
			assert_lines_fit(&result, width);
		}
	}

	/// Manual kerning after a line's logical last cluster opens a gap to the next line, never
	/// inside it: right-to-left lines neither wrap early (positive) nor overflow (negative).
	#[test]
	fn right_to_left_wrap_ignores_kerning_after_the_line_end() {
		let catalog = bundled();
		let text = "אב גד הו";
		let (min, max) = content_span(&layout(&horizontal("אב גד"), &catalog), 0);
		let first_width = max - min;
		let dalet = text.find('ד').unwrap();
		let kerned = |width: f32, at: usize, value: f32| {
			let mut document = area(text, width, 600.0, OverflowMode::Visible);
			document.kerning_overrides.push(KerningOverride::new(at, value));
			layout(&document, &catalog)
		};

		// ד|" " opens by one em: "אב גד" still shares the first line.
		let width = first_width + 1.0;
		let result = kerned(width, dalet, 1000.0);
		assert_eq!(line_text(&result, text, 0).trim_end(), "אב גד", "{:?}", result.lines);
		assert_lines_fit(&result, width);

		// ד|" " closes by one em: the content is no narrower, so a narrower box still wraps it.
		for width in [first_width - 10.0, first_width - 40.0] {
			let result = kerned(width, dalet, -1000.0);
			assert_eq!(
				line_text(&result, text, 0).trim_end(),
				"אב",
				"{width}: {:?}",
				result.lines
			);
			assert_lines_fit(&result, width);
		}

		// Kerning inside the first line counts: א|ב opening by half an em pushes "גד" down.
		let width = first_width + 1.0;
		let result = kerned(width, 0, 500.0);
		assert_eq!(line_text(&result, text, 0).trim_end(), "אב", "{:?}", result.lines);
		assert_lines_fit(&result, width);
		// … and closing it by half an em makes room for a narrower box.
		let width = first_width - 20.0;
		let result = kerned(width, 0, -500.0);
		assert_eq!(line_text(&result, text, 0).trim_end(), "אב גד", "{:?}", result.lines);
		assert_lines_fit(&result, width);
	}

	/// Sweeps area widths across every break point of `text` (from just wider than its widest
	/// word up to its full length) with `value` of manual kerning at `at`, and checks that no
	/// wrapped line overflows the box.
	fn assert_kerned_wraps_fit(text: &str, at: usize, value: f32, step: f32) {
		let catalog = bundled();
		let widest_word = text
			.split(' ')
			.map(|word| {
				let (min, max) = content_span(&layout(&horizontal(word), &catalog), 0);
				max - min
			})
			.fold(0.0_f32, f32::max);
		let mut full = horizontal(text);
		full.kerning_overrides.push(KerningOverride::new(at, value));
		let full_length = layout(&full, &catalog).lines[0].inline_length;
		let mut width = widest_word + 1.0;
		let mut wrapped = 0;
		while width <= full_length + 1.0 {
			let mut document = area(text, width, 600.0, OverflowMode::Visible);
			document.kerning_overrides.push(KerningOverride::new(at, value));
			let result = layout(&document, &catalog);
			wrapped += usize::from(result.lines.len() > 1);
			assert_lines_fit(&result, width);
			width += step;
		}
		assert!(wrapped > 0, "{text}: the sweep never wraps");
	}

	/// Manual kerning on a line's logical last non-space cluster, followed by the space hanging
	/// at a soft wrap, is never placed inside the line: in "abc אב גד def" wrapping before
	/// "def", ד's kerning would otherwise open on ד's visual left, inside the left-to-right line.
	#[test]
	fn kerning_before_a_hanging_space_never_overflows_the_wrap() {
		let text = "abc אב גד def";
		let dalet = text.find('ד').unwrap();
		for value in [200.0, 900.0] {
			assert_kerned_wraps_fit(text, dalet, value, 0.5);
			assert_kerned_wraps_fit(text, dalet, value, 0.13);
		}
		let text = "אב abc def גד";
		let f = text.find('f').unwrap();
		assert_kerned_wraps_fit(text, f, 200.0, 0.5);
		assert_kerned_wraps_fit(text, f, 200.0, 0.13);
	}

	#[test]
	fn tracking_is_uniform_across_direction_boundaries() {
		let catalog = bundled();
		// Visually "abc " + "ג ב א" + " def": two direction boundaries inside the line.
		let text = "abc אבג def";
		let plain = layout(&horizontal(text), &catalog);
		let mut document = horizontal(text);
		document.default_style.tracking = 500.0;
		let tracked = layout(&document, &catalog);
		let tracking = 500.0 * 48.0 / 1000.0;
		assert!(close(tracking, 24.0));
		let x = |result: &TextLayout, start: usize| {
			let cluster = result
				.clusters
				.iter()
				.find(|cluster| cluster.byte_range.start == start)
				.unwrap();
			result.glyphs[cluster.glyph_range.start].x
		};
		let mut visual: Vec<usize> = plain.clusters.iter().map(|cluster| cluster.byte_range.start).collect();
		visual.sort_by(|a, b| x(&plain, *a).total_cmp(&x(&plain, *b)));
		assert_eq!(visual, vec![0, 1, 2, 3, 8, 6, 4, 10, 11, 12, 13]);
		for pair in visual.windows(2) {
			let gap = (x(&tracked, pair[1]) - x(&tracked, pair[0])) - (x(&plain, pair[1]) - x(&plain, pair[0]));
			assert!((gap - tracking).abs() < 1e-3, "{pair:?}: {gap}");
		}
		assert!(close(
			tracked.lines[0].inline_length,
			plain.lines[0].inline_length + 10.0 * tracking
		));
		// Cluster boxes tile the line: each starts where its visual predecessor ends.
		for pair in visual.windows(2) {
			let cluster = |start: usize| {
				tracked
					.clusters
					.iter()
					.find(|cluster| cluster.byte_range.start == start)
					.unwrap()
			};
			let (left, right) = (cluster(pair[0]), cluster(pair[1]));
			assert!(
				close(left.inline_pos + left.inline_advance, right.inline_pos),
				"{pair:?}"
			);
		}
	}

	#[test]
	fn wrapped_lines_keep_the_paragraph_bidi_context() {
		let catalog = bundled();
		// A right-to-left override (RLO … PDF) spanning soft wraps: every wrapped line stays
		// overridden, although only the first line contains the RLO.
		let text = "\u{202E}abc def ghi\u{202C}";
		let result = layout(&area(text, 100.0, 600.0, OverflowMode::Visible), &catalog);
		assert!(result.lines.len() >= 3, "{:?}", result.lines);
		let ghi = text.find("ghi").unwrap();
		let line = result
			.lines
			.iter()
			.position(|line| line.byte_range.contains(&ghi))
			.unwrap();
		assert!(line > 0, "ghi wrapped onto its own line");
		assert!(!result.lines[line].is_rtl, "the paragraph itself is left to right");
		let cluster = |start: usize| {
			result
				.clusters
				.iter()
				.find(|cluster| cluster.byte_range.start == start)
				.unwrap()
		};
		for start in ghi..ghi + 3 {
			assert!(cluster(start).is_rtl, "{start} is overridden");
		}
		let glyph_x = |start: usize| result.glyphs[cluster(start).glyph_range.start].x;
		assert!(glyph_x(ghi) > glyph_x(ghi + 1) && glyph_x(ghi + 1) > glyph_x(ghi + 2));

		// An isolate spanning a wrap keeps its direction too, and the trailing PDI / spaces of
		// each line fall back to the paragraph level (rule L1).
		let text = "\u{2067}abc def\u{2069}";
		let result = layout(&area(text, 100.0, 600.0, OverflowMode::Visible), &catalog);
		let def = text.find("def").unwrap();
		let line = result
			.lines
			.iter()
			.position(|line| line.byte_range.contains(&def))
			.unwrap();
		assert!(line > 0);
		let def_cluster = result
			.clusters
			.iter()
			.find(|cluster| cluster.byte_range.start == def)
			.unwrap();
		assert!(
			!def_cluster.is_rtl,
			"latin inside an RTL isolate is level 2 (left to right)"
		);
	}

	#[test]
	fn line_reset_rule_applies_to_trailing_whitespace() {
		let bidi = ParagraphBidi::new("abc \u{05D0}\u{05D1} \u{2069}  ");
		assert!(!bidi.base_level.is_rtl());
		let levels = bidi.line_levels(0..bidi.levels.len());
		let trailing = "abc \u{05D0}\u{05D1}".len();
		assert!(levels[trailing..].iter().all(|level| *level == bidi.base_level));
		assert!(levels[4].is_rtl(), "the Hebrew letters stay right to left");
	}

	#[test]
	fn shrink_to_fit_in_vertical_text() {
		let catalog = bundled();
		let mut document = area(
			"あいうえおかきくけこさしすせそ",
			100.0,
			200.0,
			OverflowMode::ShrinkToFit,
		);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		let result = layout(&document, &catalog);
		assert!(result.shrink_scale < 1.0);
		let bounds = result.layout_bounds;
		for line in &result.lines {
			assert!(line.bounds.min_x >= bounds.min_x - 0.05 && line.bounds.max_x <= bounds.max_x + 0.05);
		}
		for cluster in &result.clusters {
			assert!(cluster.bounds.max_y <= bounds.max_y + 0.05);
		}
	}

	#[test]
	fn block_start_and_first_baseline_stay_put_when_lines_are_added() {
		let catalog = bundled();
		for block in [BlockAlign::Start, BlockAlign::FirstBaseline] {
			for box_mode in [
				BoxMode::Point,
				BoxMode::Area {
					width: 300.0,
					height: 400.0,
					overflow: OverflowMode::Visible,
				},
			] {
				let lay = |text: &str| {
					let mut document = TextDocument::new(text);
					document.paragraph.block_alignment = block;
					document.paragraph.box_mode = box_mode;
					layout(&document, &catalog)
				};
				let one = lay("The quick");
				let two = lay("The quick\nbrown fox");
				let wrapped = lay(PANGRAM);
				let mut others = vec![&two];
				if box_mode != BoxMode::Point {
					others.push(&wrapped);
				}
				for other in others {
					assert!(other.lines.len() > 1);
					assert!(close(
						other.lines[0].baseline_or_center,
						one.lines[0].baseline_or_center
					));
					assert!(close(other.lines[0].bounds.min_y, one.lines[0].bounds.min_y));
				}
			}
		}
		// End pins the last line's bottom.
		let lay_end = |text: &str| {
			let mut document = TextDocument::new(text);
			document.paragraph.block_alignment = BlockAlign::End;
			layout(&document, &catalog)
		};
		let one = lay_end("ab");
		let two = lay_end("cd\nab");
		assert!(close(one.lines[0].bounds.max_y, two.lines[1].bounds.max_y));
	}

	#[test]
	fn baseline_shift_grows_line_and_cluster_bounds() {
		let catalog = bundled();
		let plain = layout(&horizontal("ab"), &catalog);
		let mut document = horizontal("ab");
		document.spans.push(crate::model::rich_text::StyleSpan::new(
			1,
			2,
			crate::model::style::CharacterStylePatch {
				baseline_shift: Some(40.0),
				..Default::default()
			},
		));
		let shifted = layout(&document, &catalog);
		assert!(close(shifted.glyphs[1].y, plain.glyphs[1].y - 40.0));
		assert!(close(shifted.lines[0].bounds.min_y, plain.lines[0].bounds.min_y - 40.0));
		assert!(close(
			shifted.clusters[1].bounds.min_y,
			plain.clusters[1].bounds.min_y - 40.0
		));
		// Font metrics (and therefore alignment) are unchanged.
		assert!(close(shifted.lines[0].ascent, plain.lines[0].ascent));
		assert!(close(shifted.layout_bounds.min_y, plain.layout_bounds.min_y - 40.0));

		let mut vertical_document = vertical("ab");
		vertical_document.default_style.baseline_shift = 10.0;
		let plain_vertical = layout(&vertical("ab"), &catalog);
		let shifted_vertical = layout(&vertical_document, &catalog);
		assert!(close(
			shifted_vertical.lines[0].bounds.max_x,
			plain_vertical.lines[0].bounds.max_x + 10.0
		));
	}

	#[test]
	fn non_finite_tracking_and_scales_are_ignored() {
		let catalog = bundled();
		let plain = layout(&horizontal("abc"), &catalog);
		for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
			let mut document = horizontal("abc");
			document.default_style.tracking = value;
			let result = layout(&document, &catalog);
			for (glyph, expected) in result.glyphs.iter().zip(&plain.glyphs) {
				assert!(glyph.x.is_finite() && glyph.y.is_finite());
				assert!(close(glyph.x, expected.x));
			}
			assert!(result.layout_bounds.width().is_finite());

			let mut document = horizontal("abc");
			document.default_style.horizontal_scale = value;
			let result = layout(&document, &catalog);
			assert!(result.glyphs.iter().all(|glyph| glyph.x.is_finite()));
		}
	}

	#[test]
	fn horizontal_scale_scales_advances() {
		let catalog = bundled();
		let plain = layout(&horizontal("Hello"), &catalog);
		let mut document = horizontal("Hello");
		document.default_style.horizontal_scale = 2.0;
		let wide = layout(&document, &catalog);
		assert!(close(wide.lines[0].inline_length, plain.lines[0].inline_length * 2.0));
		for (wide, plain) in wide.glyphs.iter().zip(&plain.glyphs) {
			assert!(close(wide.advance, plain.advance * 2.0));
			assert_eq!(wide.scale_xy, [2.0, 1.0]);
		}
		let mut document = horizontal("Hello");
		document.default_style.vertical_scale = 2.0;
		let tall = layout(&document, &catalog);
		assert!(close(tall.lines[0].ascent, plain.lines[0].ascent * 2.0));
		assert!(close(tall.lines[0].inline_length, plain.lines[0].inline_length));
	}

	#[test]
	fn synthetic_small_caps_track_proportionally() {
		let catalog = bundled();
		let mut document = horizontal("Abc");
		document.default_style.text_transform = crate::model::style::TextTransform::SmallCaps;
		let plain = layout(&document, &catalog);
		document.default_style.tracking = 100.0;
		let tracked = layout(&document, &catalog);
		let font_size = tracked.glyphs[1].font_size;
		// The gap after "b" uses the run's (possibly synthetic 0.75×) size.
		let extra = tracked.clusters[1].inline_advance - plain.clusters[1].inline_advance;
		assert!(close(extra, 100.0 * font_size / 1000.0), "{extra} at {font_size}px");
	}

	#[test]
	fn layout_never_reads_glyph_outlines() {
		let catalog = bundled();
		OUTLINE_READS.with(|reads| reads.set(0));
		let result = layout(&area(PANGRAM, 300.0, 100.0, OverflowMode::ShrinkToFit), &catalog);
		let _ = layout(&vertical("abc\ndef"), &catalog);
		assert_eq!(OUTLINE_READS.with(std::cell::Cell::get), 0);
		assert!(!result.visual_bounds.is_empty());
		let ink = result.compute_ink_bounds();
		assert!(OUTLINE_READS.with(std::cell::Cell::get) > 0);
		// The cheap bounds contain the exact ink of plain upright text.
		assert!(ink.min_x >= result.visual_bounds.min_x - 1.0 && ink.max_x <= result.visual_bounds.max_x + 1.0);
	}

	fn tate_chu_yoko_span(document: &mut TextDocument, range: Range<usize>) {
		document.spans.push(crate::model::rich_text::StyleSpan::new(
			range.start,
			range.end,
			crate::model::style::CharacterStylePatch {
				tate_chu_yoko: Some(true),
				..Default::default()
			},
		));
	}

	fn tcy_clusters(result: &TextLayout) -> Vec<&LaidOutCluster> {
		result
			.clusters
			.iter()
			.filter(|cluster| cluster.is_tate_chu_yoko())
			.collect()
	}

	fn tcy_glyphs(result: &TextLayout) -> Vec<&LaidOutGlyph> {
		result
			.glyphs
			.iter()
			.filter(|glyph| glyph.orientation == GlyphOrientation::TateChuYoko)
			.collect()
	}

	fn union(clusters: &[&LaidOutCluster]) -> Rect {
		clusters
			.iter()
			.map(|cluster| cluster.bounds)
			.reduce(|a, b| a.union(&b))
			.unwrap()
	}

	const EM: f32 = crate::model::style::DEFAULT_FONT_SIZE;

	#[test]
	fn manual_tate_chu_yoko_sets_a_horizontal_run_in_one_em() {
		let catalog = bundled();
		let mut document = vertical("あ12い");
		tate_chu_yoko_span(&mut document, 3..5);
		let result = layout(&document, &catalog);

		let glyphs = tcy_glyphs(&result);
		assert_eq!(glyphs.len(), 2);
		assert!(
			glyphs
				.iter()
				.all(|glyph| glyph.rotation_deg == 0.0 && !glyph.is_vertical_origin)
		);
		assert!(close(glyphs[0].y, glyphs[1].y), "shared baseline");
		assert!(glyphs[1].x > glyphs[0].x, "advances horizontally");

		// One cluster per grapheme, side by side inside the unit's slot.
		let clusters = tcy_clusters(&result);
		let ranges: Vec<_> = clusters.iter().map(|cluster| cluster.byte_range.clone()).collect();
		assert_eq!(ranges, vec![3..4, 4..5]);
		assert!(close(clusters[0].bounds.max_x, clusters[1].bounds.min_x));
		assert!(clusters[0].bounds.width() > 0.0 && clusters[1].bounds.width() > 0.0);
		assert!(
			clusters
				.iter()
				.all(|cluster| close(cluster.inline_pos, clusters[0].inline_pos))
		);
		for cluster in &clusters {
			assert!(close(cluster.anchor_point[0], cluster.bounds.center()[0]));
			assert!(cluster.bounds.contains(cluster.anchor_point));
		}
		let unit = union(&clusters);
		let axis = -result.lines[0].baseline_or_center;
		assert!(close(unit.center()[0], axis), "centered on the column axis");
		assert!(unit.width() <= EM + 1e-3);
		assert!(close(unit.height(), EM));

		// The ascent / descent box is centered in the slot (+Y down).
		let metrics = layout(&horizontal("1"), &catalog).lines[0].clone();
		let expected = unit.min_y + (EM + metrics.ascent - metrics.descent) * 0.5;
		assert!(close(glyphs[0].y, expected), "{} vs {expected}", glyphs[0].y);

		// The unit occupies exactly one em along the column.
		let before = &result.clusters[0];
		let after = result
			.clusters
			.iter()
			.find(|cluster| cluster.byte_range == (5..8))
			.unwrap();
		assert!(close(clusters[0].inline_pos, before.inline_pos + before.inline_advance));
		assert!(close(after.inline_pos - clusters[0].inline_pos, EM));
		assert!(after.bounds.min_y >= unit.max_y - 1e-3);
		assert_eq!(after.orientation, GlyphOrientation::Upright);
	}

	#[test]
	fn wide_tate_chu_yoko_is_compressed_into_one_em() {
		let catalog = bundled();
		let plain_width = layout(&horizontal("1234"), &catalog).lines[0].inline_length;
		assert!(plain_width > EM * 1.5, "the probe text must be wider than 1em");
		let mut document = vertical("1234");
		document.default_style.tate_chu_yoko = true;
		let result = layout(&document, &catalog);
		let glyphs = tcy_glyphs(&result);
		assert_eq!(glyphs.len(), 4);
		let compress = (EM / plain_width).max(MIN_TATE_CHU_YOKO_COMPRESS);
		for glyph in &glyphs {
			assert!(glyph.scale_xy[0] < 1.0);
			assert!(close(glyph.scale_xy[0], compress));
			assert!(close(glyph.scale_xy[1], 1.0));
		}
		let unit = union(&tcy_clusters(&result));
		assert!(unit.width() <= EM + 1e-3, "{}", unit.width());
		assert!(close(result.lines[0].inline_length, EM));
		let ink = result.compute_ink_bounds();
		assert!(ink.width() <= EM * 1.1, "ink {ink:?}");
	}

	#[test]
	fn automatic_tate_chu_yoko_digits() {
		let catalog = bundled();
		let text = "2026年12月3日A2年";
		let mut document = vertical(text);
		document.paragraph.auto_tate_chu_yoko_digits = 2;
		let result = layout(&document, &catalog);
		let ranges: Vec<_> = tcy_clusters(&result)
			.iter()
			.map(|cluster| cluster.byte_range.clone())
			.collect();
		assert_eq!(ranges, vec![7..8, 8..9, 12..13]);
		for cluster in &result.clusters {
			let slice = &text[cluster.byte_range.clone()];
			let glyphs = &result.glyphs[cluster.glyph_range.clone()];
			if matches!(slice, "2" | "0" | "6" | "A") && !cluster.is_tate_chu_yoko() {
				assert_eq!(cluster.orientation, GlyphOrientation::Sideways, "{slice}");
				assert!(glyphs.iter().all(|glyph| glyph.rotation_deg == 90.0));
			}
		}
		// "2026" and "A2" stay sideways.
		let sideways: String = result
			.clusters
			.iter()
			.filter(|cluster| cluster.orientation == GlyphOrientation::Sideways)
			.map(|cluster| &text[cluster.byte_range.clone()])
			.collect();
		assert_eq!(sideways, "2026A2");
		// Two units of one em each, the "3" unit narrower than the "12" unit.
		let clusters = tcy_clusters(&result);
		let twelve = union(&clusters[..2]);
		let three = clusters[2].bounds;
		assert!(close(twelve.height(), EM) && close(three.height(), EM));
		assert!(three.width() < twelve.width());
		let axis = -result.lines[0].baseline_or_center;
		assert!(close(three.center()[0], axis) && close(twelve.center()[0], axis));

		// Disabled by default.
		let result = layout(&vertical(text), &catalog);
		assert!(tcy_clusters(&result).is_empty());
		// Explicit orientation opts out of the automatic detection.
		document.default_style.text_orientation = TextOrientation::Upright;
		assert!(tcy_clusters(&layout(&document, &catalog)).is_empty());
	}

	/// Every tate-chu-yoko unit (consecutive tate-chu-yoko clusters) sits on one line.
	fn assert_units_on_one_line(result: &TextLayout) {
		for pair in result.clusters.windows(2) {
			if pair[0].is_tate_chu_yoko()
				&& pair[1].is_tate_chu_yoko()
				&& pair[0].byte_range.end == pair[1].byte_range.start
			{
				assert_eq!(pair[0].line_index, pair[1].line_index, "unit split: {pair:?}");
			}
		}
	}

	#[test]
	fn wrapping_never_splits_a_tate_chu_yoko_unit() {
		let catalog = bundled();
		let advance = layout(&vertical("あ"), &catalog).lines[0].inline_length;

		// Normal breaking: "12" does not fit after "あい" and moves to the next column whole.
		let text = "あい12う";
		let mut document = area(text, 400.0, advance * 2.0 + EM * 0.5, OverflowMode::Visible);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		tate_chu_yoko_span(&mut document, 6..8);
		let result = layout(&document, &catalog);
		assert!(result.lines.len() >= 2);
		assert_units_on_one_line(&result);
		assert_eq!(line_text(&result, text, 0), "あい");
		assert!(line_text(&result, text, 1).starts_with("12"));

		// Break anywhere, column shorter than the unit: the unit still stays together.
		let text = "1234あ";
		let mut document = area(text, 400.0, EM * 0.5, OverflowMode::Visible);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.line_break = LineBreakMode::Anywhere;
		tate_chu_yoko_span(&mut document, 0..4);
		let result = layout(&document, &catalog);
		assert_units_on_one_line(&result);
		assert_eq!(line_text(&result, text, 0), "1234");

		// Automatic units behave the same, and justification never opens gaps inside them.
		let text = "あ12いう34え56お";
		let mut document = area(text, 400.0, advance * 2.0 + EM * 1.2, OverflowMode::Visible);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.auto_tate_chu_yoko_digits = 2;
		document.paragraph.alignment = TextAlign::Justify;
		let result = layout(&document, &catalog);
		assert!(result.lines.len() >= 2);
		assert_units_on_one_line(&result);
		for pair in tcy_clusters(&result).windows(2) {
			if pair[0].byte_range.end == pair[1].byte_range.start {
				assert!(close(pair[0].inline_pos, pair[1].inline_pos));
				assert!(close(pair[0].bounds.max_x, pair[1].bounds.min_x));
			}
		}
	}

	#[test]
	fn tate_chu_yoko_shrinks_to_fit_with_its_slot() {
		let catalog = bundled();
		let mut document = area("あ12いう34えお56かき78くけ", 100.0, 200.0, OverflowMode::ShrinkToFit);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.auto_tate_chu_yoko_digits = 2;
		document.default_style.text_transform = crate::model::style::TextTransform::Uppercase;
		let result = layout(&document, &catalog);
		assert!(result.shrink_scale < 1.0);
		assert_units_on_one_line(&result);
		let size = EM * result.shrink_scale;
		let clusters = tcy_clusters(&result);
		assert_eq!(clusters.len(), 8);
		for cluster in &clusters {
			assert!(close(cluster.bounds.height(), size));
			assert!(cluster.bounds.max_y <= result.layout_bounds.max_y + 0.05);
			assert!(cluster.bounds.min_x >= result.layout_bounds.min_x - 0.05);
		}
	}

	#[test]
	fn tate_chu_yoko_is_a_no_op_in_horizontal_text() {
		let catalog = bundled();
		let plain = layout(&horizontal("a12b 3"), &catalog);
		let mut document = horizontal("a12b 3");
		tate_chu_yoko_span(&mut document, 1..3);
		document.paragraph.auto_tate_chu_yoko_digits = 2;
		let result = layout(&document, &catalog);
		assert!(tcy_clusters(&result).is_empty());
		assert_eq!(result.glyphs.len(), plain.glyphs.len());
		for (glyph, expected) in result.glyphs.iter().zip(&plain.glyphs) {
			assert_eq!(glyph.orientation, GlyphOrientation::Upright);
			assert_eq!(glyph.glyph_id, expected.glyph_id);
			assert!(close(glyph.x, expected.x) && close(glyph.y, expected.y));
			assert_eq!(glyph.scale_xy, [1.0, 1.0]);
		}
		assert_eq!(result.clusters, plain.clusters);
	}

	#[test]
	fn character_scales_in_vertical_text() {
		let catalog = bundled();
		let scaled = |text: &str, h: f32, v: f32| {
			let mut document = vertical(text);
			document.default_style.horizontal_scale = h;
			document.default_style.vertical_scale = v;
			layout(&document, &catalog)
		};
		let extent = |result: &TextLayout| result.lines[0].ascent + result.lines[0].descent;

		// Upright: vertical scale stretches along the column, horizontal across it.
		let plain = scaled("あい", 1.0, 1.0);
		let tall = scaled("あい", 1.0, 2.0);
		assert!(close(tall.lines[0].inline_length, plain.lines[0].inline_length * 2.0));
		assert!(close(
			tall.clusters[1].bounds.height(),
			plain.clusters[1].bounds.height() * 2.0
		));
		assert!(close(extent(&tall), extent(&plain)));
		let wide = scaled("あい", 2.0, 1.0);
		assert!(close(wide.lines[0].inline_length, plain.lines[0].inline_length));
		assert!(close(extent(&wide), extent(&plain) * 2.0));
		assert!(close(
			wide.clusters[0].bounds.width(),
			plain.clusters[0].bounds.width() * 2.0
		));

		// Sideways: the glyph's own x runs down the column.
		let plain = scaled("ab", 1.0, 1.0);
		let wide = scaled("ab", 2.0, 1.0);
		assert!(close(wide.lines[0].inline_length, plain.lines[0].inline_length * 2.0));
		assert!(close(extent(&wide), extent(&plain)));
		let tall = scaled("ab", 1.0, 2.0);
		assert!(close(tall.lines[0].inline_length, plain.lines[0].inline_length));
		assert!(close(extent(&tall), extent(&plain) * 2.0));
		assert!(tall.glyphs.iter().all(|glyph| glyph.scale_xy == [1.0, 2.0]));
		for (tall, plain) in tall.glyphs.iter().zip(&plain.glyphs) {
			assert!(close(tall.y, plain.y));
		}

		// Tate-chu-yoko: the slot follows the vertical scale, the fit width the horizontal one.
		let mut document = vertical("12");
		document.default_style.tate_chu_yoko = true;
		document.default_style.vertical_scale = 2.0;
		let tall = layout(&document, &catalog);
		assert!(close(union(&tcy_clusters(&tall)).height(), EM * 2.0));
		assert!(close(tall.lines[0].inline_length, EM * 2.0));
		document.default_style.vertical_scale = 1.0;
		document.default_style.horizontal_scale = 0.5;
		let narrow = layout(&document, &catalog);
		assert!(union(&tcy_clusters(&narrow)).width() <= EM * 0.5 + 1e-3);
		assert!(narrow.glyphs.iter().all(|glyph| glyph.scale_xy[0] < 0.5));
	}

	#[test]
	fn baseline_shift_moves_vertical_glyphs_across_the_column() {
		let catalog = bundled();
		let mut plain = vertical("あb12");
		plain.paragraph.auto_tate_chu_yoko_digits = 2;
		let mut shifted = plain.clone();
		shifted.default_style.baseline_shift = 10.0;
		let plain = layout(&plain, &catalog);
		let shifted = layout(&shifted, &catalog);
		assert_eq!(plain.glyphs.len(), shifted.glyphs.len());
		// +X (right, towards the block start) for upright, sideways and tate-chu-yoko glyphs.
		for (shifted, plain) in shifted.glyphs.iter().zip(&plain.glyphs) {
			assert!(close(shifted.x, plain.x + 10.0), "{:?}", shifted.orientation);
			assert!(close(shifted.y, plain.y));
		}
		for (shifted, plain) in shifted.clusters.iter().zip(&plain.clusters) {
			if shifted.is_tate_chu_yoko() {
				assert!(close(shifted.bounds.min_x, plain.bounds.min_x + 10.0));
				assert!(close(shifted.bounds.max_x, plain.bounds.max_x + 10.0));
			} else {
				assert!(shifted.bounds.max_x > plain.bounds.max_x);
			}
		}
	}

	#[test]
	fn character_transforms_apply_in_vertical_text() {
		let catalog = bundled();
		let mut document = vertical("ab 12");
		document.paragraph.auto_tate_chu_yoko_digits = 2;
		document.default_style.text_transform = crate::model::style::TextTransform::Uppercase;
		document.default_style.faux_bold = 2.0;
		document.default_style.faux_italic = 12.0;
		let result = layout(&document, &catalog);
		let mut upper = vertical("AB 12");
		upper.paragraph.auto_tate_chu_yoko_digits = 2;
		let upper = layout(&upper, &catalog);
		let ids = |result: &TextLayout| result.glyphs.iter().map(|glyph| glyph.glyph_id).collect::<Vec<_>>();
		assert_eq!(ids(&result), ids(&upper));
		for glyph in &result.glyphs {
			assert_eq!(glyph.faux_bold, 2.0);
			assert_eq!(glyph.faux_italic, 12.0);
		}
		assert!(!tcy_glyphs(&result).is_empty());
		// Faux bold grows the cheap visual bounds.
		assert!(result.visual_bounds.width() > upper.visual_bounds.width());

		// Synthetic small caps in a sideways run stay centered on the column axis.
		let mut document = vertical("Ab");
		document.default_style.text_transform = crate::model::style::TextTransform::SmallCaps;
		let result = layout(&document, &catalog);
		let axis = -result.lines[0].baseline_or_center;
		for glyph in &result.glyphs {
			assert_eq!(glyph.rotation_deg, 90.0);
			let ink = glyph_ink_bounds(glyph).unwrap();
			assert!(ink.min_x < axis && ink.max_x > axis);
		}
	}
}
