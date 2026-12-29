//! Run itemization and OpenType shaping with `harfrust`.
//!
//! A line (text between explicit newlines) is split into runs wherever the style span, the
//! resolved (fallback) font, the BiDi embedding level, the vertical glyph orientation, the
//! tate-chu-yoko unit or the synthetic small-caps scale changes. Each run is shaped on its own:
//!
//! * horizontal text: `LeftToRight` / `RightToLeft` (from `unicode-bidi`), runs returned in
//!   visual order;
//! * vertical upright runs: `TopToBottom` with `vert` / `vrt2` (and `vpal` / `vkrn`);
//! * vertical sideways runs: `LeftToRight`, rotated 90° clockwise by the layout;
//! * tate-chu-yoko (縦中横) runs in vertical text: `LeftToRight` without `vert` / `vrt2`, set
//!   upright and horizontally inside a one-em slot of the column by the layout. A unit is a
//!   contiguous `CharacterStyle::tate_chu_yoko` range, or a short run of ASCII digits found by
//!   [`ParagraphStyle::auto_tate_chu_yoko_digits`](crate::model::paragraph::ParagraphStyle).
//!
//! Positions are returned in px with harfrust's sign convention (+Y up); per-style scales,
//! tracking and manual kerning are applied by [`crate::layout`].

use std::collections::HashMap;
use std::ops::Range;

use harfrust::font::{BuiltinFontFuncs, FontFuncs};
use harfrust::{
	BufferClusterLevel, Direction, Feature, ShapeOptions, ShaperData, ShaperInstance, Tag, UnicodeBuffer, Variation,
};
use skrifa::instance::{Location, Size};
use skrifa::raw::TableProvider;
use skrifa::raw::tables::layout::LangSys;
use skrifa::{FontRef, MetadataProvider};
use unicode_bidi::{BidiClass, BidiInfo, Level};
use unicode_properties::{EmojiStatus, UnicodeEmoji};
use unicode_segmentation::UnicodeSegmentation;

use crate::font_catalog::{FontCatalog, FontKey, ResolvedFont, ResolvedFontData};
use crate::model::document::EvaluatedText;
use crate::model::font::{FontSpec, FontTag, FontVariationAxisValue};
use crate::model::paragraph::WritingMode;
use crate::model::rich_text::style_boundaries;
use crate::model::style::{CharacterStyle, TextOrientation, TextTransform};

/// Size of synthesized small capitals relative to the font size, used when a font has no `smcp`.
pub const SYNTHETIC_SMALL_CAPS_SCALE: f32 = 0.75;

/// How a glyph stands in its line. Always [`GlyphOrientation::Upright`] in horizontal text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GlyphOrientation {
	/// Drawn unrotated (horizontal text, or upright CJK in vertical text).
	#[default]
	Upright,
	/// Rotated 90° clockwise inside vertical text (Latin, digits, …).
	Sideways,
	/// Upright, laid out horizontally inside a one-em slot of a vertical line (縦中横).
	TateChuYoko,
}

/// One shaped glyph. Values are px at the run's font size, harfrust convention (+Y up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedGlyph {
	pub glyph_id: u32,
	/// Byte offset (in [`EvaluatedText::text`]) of the cluster this glyph belongs to.
	pub cluster: usize,
	pub x_advance: f32,
	/// Negative for vertical (top to bottom) runs.
	pub y_advance: f32,
	pub x_offset: f32,
	pub y_offset: f32,
}

/// A shaped run: one font, one style, one direction.
#[derive(Debug, Clone)]
pub struct ShapedRun {
	/// Byte range in [`EvaluatedText::text`].
	pub range: Range<usize>,
	pub font: ResolvedFontData,
	/// Effective style of the run (style at `range.start`).
	pub style: CharacterStyle,
	/// Shaping size in px: `style.font_size`, times [`SYNTHETIC_SMALL_CAPS_SCALE`] for synthesized
	/// small capitals.
	pub font_size: f32,
	/// Variable font coordinates actually applied (spec variations plus `wght` from the weight).
	pub variations: Vec<FontVariationAxisValue>,
	/// BiDi embedding level (always `0` in vertical text).
	pub level: u8,
	pub orientation: GlyphOrientation,
	/// Tate-chu-yoko unit of the run (numbered per line), set exactly when `orientation` is
	/// [`GlyphOrientation::TateChuYoko`]. Consecutive runs with the same unit (a font fallback
	/// or style change inside the unit) are laid out as one indivisible slot.
	pub tcy_unit: Option<u32>,
	/// Shaped `TopToBottom` (vertical upright run).
	pub vertical: bool,
	/// Font ascent in px (positive, above the baseline).
	pub ascent: f32,
	/// Font descent in px (positive, below the baseline).
	pub descent: f32,
	/// In visual order.
	pub glyphs: Vec<ShapedGlyph>,
	/// The requested font was not found, or a character has no font at all.
	pub missing_font: bool,
}

impl ShapedRun {
	pub fn is_rtl(&self) -> bool {
		self.level % 2 == 1
	}
}

/// The shaped runs of one line, in visual order.
#[derive(Debug, Clone, Default)]
pub struct ShapedLine {
	pub range: Range<usize>,
	pub runs: Vec<ShapedRun>,
	pub missing_font: bool,
	/// Base direction of the line's paragraph is right to left (always `false` in vertical
	/// text).
	pub is_rtl: bool,
}

/// The paragraph base direction of `text` is right to left (UAX #9 rules P2 / P3: the first
/// strong character decides; `false` without one).
pub fn paragraph_is_rtl(text: &str) -> bool {
	BidiInfo::new(text, None)
		.paragraphs
		.first()
		.is_some_and(|paragraph| paragraph.level.is_rtl())
}

/// UAX #9 resolution of one paragraph (text without hard line breaks), computed once and shared
/// by every line the paragraph wraps into.
#[derive(Debug, Clone, PartialEq)]
pub struct ParagraphBidi {
	/// Resolved embedding level of every byte (rules up to I2, before the line rules).
	pub levels: Vec<Level>,
	/// Original bidi class of every byte (for rule L1).
	pub classes: Vec<BidiClass>,
	/// Paragraph embedding level (rules P2 / P3: the first strong character).
	pub base_level: Level,
}

impl ParagraphBidi {
	pub fn new(text: &str) -> Self {
		let mut info = BidiInfo::new(text, None);
		let mut base_level = info
			.paragraphs
			.first()
			.map_or(Level::ltr(), |paragraph| paragraph.level);
		// Paragraph separators that are not hard line breaks for layout (U+001C..=U+001E, U+0085)
		// split UAX #9 paragraphs, and each later segment would pick its own direction from its
		// first strong character. Layout treats the whole text as one paragraph: its base level
		// (rules P2/P3) comes from the first strong character of the whole text, past any inner
		// separator, and every segment keeps it.
		if info.paragraphs.len() > 1 {
			let scrubbed: String = text
				.chars()
				.map(|ch| if is_inner_paragraph_separator(ch) { ' ' } else { ch })
				.collect();
			base_level = BidiInfo::new(&scrubbed, None)
				.paragraphs
				.first()
				.map_or(base_level, |paragraph| paragraph.level);
			info = BidiInfo::new(text, Some(base_level));
		}
		Self {
			levels: info.levels,
			classes: info.original_classes,
			base_level,
		}
	}

	/// Levels of the line `range` (byte offsets into the paragraph text) after rule L1: segment
	/// and paragraph separators, and whitespace / isolate controls before them or at the line
	/// end, take the paragraph level.
	pub fn line_levels(&self, range: Range<usize>) -> Vec<Level> {
		let range = range.start.min(self.levels.len())..range.end.min(self.levels.len());
		let mut levels = self.levels[range.clone()].to_vec();
		reset_line_levels(&self.classes[range], &mut levels, self.base_level);
		levels
	}
}

/// Paragraph separators (UAX #9 class B) that do not break lines in layout.
fn is_inner_paragraph_separator(ch: char) -> bool {
	matches!(ch, '\u{001C}'..='\u{001E}' | '\u{0085}')
}

/// UAX #9 rule L1 over one line. Characters removed by rule X9 (embedding controls, boundary
/// neutrals) join the whitespace sequences around them.
fn reset_line_levels(classes: &[BidiClass], levels: &mut [Level], base: Level) {
	use BidiClass::{B, BN, FSI, LRE, LRI, LRO, PDF, PDI, RLE, RLI, RLO, S, WS};
	let mut trailing: Option<usize> = None;
	for (index, class) in classes.iter().enumerate() {
		match class {
			WS | FSI | LRI | RLI | PDI | BN | LRE | RLE | LRO | RLO | PDF => {
				trailing.get_or_insert(index);
			}
			S | B => {
				let start = trailing.take().unwrap_or(index);
				levels[start..=index].fill(base);
			}
			_ => trailing = None,
		}
	}
	if let Some(start) = trailing {
		levels[start..].fill(base);
	}
}

/// Effective styles of `text`, one entry per style span boundary segment, plus the automatic
/// tate-chu-yoko digit runs (they depend on the whole text, not on one line).
#[derive(Debug, Clone)]
pub struct StyleTable {
	segments: Vec<(Range<usize>, CharacterStyle)>,
	default_style: CharacterStyle,
	/// Byte ranges set tate-chu-yoko by `ParagraphStyle::auto_tate_chu_yoko_digits`, sorted.
	auto_tate_chu_yoko: Vec<Range<usize>>,
}

impl StyleTable {
	pub fn new(evaluated: &EvaluatedText) -> Self {
		let boundaries = style_boundaries(&evaluated.text, &evaluated.spans);
		// Segments that differ only in their effects lay out as one, so an effect span never
		// splits a shaping run (kerning and ligatures stay across its edges).
		let mut segments: Vec<(Range<usize>, CharacterStyle)> = Vec::new();
		for pair in boundaries.windows(2).filter(|pair| pair[0] < pair[1]) {
			let style = evaluated.style_at(pair[0]);
			match segments.last_mut() {
				Some((range, last)) if last.same_layout(&style) => range.end = pair[1],
				_ => segments.push((pair[0]..pair[1], style)),
			}
		}
		let mut table = Self {
			segments,
			default_style: evaluated.default_style.clone(),
			auto_tate_chu_yoko: Vec::new(),
		};
		let paragraph = &evaluated.paragraph;
		if paragraph.writing_mode == WritingMode::VerticalRl && paragraph.auto_tate_chu_yoko_digits > 0 {
			table.auto_tate_chu_yoko = auto_tate_chu_yoko_runs(&evaluated.text, paragraph.auto_tate_chu_yoko_digits)
				.into_iter()
				.filter(|range| {
					// Manual tate-chu-yoko wins; explicit Upright / Sideways orientation opts out.
					(range.start..range.end).all(|byte| {
						let style = table.style_at(byte);
						!style.tate_chu_yoko && style.text_orientation == TextOrientation::Mixed
					})
				})
				.collect();
		}
		table
	}

	/// Automatic tate-chu-yoko range containing `byte`.
	pub fn auto_tate_chu_yoko_at(&self, byte: usize) -> Option<Range<usize>> {
		let index = self.auto_tate_chu_yoko.partition_point(|range| range.end <= byte);
		self.auto_tate_chu_yoko
			.get(index)
			.filter(|range| range.start <= byte)
			.cloned()
	}

	/// Segment index of `byte`; `None` past the end (or for empty text).
	pub fn index_of(&self, byte: usize) -> Option<usize> {
		let index = self.segments.partition_point(|(range, _)| range.end <= byte);
		(index < self.segments.len()).then_some(index)
	}

	/// Style of the character at `byte`. Past the end, the last segment's style (the style new
	/// text typed at the end would get), or the default style for empty text.
	pub fn style_at(&self, byte: usize) -> &CharacterStyle {
		match self.index_of(byte) {
			Some(index) => &self.segments[index].1,
			None => self.segments.last().map_or(&self.default_style, |(_, style)| style),
		}
	}

	fn segment(&self, index: usize) -> &CharacterStyle {
		&self.segments[index].1
	}
}

/// Per-call caches shared by every line of one layout.
pub struct ShapeContext<'a> {
	catalog: &'a FontCatalog,
	resolved: HashMap<FontSpecKey, ResolvedFont>,
	smcp: HashMap<(FontKey, u32, [u8; 4]), bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FontSpecKey {
	family: String,
	weight: u16,
	italic: bool,
	custom_path: Option<std::path::PathBuf>,
	fallback_families: Vec<String>,
}

impl FontSpecKey {
	fn new(spec: &FontSpec) -> Self {
		Self {
			family: spec.family.clone(),
			weight: spec.weight,
			italic: spec.italic,
			custom_path: spec.custom_path.clone(),
			fallback_families: spec.fallback_families.clone(),
		}
	}
}

impl<'a> ShapeContext<'a> {
	pub fn new(catalog: &'a FontCatalog) -> Self {
		Self {
			catalog,
			resolved: HashMap::new(),
			smcp: HashMap::new(),
		}
	}

	pub fn catalog(&self) -> &'a FontCatalog {
		self.catalog
	}

	/// [`FontCatalog::resolve_font`], cached per spec.
	pub fn resolve_font(&mut self, spec: &FontSpec) -> ResolvedFont {
		let catalog = self.catalog;
		self.resolved
			.entry(FontSpecKey::new(spec))
			.or_insert_with(|| catalog.resolve_font(spec))
			.clone()
	}

	/// The font has `smcp` for `script` (an OpenType script tag).
	fn has_smcp(&mut self, font: &ResolvedFontData, script: [u8; 4]) -> bool {
		*self
			.smcp
			.entry((font.key.clone(), font.face_index, script))
			.or_insert_with(|| {
				font.font_ref()
					.is_some_and(|font| has_gsub_feature(&font, script, *b"smcp"))
			})
	}
}

/// One shaping input character.
#[derive(Debug, Clone)]
struct Item {
	ch: char,
	/// Byte offset of the source character in the full text (harfrust cluster value).
	byte: usize,
	style: usize,
	font: ResolvedFontData,
	missing: bool,
	level: u8,
	orientation: GlyphOrientation,
	tcy_unit: Option<u32>,
	size_scale: f32,
	/// Request `smcp` from the font (small caps the font supports natively).
	smcp: bool,
}

impl Item {
	fn same_run(&self, other: &Self) -> bool {
		self.style == other.style
			&& self.font == other.font
			&& self.level == other.level
			&& self.orientation == other.orientation
			&& self.tcy_unit == other.tcy_unit
			&& self.size_scale.to_bits() == other.size_scale.to_bits()
			&& self.smcp == other.smcp
	}
}

/// Shapes `text[range]` (which must not contain a line break).
///
/// `paragraph_bidi` is `(levels, paragraph level)` of the paragraph the line belongs to: one
/// level per byte of the line, already resolved over the whole paragraph with the line rule L1
/// applied ([`ParagraphBidi::line_levels`]), so a soft-wrapped line keeps its paragraph's
/// direction, embeddings, overrides, isolates and neutral context across the break. `None`
/// resolves the line on its own as a whole paragraph. Ignored in vertical text.
pub fn shape_line(
	evaluated: &EvaluatedText,
	styles: &StyleTable,
	range: Range<usize>,
	paragraph_bidi: Option<(&[Level], Level)>,
	context: &mut ShapeContext<'_>,
) -> ShapedLine {
	let text = &evaluated.text;
	let vertical = evaluated.paragraph.writing_mode == WritingMode::VerticalRl;
	let line_text = &text[range.clone()];
	let own_bidi;
	let (levels, base_level): (&[Level], Level) = if vertical {
		(&[], Level::ltr())
	} else if let Some(bidi) = paragraph_bidi {
		bidi
	} else {
		let bidi = ParagraphBidi::new(line_text);
		own_bidi = (bidi.line_levels(0..line_text.len()), bidi.base_level);
		(&own_bidi.0, own_bidi.1)
	};
	let is_rtl = !vertical && base_level.is_rtl();
	if line_text.is_empty() {
		return ShapedLine {
			range,
			is_rtl,
			..ShapedLine::default()
		};
	}

	let mut items: Vec<Item> = Vec::with_capacity(line_text.len());
	let mut previous_font: Option<ResolvedFontData> = None;
	// Script the small-caps decision is made for; uncased graphemes keep the previous one so
	// spaces and digits do not split runs.
	let mut small_caps_script = *b"latn";
	// Tate-chu-yoko unit tracking: `(key, unit)` of the previous grapheme.
	let mut previous_tcy: Option<(TcyKey, u32)> = None;
	let mut tcy_units = 0_u32;
	// Primary font of the current style segment, resolved once per segment (not per grapheme).
	let mut segment_font: Option<(usize, ResolvedFont)> = None;
	for (offset, grapheme) in line_text.grapheme_indices(true) {
		let start = range.start + offset;
		let Some(style_index) = styles.index_of(start) else {
			continue;
		};
		let style = styles.segment(style_index);
		let primary = match &segment_font {
			Some((index, font)) if *index == style_index => font.clone(),
			_ => {
				let font = context.resolve_font(&style.font);
				segment_font = Some((style_index, font.clone()));
				font
			}
		};

		let cased: Vec<char> = grapheme
			.chars()
			.flat_map(|ch| case_transform(ch, style.text_transform))
			.collect();
		let (font, missing) = pick_font(
			context.catalog(),
			&style.font.fallback_families,
			&primary,
			&cased,
			previous_font.as_ref(),
		);
		let missing = missing || primary.is_missing;
		previous_font = Some(font.clone());

		let wants_small_caps = style.text_transform == TextTransform::SmallCaps;
		if let Some(script) = grapheme.chars().find_map(small_caps_script_tag) {
			small_caps_script = script;
		}
		let native_small_caps = wants_small_caps && context.has_smcp(&font, small_caps_script);
		let level = levels.get(offset).map_or(0, |level: &Level| level.number());

		let tcy_key = if !vertical {
			None
		} else if style.tate_chu_yoko {
			Some(TcyKey::Manual)
		} else {
			styles
				.auto_tate_chu_yoko_at(start)
				.map(|range| TcyKey::Auto(range.start))
		};
		let tcy_unit = tcy_key.map(|key| match previous_tcy {
			Some((previous, unit)) if previous == key => unit,
			_ => {
				tcy_units += 1;
				tcy_units - 1
			}
		});
		previous_tcy = tcy_key.zip(tcy_unit);
		let orientation = if tcy_unit.is_some() {
			GlyphOrientation::TateChuYoko
		} else if vertical {
			vertical_orientation(grapheme.chars().next().unwrap_or(' '), style.text_orientation)
		} else {
			GlyphOrientation::Upright
		};

		for (char_offset, source) in grapheme.char_indices() {
			let byte = start + char_offset;
			let synthesize = wants_small_caps && !native_small_caps && source.is_lowercase();
			for ch in case_transform(source, style.text_transform) {
				let (ch, size_scale) = if synthesize {
					(ch, SYNTHETIC_SMALL_CAPS_SCALE)
				} else {
					(ch, 1.0)
				};
				let ch = if synthesize {
					ch.to_uppercase().next().unwrap_or(ch)
				} else {
					ch
				};
				items.push(Item {
					ch,
					byte,
					style: style_index,
					font: font.clone(),
					missing,
					level,
					orientation,
					tcy_unit,
					size_scale,
					smcp: native_small_caps,
				});
			}
		}
	}

	let mut runs = Vec::new();
	let mut start = 0;
	while start < items.len() {
		let mut end = start + 1;
		while end < items.len() && items[end].same_run(&items[start]) {
			end += 1;
		}
		let run_items = &items[start..end];
		let run_end = items.get(end).map_or(range.end, |item| item.byte);
		runs.push(shape_run(
			run_items,
			styles.segment(run_items[0].style),
			run_items[0].byte..run_end,
			vertical,
		));
		start = end;
	}

	if !vertical && runs.len() > 1 {
		let run_levels: Vec<Level> = runs.iter().map(|run| Level::from(run.level)).collect();
		let order = BidiInfo::reorder_visual(&run_levels);
		let mut slots: Vec<Option<ShapedRun>> = runs.into_iter().map(Some).collect();
		runs = order.into_iter().filter_map(|index| slots[index].take()).collect();
	}

	let missing_font = runs
		.iter()
		.any(|run| run.missing_font || run.glyphs.iter().any(|glyph| glyph.glyph_id == 0));
	ShapedLine {
		range,
		runs,
		missing_font,
		is_rtl,
	}
}

fn shape_run(items: &[Item], style: &CharacterStyle, range: Range<usize>, vertical_text: bool) -> ShapedRun {
	let first = &items[0];
	let font_size = sanitize_size(style.font_size) * first.size_scale;
	let vertical = vertical_text && first.orientation == GlyphOrientation::Upright;
	let mut run = ShapedRun {
		range,
		font: first.font.clone(),
		style: style.clone(),
		font_size,
		variations: Vec::new(),
		level: first.level,
		orientation: first.orientation,
		tcy_unit: first.tcy_unit,
		vertical,
		ascent: 0.0,
		descent: 0.0,
		glyphs: Vec::new(),
		missing_font: items.iter().any(|item| item.missing),
	};
	let Some(font) = run.font.font_ref() else {
		run.missing_font = true;
		return run;
	};

	run.variations = effective_variations(&font, &style.font);
	let location = skrifa_location(&font, &run.variations);
	let metrics = font.metrics(Size::unscaled(), &location);
	let upem = f32::from(metrics.units_per_em.max(1));
	let scale = font_size / upem;
	run.ascent = metrics.ascent * scale;
	run.descent = -metrics.descent * scale;

	let shaper_data = ShaperData::new(&font);
	let instance = ShaperInstance::from_variations(
		&font,
		run.variations.iter().map(|variation| Variation {
			tag: Tag::new(&variation.tag.to_bytes()),
			value: variation.value,
		}),
	);
	let shaper = shaper_data.shaper(&font).instance(Some(&instance)).build();

	let mut buffer = UnicodeBuffer::new();
	for item in items {
		buffer.add(item.ch, item.byte as u32);
	}
	buffer.set_direction(if vertical {
		Direction::TopToBottom
	} else if run.is_rtl() {
		Direction::RightToLeft
	} else {
		Direction::LeftToRight
	});
	buffer.guess_segment_properties();

	let features = shaping_features(style, vertical, first.smcp);
	let output = if vertical {
		let mut funcs = VerticalOriginFuncs::new(&font, metrics.ascent);
		shaper.shape(
			buffer,
			ShapeOptions::new().features(&features).font_funcs(Some(&mut funcs)),
		)
	} else {
		shaper.shape(buffer, ShapeOptions::new().features(&features))
	};

	let shaper_upem = shaper.units_per_em().max(1) as f32;
	let scale = font_size / shaper_upem;
	run.glyphs = output
		.glyph_infos()
		.iter()
		.zip(output.glyph_positions())
		.map(|(info, position)| ShapedGlyph {
			glyph_id: info.glyph_id,
			cluster: info.cluster as usize,
			x_advance: position.x_advance as f32 * scale,
			y_advance: position.y_advance as f32 * scale,
			x_offset: position.x_offset as f32 * scale,
			y_offset: position.y_offset as f32 * scale,
		})
		.collect();
	run
}

/// OpenType features for one run.
fn shaping_features(style: &CharacterStyle, vertical: bool, smcp: bool) -> Vec<Feature> {
	let mut settings = style.features.feature_settings(vertical);
	if vertical {
		// Horizontal pair kerning does not apply to vertical runs; `vkrn` does.
		for (tag, _) in &mut settings {
			if *tag == FontTag::from_bytes(*b"kern") {
				*tag = FontTag::from_bytes(*b"vkrn");
			}
		}
		settings.push((FontTag::from_bytes(*b"vert"), 1));
		settings.push((FontTag::from_bytes(*b"vrt2"), 1));
	}
	if smcp && !settings.iter().any(|(tag, _)| *tag == FontTag::from_bytes(*b"smcp")) {
		settings.push((FontTag::from_bytes(*b"smcp"), 1));
	}
	settings
		.into_iter()
		.map(|(tag, value)| Feature::new(Tag::new(&tag.to_bytes()), value, ..))
		.collect()
}

/// `spec.variations`, plus `wght` from `spec.weight` when the font has a weight axis that the
/// spec does not set explicitly.
pub fn effective_variations(font: &FontRef<'_>, spec: &FontSpec) -> Vec<FontVariationAxisValue> {
	let mut variations = spec.variations.clone();
	let has_weight_axis = font
		.axes()
		.iter()
		.any(|axis| axis.tag().to_be_bytes() == FontTag::WEIGHT.to_bytes());
	if has_weight_axis && spec.variation(FontTag::WEIGHT).is_none() {
		variations.push(FontVariationAxisValue::new(
			FontTag::WEIGHT,
			f32::from(spec.clamped_weight()),
		));
	}
	variations
}

/// `skrifa` design-space location of `variations` (empty for static fonts).
pub fn skrifa_location(font: &FontRef<'_>, variations: &[FontVariationAxisValue]) -> Location {
	font.axes().location(
		variations
			.iter()
			.map(|variation| (Tag::new(&variation.tag.to_bytes()), variation.value)),
	)
}

/// Vertical origin source for `TopToBottom` shaping.
///
/// Priority (OpenType vertical layout, read through `skrifa`):
/// 1. `VORG` (CFF fonts) — 2. `vmtx`/`vhea` (glyph `y_max` + top side bearing). Both are read by
///    harfrust's builtin functions, which also apply `VVAR` deltas for variable fonts.
/// 3. Fonts without vertical tables: `x = advance_width / 2`, `y = ascent`, so the em box hangs
///    from the pen position and is centered on the line axis.
struct VerticalOriginFuncs {
	has_vertical_tables: bool,
	ascent_units: i32,
}

impl VerticalOriginFuncs {
	fn new(font: &FontRef<'_>, ascent_units: f32) -> Self {
		Self {
			has_vertical_tables: font.vorg().is_ok() || (font.vmtx().is_ok() && font.vhea().is_ok()),
			ascent_units: ascent_units.round() as i32,
		}
	}
}

impl FontFuncs for VerticalOriginFuncs {
	fn vertical_origin(&mut self, builtin: &BuiltinFontFuncs, glyph: harfrust::GlyphId) -> (i32, i32) {
		if self.has_vertical_tables {
			builtin.vertical_origin(glyph)
		} else {
			(builtin.advance_width(glyph) / 2, self.ascent_units)
		}
	}
}

/// Font for one grapheme: the primary font when it can draw every character (see
/// [`FontCatalog::resolve_for_char_with_primary`]), the previous run's font for whitespace /
/// invisible characters it covers (except the em wide spaces of emoji fonts), a color emoji font
/// for emoji, otherwise the catalog fallback.
///
/// Emoji are characters shown as one by default and those with the variation selector U+FE0F: they
/// get the emoji font even where the primary font has a text glyph, unless it is an emoji font or
/// draws the character in color itself. U+FE0E asks for the text glyph, wherever there is one.
///
/// The flag is set when no font covers the grapheme (it is drawn with the primary font's
/// `.notdef`). Fallback lookup reuses the resolved primary face, so it never re-resolves the
/// [`FontSpec`] or touches the file system.
fn pick_font(
	catalog: &FontCatalog,
	fallback_families: &[String],
	primary: &ResolvedFont,
	chars: &[char],
	previous: Option<&ResolvedFontData>,
) -> (ResolvedFontData, bool) {
	let visible: Vec<char> = chars.iter().copied().filter(|ch| !is_default_ignorable(*ch)).collect();
	let Some(&first) = visible.first() else {
		return (previous.unwrap_or(&primary.data).clone(), false);
	};
	if visible.iter().all(|ch| ch.is_whitespace())
		&& let Some(previous) = previous
		&& visible.iter().all(|ch| previous.has_glyph(*ch))
		&& !catalog.is_emoji_font(previous)
	{
		return (previous.clone(), false);
	}
	let is_text = chars.contains(&TEXT_PRESENTATION);
	let is_emoji =
		chars.contains(&EMOJI_PRESENTATION) || (!is_text && visible.iter().any(|ch| has_emoji_presentation(*ch)));
	if is_emoji {
		if catalog.primary_draws_emoji(&primary.data, chars) {
			return (primary.data.clone(), false);
		}
		if let Some(font) = catalog.resolve_emoji(chars, fallback_families) {
			return (font, false);
		}
	}
	if is_text
		&& (primary.data.draws_in_color(first) || !catalog.primary_can_draw(&primary.data, first))
		&& let Some(font) = catalog.resolve_text_form(first, &primary.data, fallback_families)
	{
		return (font, false);
	}
	if visible
		.iter()
		.all(|ch| ch.is_control() || catalog.primary_can_draw(&primary.data, *ch))
	{
		return (primary.data.clone(), false);
	}
	match catalog.resolve_for_char_with_primary(first, &primary.data, fallback_families) {
		Some(font) => (font, false),
		None => (primary.data.clone(), true),
	}
}

/// Glyphs of `chars` shaped on their own with the default features, each with the index of its
/// (first) character.
pub(crate) fn shape_glyph_ids(font: &FontRef<'_>, chars: &[char]) -> Vec<(u32, usize)> {
	let mut buffer = UnicodeBuffer::new();
	buffer.set_cluster_level(BufferClusterLevel::Characters);
	for (index, ch) in chars.iter().enumerate() {
		buffer.add(*ch, index as u32);
	}
	buffer.guess_segment_properties();
	let data = ShaperData::new(font);
	let output = data.shaper(font).build().shape(buffer, ShapeOptions::new());
	output
		.glyph_infos()
		.iter()
		.map(|info| (info.glyph_id, info.cluster as usize))
		.collect()
}

/// Variation selector 15: the text form of the character before it.
const TEXT_PRESENTATION: char = '\u{FE0E}';
/// Variation selector 16: the emoji form of the character before it.
const EMOJI_PRESENTATION: char = '\u{FE0F}';

/// Shown as an emoji unless a variation selector says otherwise (`Emoji_Presentation`).
fn has_emoji_presentation(ch: char) -> bool {
	matches!(
		ch.emoji_status(),
		EmojiStatus::EmojiPresentation
			| EmojiStatus::EmojiPresentationAndModifierBase
			| EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent
			| EmojiStatus::EmojiPresentationAndEmojiComponent
	)
}

/// Joiners, variation selectors and tag characters: shaped with their base, never matched alone.
pub(crate) fn is_default_ignorable(ch: char) -> bool {
	matches!(
		u32::from(ch),
		0x200B..=0x200F | 0x2060..=0x2064 | 0xFE00..=0xFE0F | 0xFEFF | 0xE0000..=0xE0FFF
	)
}

fn case_transform(ch: char, transform: TextTransform) -> Vec<char> {
	match transform {
		TextTransform::Uppercase => ch.to_uppercase().collect(),
		TextTransform::Lowercase => ch.to_lowercase().collect(),
		TextTransform::None | TextTransform::SmallCaps => vec![ch],
	}
}

/// Identity of the tate-chu-yoko unit a grapheme belongs to: contiguous manual graphemes form
/// one unit, every automatic digit run (keyed by its start byte) is its own unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcyKey {
	Manual,
	Auto(usize),
}

/// Byte ranges of the maximal ASCII digit runs of `text` with `1..=max_digits` digits that are
/// not attached to an ASCII letter or digit, nor to a decimal / thousands separator (`.` `,`)
/// continuing the number: `12月` qualifies, `2026年` (with `max_digits = 2`), `A2`, `2b` and
/// `1.5` do not. Works on grapheme clusters, so a digit carrying a combining mark or a keycap
/// sequence (`1️⃣`) is not a plain digit.
pub fn auto_tate_chu_yoko_runs(text: &str, max_digits: u8) -> Vec<Range<usize>> {
	let mut runs = Vec::new();
	if max_digits == 0 {
		return runs;
	}
	let graphemes: Vec<(usize, &str)> = text.grapheme_indices(true).collect();
	let is_digit = |index: usize| {
		graphemes
			.get(index)
			.is_some_and(|(_, grapheme)| grapheme.len() == 1 && grapheme.as_bytes()[0].is_ascii_digit())
	};
	let is_alphanumeric = |index: usize| {
		graphemes
			.get(index)
			.and_then(|(_, grapheme)| grapheme.chars().next())
			.is_some_and(|ch| ch.is_ascii_alphanumeric())
	};
	let is_separator = |index: usize| {
		graphemes
			.get(index)
			.is_some_and(|(_, grapheme)| matches!(*grapheme, "." | ","))
	};
	// `outward` steps away from the run (`-1` before it, `+1` after it).
	let attached = |neighbor: Option<usize>, outward: isize| {
		neighbor.is_some_and(|index| {
			is_alphanumeric(index) || (is_separator(index) && index.checked_add_signed(outward).is_some_and(is_digit))
		})
	};
	let mut index = 0;
	while index < graphemes.len() {
		if !is_digit(index) {
			index += 1;
			continue;
		}
		let first = index;
		while is_digit(index) {
			index += 1;
		}
		let count = index - first;
		if count <= usize::from(max_digits) && !attached(first.checked_sub(1), -1) && !attached(Some(index), 1) {
			let (start, _) = graphemes[first];
			let (last_start, last) = graphemes[index - 1];
			runs.push(start..last_start + last.len());
		}
	}
	runs
}

/// OpenType script tag the small-caps lookup is made for, `None` for uncased characters.
fn small_caps_script_tag(ch: char) -> Option<[u8; 4]> {
	if !(ch.is_lowercase() || ch.is_uppercase()) {
		return None;
	}
	Some(match u32::from(ch) {
		0x0370..=0x03FF | 0x1F00..=0x1FFF => *b"grek",
		0x0400..=0x052F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => *b"cyrl",
		0x0530..=0x058F => *b"armn",
		_ => *b"latn",
	})
}

/// Effective orientation of `ch` in vertical text.
pub fn vertical_orientation(ch: char, orientation: TextOrientation) -> GlyphOrientation {
	match orientation {
		TextOrientation::Upright => GlyphOrientation::Upright,
		TextOrientation::Sideways => GlyphOrientation::Sideways,
		TextOrientation::Mixed if is_vertical_upright(ch) => GlyphOrientation::Upright,
		TextOrientation::Mixed => GlyphOrientation::Sideways,
	}
}

/// Compact UAX #50 approximation: `true` for `U` / `Tu` / `Tr` characters (CJK, kana, Hangul,
/// full-width forms, CJK punctuation, common symbols and emoji), `false` for `R`.
pub fn is_vertical_upright(ch: char) -> bool {
	matches!(
		u32::from(ch),
		0x00A7
			| 0x00A9
			| 0x00AE
			| 0x00B1
			| 0x00BC..=0x00BE
			| 0x00D7
			| 0x00F7
			| 0x1100..=0x11FF
			| 0x2016
			| 0x2020..=0x2021
			| 0x2030..=0x2031
			| 0x203B..=0x203C
			| 0x2042
			| 0x2047..=0x2049
			| 0x2051
			| 0x2100..=0x2101
			| 0x2103..=0x2109
			| 0x210F
			| 0x2113..=0x2114
			| 0x2116..=0x2117
			| 0x211E..=0x2123
			| 0x2125
			| 0x2127
			| 0x2129
			| 0x212E
			| 0x2135..=0x213F
			| 0x2145..=0x214A
			| 0x214C..=0x214D
			| 0x214F..=0x2189
			| 0x231A..=0x231B
			| 0x2300..=0x2307
			| 0x230C..=0x231F
			| 0x2324..=0x2328
			| 0x232B
			| 0x237D..=0x239A
			| 0x23BE..=0x23CD
			| 0x23CF
			| 0x23D1..=0x23DB
			| 0x23E2..=0x2422
			| 0x2424..=0x24FF
			| 0x25A0..=0x2619
			| 0x2620..=0x2767
			| 0x2776..=0x2793
			| 0x2B12..=0x2B2F
			| 0x2B50..=0x2B59
			| 0x2BB8..=0x2BFF
			| 0x2E80..=0x2FFF
			| 0x3000..=0x303F
			| 0x3040..=0x31FF
			| 0x3200..=0x33FF
			| 0x3400..=0x4DBF
			| 0x4DC0..=0x4DFF
			| 0x4E00..=0x9FFF
			| 0xA000..=0xA4CF
			| 0xA960..=0xA97F
			| 0xAC00..=0xD7FF
			| 0xE000..=0xFAFF
			| 0xFE10..=0xFE1F
			| 0xFE30..=0xFE4F
			| 0xFE50..=0xFE6F
			| 0xFF00..=0xFF60
			| 0xFFE0..=0xFFE7
			| 0x1B000..=0x1B2FF
			| 0x1F000..=0x1FAFF
			| 0x20000..=0x3FFFD
	)
}

/// The GSUB feature `tag` is reachable for text in `script` the way the shaper selects it: the
/// script's own table, else `DFLT` / `dflt`, else `latn` (HarfBuzz script fallback), through its
/// default language system (or, without one, any of its language systems). A feature that only
/// some unrelated script references does not count.
fn has_gsub_feature(font: &FontRef<'_>, script: [u8; 4], tag: [u8; 4]) -> bool {
	let Ok(gsub) = font.gsub() else {
		return false;
	};
	let (Ok(scripts), Ok(features)) = (gsub.script_list(), gsub.feature_list()) else {
		return false;
	};
	let records = scripts.script_records();
	let Some(record) = [script, *b"DFLT", *b"dflt", *b"latn"].iter().find_map(|wanted| {
		records
			.iter()
			.find(|record| record.script_tag().to_be_bytes() == *wanted)
	}) else {
		return false;
	};
	let Ok(script_table) = record.script(scripts.offset_data()) else {
		return false;
	};
	let feature_records = features.feature_records();
	let has_tag = |lang_sys: &LangSys<'_>| {
		let required = lang_sys.required_feature_index();
		lang_sys
			.feature_indices()
			.iter()
			.map(|index| index.get())
			.chain((required != 0xFFFF).then_some(required))
			.any(|index| {
				feature_records
					.get(usize::from(index))
					.is_some_and(|record| record.feature_tag().to_be_bytes() == tag)
			})
	};
	match script_table.default_lang_sys() {
		Some(Ok(lang_sys)) => has_tag(&lang_sys),
		_ => script_table.lang_sys_records().iter().any(|record| {
			record
				.lang_sys(script_table.offset_data())
				.is_ok_and(|lang_sys| has_tag(&lang_sys))
		}),
	}
}

/// Non-finite or negative sizes shape as zero (no advance, nothing drawn).
pub(crate) fn sanitize_size(size: f32) -> f32 {
	if size.is_finite() && size > 0.0 { size } else { 0.0 }
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::document::TextDocument;
	use crate::model::rich_text::StyleSpan;
	use crate::model::style::CharacterStylePatch;

	fn shape(document: &TextDocument, catalog: &FontCatalog) -> ShapedLine {
		let evaluated = document.evaluate(0.0);
		let styles = StyleTable::new(&evaluated);
		let mut context = ShapeContext::new(catalog);
		shape_line(&evaluated, &styles, 0..evaluated.text.len(), None, &mut context)
	}

	#[test]
	fn paragraph_bidi_keeps_base_level_across_inner_separators() {
		for separator in ['\u{0085}', '\u{001E}'] {
			// An LTR paragraph whose segment after the separator starts with a Hebrew letter.
			let text = format!("ab{separator}\u{05D0}\u{05D1} cd");
			let bidi = ParagraphBidi::new(&text);
			assert!(bidi.base_level.is_ltr());
			let space = text.find(' ').unwrap();
			// Under its own RTL base the space between Hebrew and Latin would resolve to 1;
			// under the paragraph's LTR base it stays at 0.
			assert_eq!(bidi.levels[space], Level::ltr(), "{separator:?}");
			let line = bidi.line_levels(0..text.len());
			assert_eq!(line[text.find('c').unwrap()], Level::ltr());
			assert!(line[text.find('\u{05D0}').unwrap()].is_rtl());
		}
	}

	/// The base direction comes from the whole text's first strong character, even past an inner
	/// separator that ends a UAX #9 paragraph without any strong character.
	#[test]
	fn paragraph_bidi_base_level_skips_inner_separators() {
		for separator in ['\u{001C}', '\u{001D}', '\u{001E}', '\u{0085}'] {
			let text = format!("12{separator}\u{05D0}\u{05D1}");
			let bidi = ParagraphBidi::new(&text);
			assert!(bidi.base_level.is_rtl(), "{separator:?}");
			let line = bidi.line_levels(0..text.len());
			assert!(line[text.find('\u{05D0}').unwrap()].is_rtl());
			// Digits of an RTL paragraph resolve to an even level above it (rule I1).
			assert_eq!(line[0], Level::new(2).unwrap(), "{separator:?}");
		}
		// The first strong character still decides when it precedes the separator.
		let bidi = ParagraphBidi::new("ab\u{001E}\u{05D0}");
		assert!(bidi.base_level.is_ltr());
		// No strong character at all: left to right.
		let bidi = ParagraphBidi::new("12\u{001E}34");
		assert!(bidi.base_level.is_ltr());
	}

	#[test]
	fn runs_split_at_style_spans() {
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::new("abcdef");
		document.spans.push(StyleSpan::new(
			2,
			4,
			CharacterStylePatch {
				font_size: Some(20.0),
				..CharacterStylePatch::default()
			},
		));
		let line = shape(&document, &catalog);
		let ranges: Vec<_> = line.runs.iter().map(|run| run.range.clone()).collect();
		assert_eq!(ranges, vec![0..2, 2..4, 4..6]);
		assert_eq!(line.runs[1].font_size, 20.0);
		assert!(!line.missing_font);
	}

	#[test]
	fn rtl_runs_are_reordered_visually() {
		let catalog = FontCatalog::global();
		// Hebrew between Latin words: three runs, the middle one right to left.
		let document = TextDocument::new("ab \u{05D0}\u{05D1} cd");
		let line = shape(&document, catalog);
		assert!(line.runs.iter().any(ShapedRun::is_rtl));
		let starts: Vec<usize> = line.runs.iter().map(|run| run.range.start).collect();
		let mut sorted = starts.clone();
		sorted.sort_unstable();
		// LTR paragraph: runs stay in logical order at the top level.
		assert_eq!(starts.first(), Some(&0));
		assert_eq!(sorted.len(), starts.len());
	}

	#[test]
	fn uppercase_keeps_source_clusters() {
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::new("straße");
		document.default_style.text_transform = TextTransform::Uppercase;
		let line = shape(&document, &catalog);
		let glyphs: Vec<_> = line.runs.iter().flat_map(|run| run.glyphs.iter()).collect();
		// ß → SS: one more glyph than source characters, both pointing at the ß byte.
		assert_eq!(glyphs.len(), 7);
		assert_eq!(glyphs.iter().filter(|glyph| glyph.cluster == 4).count(), 2);
	}

	#[test]
	fn small_caps_fallback_scales_lowercase() {
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::new("Ab");
		document.default_style.text_transform = TextTransform::SmallCaps;
		let line = shape(&document, &catalog);
		let font = &line.runs[0].font;
		let native = font
			.font_ref()
			.is_some_and(|font| has_gsub_feature(&font, *b"latn", *b"smcp"));
		if native {
			assert_eq!(line.runs.len(), 1);
		} else {
			assert_eq!(line.runs.len(), 2);
			assert!((line.runs[1].font_size - 48.0 * SYNTHETIC_SMALL_CAPS_SCALE).abs() < 1e-4);
		}
	}

	#[test]
	fn vertical_orientation_classes() {
		assert!(is_vertical_upright('あ') && is_vertical_upright('漢') && is_vertical_upright('。'));
		assert!(is_vertical_upright('Ａ') && is_vertical_upright('😀'));
		assert!(!is_vertical_upright('A') && !is_vertical_upright('1') && !is_vertical_upright(' '));
		assert_eq!(
			vertical_orientation('A', TextOrientation::Upright),
			GlyphOrientation::Upright
		);
		assert_eq!(
			vertical_orientation('あ', TextOrientation::Sideways),
			GlyphOrientation::Sideways
		);
	}

	#[test]
	fn vertical_features_replace_kern() {
		let features = shaping_features(&CharacterStyle::default(), true, false);
		let tags: Vec<[u8; 4]> = features.iter().map(|feature| feature.tag.to_be_bytes()).collect();
		assert!(tags.contains(b"vert") && tags.contains(b"vrt2") && tags.contains(b"vkrn"));
		assert!(!tags.contains(b"kern"));
		let horizontal = shaping_features(&CharacterStyle::default(), false, true);
		let tags: Vec<[u8; 4]> = horizontal.iter().map(|feature| feature.tag.to_be_bytes()).collect();
		assert!(tags.contains(b"kern") && tags.contains(b"smcp") && !tags.contains(b"vert"));
	}

	#[test]
	fn vertical_orientation_covers_japanese_and_keeps_latin_sideways() {
		for ch in [
			'あ', 'ア', 'ー', '漢', '々', '、', '。', '「', '」', '『', '〜', '・', '　', '！', 'Ａ', '１', '～', '（',
			'）', '【', '〔',
		] {
			assert!(is_vertical_upright(ch), "{ch:?} should be upright");
		}
		for ch in ['A', 'z', '0', '9', '!', '?', '-', '(', ')', ',', '.', ' ', 'é'] {
			assert!(!is_vertical_upright(ch), "{ch:?} should be sideways");
			assert_eq!(
				vertical_orientation(ch, TextOrientation::Mixed),
				GlyphOrientation::Sideways
			);
		}
	}

	#[test]
	fn auto_tate_chu_yoko_finds_short_isolated_digit_runs() {
		assert_eq!(auto_tate_chu_yoko_runs("2026年12月3日", 2), vec![7..9, 12..13]);
		assert_eq!(auto_tate_chu_yoko_runs("2026年12月3日", 4), vec![0..4, 7..9, 12..13]);
		assert!(auto_tate_chu_yoko_runs("A2 b3c 12x", 2).is_empty());
		assert!(auto_tate_chu_yoko_runs("1.5 と 1,000", 2).is_empty());
		assert_eq!(auto_tate_chu_yoko_runs("第3章。", 2), vec![3..4]);
		assert_eq!(auto_tate_chu_yoko_runs("12.", 2), vec![0..2]);
		assert!(auto_tate_chu_yoko_runs("12月", 0).is_empty());
		// A keycap is not a plain digit (and its own digit attaches to the next one).
		assert!(auto_tate_chu_yoko_runs("1\u{FE0F}\u{20E3}", 2).is_empty());
	}

	#[test]
	fn tate_chu_yoko_units_shape_horizontally_in_their_own_runs() {
		let catalog = FontCatalog::with_bundled_only();
		let mut document = TextDocument::new("ab12cd 3");
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.auto_tate_chu_yoko_digits = 2;
		document.spans.push(StyleSpan::new(
			0,
			2,
			CharacterStylePatch {
				tate_chu_yoko: Some(true),
				..CharacterStylePatch::default()
			},
		));
		let line = shape(&document, &catalog);
		let summary: Vec<_> = line
			.runs
			.iter()
			.map(|run| (run.range.clone(), run.orientation, run.tcy_unit, run.vertical))
			.collect();
		// "12" is attached to "b" / "c" and stays sideways; " 3" is isolated.
		assert_eq!(
			summary,
			vec![
				(0..2, GlyphOrientation::TateChuYoko, Some(0), false),
				(2..7, GlyphOrientation::Sideways, None, false),
				(7..8, GlyphOrientation::TateChuYoko, Some(1), false),
			]
		);
		// Shaped left to right: positive horizontal advances, no vertical advance.
		for glyph in line.runs.iter().flat_map(|run| &run.glyphs) {
			assert!(glyph.x_advance > 0.0 && glyph.y_advance == 0.0);
		}

		// Horizontal text ignores both.
		document.paragraph.writing_mode = WritingMode::HorizontalTb;
		let line = shape(&document, &catalog);
		assert!(line.runs.iter().all(|run| run.tcy_unit.is_none()));
		assert!(line.runs.iter().all(|run| run.orientation == GlyphOrientation::Upright));
	}

	#[test]
	fn small_caps_lookup_is_script_aware() {
		let catalog = FontCatalog::with_bundled_only();
		let font = catalog.resolve_font(&FontSpec::default());
		let font = font.data.font_ref().unwrap();
		let any_smcp = font
			.gsub()
			.ok()
			.and_then(|gsub| gsub.feature_list().ok())
			.is_some_and(|list| {
				list.feature_records()
					.iter()
					.any(|record| record.feature_tag().to_be_bytes() == *b"smcp")
			});
		// Script-aware lookup never finds a feature the font does not have at all, and an
		// unknown script falls back to DFLT / latn like the shaper.
		let latin = has_gsub_feature(&font, *b"latn", *b"smcp");
		assert!(any_smcp || !latin);
		let fallback = [*b"DFLT", *b"dflt"]
			.into_iter()
			.find(|script| font_has_script(&font, *script))
			.unwrap_or(*b"latn");
		assert_eq!(
			has_gsub_feature(&font, *b"zzzz", *b"smcp"),
			has_gsub_feature(&font, fallback, *b"smcp")
		);
		assert!(!has_gsub_feature(&font, *b"latn", *b"zzzz"));
		assert_eq!(small_caps_script_tag('a'), Some(*b"latn"));
		assert_eq!(small_caps_script_tag('α'), Some(*b"grek"));
		assert_eq!(small_caps_script_tag('д'), Some(*b"cyrl"));
		assert_eq!(small_caps_script_tag('1'), None);
		assert_eq!(small_caps_script_tag('あ'), None);
	}

	fn font_has_script(font: &FontRef<'_>, script: [u8; 4]) -> bool {
		font.gsub()
			.ok()
			.and_then(|gsub| gsub.script_list().ok())
			.is_some_and(|list| {
				list.script_records()
					.iter()
					.any(|record| record.script_tag().to_be_bytes() == script)
			})
	}
}
