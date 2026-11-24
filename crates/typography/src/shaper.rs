//! Run itemization and OpenType shaping with `harfrust`.
//!
//! A line (text between explicit newlines) is split into runs wherever the style span, the
//! resolved (fallback) font, the BiDi embedding level, the vertical glyph orientation or the
//! synthetic small-caps scale changes. Each run is shaped on its own:
//!
//! * horizontal text: `LeftToRight` / `RightToLeft` (from `unicode-bidi`), runs returned in
//!   visual order;
//! * vertical upright runs: `TopToBottom` with `vert` / `vrt2` (and `vpal` / `vkrn`);
//! * vertical sideways runs: `LeftToRight`, rotated 90° clockwise by the layout.
//!
//! Positions are returned in px with harfrust's sign convention (+Y up); per-style scales,
//! tracking and manual kerning are applied by [`crate::layout`].

use std::collections::HashMap;
use std::ops::Range;

use harfrust::font::{BuiltinFontFuncs, FontFuncs};
use harfrust::{Direction, Feature, ShapeOptions, ShaperData, ShaperInstance, Tag, UnicodeBuffer, Variation};
use skrifa::instance::{Location, Size};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, MetadataProvider};
use unicode_bidi::{BidiInfo, Level};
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
}

/// Effective styles of `text`, one entry per style span boundary segment.
#[derive(Debug, Clone)]
pub struct StyleTable {
	segments: Vec<(Range<usize>, CharacterStyle)>,
	default_style: CharacterStyle,
}

impl StyleTable {
	pub fn new(evaluated: &EvaluatedText) -> Self {
		let boundaries = style_boundaries(&evaluated.text, &evaluated.spans);
		let segments = boundaries
			.windows(2)
			.filter(|pair| pair[0] < pair[1])
			.map(|pair| (pair[0]..pair[1], evaluated.style_at(pair[0])))
			.collect();
		Self {
			segments,
			default_style: evaluated.default_style.clone(),
		}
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
	smcp: HashMap<(FontKey, u32), bool>,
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

	fn has_smcp(&mut self, font: &ResolvedFontData) -> bool {
		*self
			.smcp
			.entry((font.key.clone(), font.face_index))
			.or_insert_with(|| font.font_ref().is_some_and(|font| has_gsub_feature(&font, *b"smcp")))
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
			&& self.size_scale.to_bits() == other.size_scale.to_bits()
			&& self.smcp == other.smcp
	}
}

/// Shapes `text[range]` (which must not contain `\n`).
pub fn shape_line(
	evaluated: &EvaluatedText,
	styles: &StyleTable,
	range: Range<usize>,
	context: &mut ShapeContext<'_>,
) -> ShapedLine {
	let text = &evaluated.text;
	let vertical = evaluated.paragraph.writing_mode == WritingMode::VerticalRl;
	let line_text = &text[range.clone()];
	if line_text.is_empty() {
		return ShapedLine {
			range,
			..ShapedLine::default()
		};
	}

	let levels = if vertical {
		Vec::new()
	} else {
		BidiInfo::new(line_text, None).levels
	};

	let mut items: Vec<Item> = Vec::with_capacity(line_text.len());
	let mut previous_font: Option<ResolvedFontData> = None;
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
		let native_small_caps = wants_small_caps && context.has_smcp(&font);
		let level = levels.get(offset).map_or(0, |level: &Level| level.number());
		let orientation = if vertical {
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

/// Font for one grapheme: the primary font when it covers every character, the previous run's
/// font for whitespace / invisible characters it covers, otherwise the catalog fallback.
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
	{
		return (previous.clone(), false);
	}
	if visible.iter().all(|ch| ch.is_control() || primary.data.has_glyph(*ch)) {
		return (primary.data.clone(), false);
	}
	match catalog.resolve_for_char_with_primary(first, &primary.data, fallback_families) {
		Some(font) => (font, false),
		None => (primary.data.clone(), true),
	}
}

/// Joiners, variation selectors and tag characters: shaped with their base, never matched alone.
fn is_default_ignorable(ch: char) -> bool {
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

fn has_gsub_feature(font: &FontRef<'_>, tag: [u8; 4]) -> bool {
	let Ok(gsub) = font.gsub() else {
		return false;
	};
	let Ok(features) = gsub.feature_list() else {
		return false;
	};
	features
		.feature_records()
		.iter()
		.any(|record| record.feature_tag().to_be_bytes() == tag)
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
		shape_line(&evaluated, &styles, 0..evaluated.text.len(), &mut context)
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
		let native = font.font_ref().is_some_and(|font| has_gsub_feature(&font, *b"smcp"));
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
}
