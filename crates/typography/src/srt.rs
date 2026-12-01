//! Resilient SubRip (`.srt`) parsing and conversion into typography documents.
//!
//! [`parse_srt`] accepts the messy files found in the wild: UTF-8 BOMs, CRLF / CR line endings,
//! missing or malformed index numbers, extra blank lines, `.` millisecond separators, one to
//! three millisecond digits and WebVTT-style cue settings after the end timecode. Inline
//! `<b>`, `<i>`, `<u>` and `<font color="…">` tags become [`StyleSpan`]s; everything else is
//! stripped (except `<br>`, which is a newline) and literal `<` outside a tag survives.
//!
//! Two conversion modes mirror the architecture doc: [`cues_to_source_text_document`] merges
//! every cue into one layer's [`SourceTextTrack`] (with empty keys in the gaps), while
//! [`cues_to_clips`] expands one clip per cue.

use crate::model::animation::{KEY_TIME_EPSILON, SourceTextTrack};
use crate::model::appearance::{BLACK, BackgroundScope, FillStyle, PaintOrder, TextBackground, TextStroke, WHITE};
use crate::model::document::TextDocument;
use crate::model::font::FontSpec;
use crate::model::paragraph::{BlockAlign, LineHeightMode, TextAlign};
use crate::model::rich_text::{StyleSpan, flatten_spans};
use crate::model::style::{CharacterStyle, CharacterStylePatch};

/// Longest clip name [`cues_to_clips`] builds before truncating (in characters).
const MAX_CLIP_NAME_CHARS: usize = 32;

/// One subtitle entry.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCue {
	pub index: u32,
	/// Composition time, seconds.
	pub start_secs: f32,
	/// Composition time, seconds.
	pub end_secs: f32,
	/// Tag-free text (`<br>` became `\n`).
	pub text: String,
	/// Inline tags of the cue, flattened over `text`.
	pub spans: Vec<StyleSpan>,
}

/// Whether `cue` has finite, non-negative times and a positive length. Programmatic cues (not only
/// parsed ones) reach the importers, so both of them skip anything else.
pub fn is_valid_cue(cue: &SubtitleCue) -> bool {
	cue.start_secs.is_finite() && cue.end_secs.is_finite() && cue.start_secs >= 0.0 && cue.end_secs > cue.start_secs
}

impl SubtitleCue {
	/// Shown length in seconds (`0.0` for a degenerate cue).
	pub fn duration(&self) -> f32 {
		(self.end_secs - self.start_secs).max(0.0)
	}
}

/// One cue expanded to a timeline clip.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleClip {
	/// Short label for the clip (first line, truncated).
	pub name: String,
	pub start_time: f32,
	pub duration: f32,
	pub document: TextDocument,
}

/// Parses an `.srt` file into cues sorted by `(start_secs, end_secs)`.
///
/// Cues with unparsable or reversed timestamps and cues whose text is empty after stripping tags
/// are dropped; every other block is kept, even without an index line.
pub fn parse_srt(input: &str) -> Vec<SubtitleCue> {
	let normalized = normalize(input);
	let mut cues = Vec::new();
	let mut fallback_index = 0u32;
	for block in split_blocks(&normalized) {
		fallback_index += 1;
		if let Some(cue) = parse_block(&block, fallback_index) {
			cues.push(cue);
		}
	}
	cues.sort_by(|a, b| {
		a.start_secs
			.total_cmp(&b.start_secs)
			.then_with(|| a.end_secs.total_cmp(&b.end_secs))
	});
	cues
}

/// Merges `cues` into one layer: absolute Hold keys (composition time) per cue, an empty-text key
/// in every gap and after the last cue so subtitles disappear cleanly.
///
/// Returns `(start_time, duration, document)`, where `document.source_text` holds the keys at
/// their composition times (shift the document by `-start_time` for layer-local keys). The
/// document's fallback text is empty. It carries the [`apply_subtitle_style`] look.
pub fn cues_to_source_text_document(cues: &[SubtitleCue]) -> Option<(f32, f32, TextDocument)> {
	let mut ordered: Vec<&SubtitleCue> = cues.iter().filter(|cue| is_valid_cue(cue)).collect();
	let first = ordered.iter().map(|cue| cue.start_secs).fold(f32::INFINITY, f32::min);
	let last = ordered.iter().map(|cue| cue.end_secs).fold(f32::NEG_INFINITY, f32::max);
	if !first.is_finite() || !last.is_finite() || last <= first {
		return None;
	}
	ordered.sort_by(|a, b| {
		a.start_secs
			.total_cmp(&b.start_secs)
			.then_with(|| a.end_secs.total_cmp(&b.end_secs))
	});

	let mut track = SourceTextTrack::default();
	for (index, cue) in ordered.iter().enumerate() {
		if !cue.text.is_empty() {
			track.add_key(cue.start_secs, cue.text.clone(), cue.spans.clone());
		}
		// Blank the layer between cues (and after the last one). An overlapping next cue simply
		// takes over at its own start key.
		let gap = ordered
			.get(index + 1)
			.is_none_or(|next| next.start_secs > cue.end_secs + KEY_TIME_EPSILON);
		if gap && cue.end_secs > cue.start_secs {
			track.add_key(cue.end_secs, "", Vec::new());
		}
	}

	// Fallback content stays empty: the track alone decides what the layer shows.
	let mut document = TextDocument::new("");
	document.source_text = track;
	apply_subtitle_style(&mut document);
	Some((first, last - first, document))
}

/// Expands one clip per cue (`start_time` / `duration` in composition seconds).
///
/// Each clip's document carries the cue text, its spans and the [`apply_subtitle_style`] look.
pub fn cues_to_clips(cues: &[SubtitleCue]) -> Vec<SubtitleClip> {
	cues.iter()
		.filter(|cue| is_valid_cue(cue))
		.map(|cue| {
			let mut document = TextDocument::new(cue.text.clone());
			document.spans = cue.spans.clone();
			apply_subtitle_style(&mut document);
			SubtitleClip {
				name: clip_name(cue),
				start_time: cue.start_secs,
				duration: cue.duration(),
				document,
			}
		})
		.collect()
}

/// Gives `document` the readable subtitle look: white 42px text, a thin black outside stroke
/// and a semi-transparent rounded plate per line. Text, spans and keys stay.
pub fn apply_subtitle_style(document: &mut TextDocument) {
	document.default_style = CharacterStyle {
		font: FontSpec {
			weight: 600,
			..FontSpec::default()
		},
		font_size: 42.0,
		..CharacterStyle::default()
	};
	document.paragraph.alignment = TextAlign::Center;
	document.paragraph.block_alignment = BlockAlign::Center;
	document.paragraph.line_height = LineHeightMode::Auto(1.25);
	document.appearance.fill = FillStyle::Solid(WHITE);
	document.appearance.strokes = vec![TextStroke {
		id: 0,
		color: BLACK,
		width: 4.0,
		..TextStroke::default()
	}];
	document.appearance.paint_order = PaintOrder::FillOverStroke;
	document.appearance.background = TextBackground {
		enabled: true,
		scope: BackgroundScope::PerLine,
		color: [0.0, 0.0, 0.0, 0.62],
		padding: [8.0, 16.0, 8.0, 16.0],
		corner_radius: 8.0,
		..TextBackground::default()
	};
	// The strokes were replaced: curves keyed by the old stroke ids would animate the new one.
	document.animation.stroke_widths.clear();
	document.animation.stroke_colors.clear();
}

fn clip_name(cue: &SubtitleCue) -> String {
	let first_line = cue.text.lines().next().unwrap_or_default().trim();
	if first_line.is_empty() {
		return format!("Subtitle {}", cue.index);
	}
	match first_line.char_indices().nth(MAX_CLIP_NAME_CHARS) {
		Some((end, _)) => format!("{}…", &first_line[..end]),
		None => first_line.to_string(),
	}
}

// =============================================================================
// Parsing
// =============================================================================

fn normalize(input: &str) -> String {
	let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
	input.replace("\r\n", "\n").replace('\r', "\n")
}

fn split_blocks(input: &str) -> Vec<Vec<&str>> {
	let mut blocks = Vec::new();
	let mut current: Vec<&str> = Vec::new();
	for line in input.split('\n') {
		if line.trim().is_empty() {
			if !current.is_empty() {
				blocks.push(std::mem::take(&mut current));
			}
			continue;
		}
		current.push(line.trim_end());
	}
	if !current.is_empty() {
		blocks.push(current);
	}
	blocks
}

fn parse_block(block: &[&str], fallback_index: u32) -> Option<SubtitleCue> {
	let timing = block.iter().position(|line| line.contains("-->"))?;
	let (start_secs, end_secs) = parse_timing(block[timing])?;
	if end_secs <= start_secs {
		return None;
	}
	let index = block[..timing]
		.iter()
		.rev()
		.find_map(|line| line.trim().parse::<u32>().ok())
		.unwrap_or(fallback_index);
	let text_lines = &block[timing + 1..];
	if text_lines.is_empty() {
		return None;
	}
	let (raw_text, spans) = parse_inline_tags(&text_lines.join("\n"));
	let text = raw_text.trim_end().to_string();
	if text.trim().is_empty() {
		return None;
	}
	let spans = flatten_spans(&text, &spans);
	Some(SubtitleCue {
		index,
		start_secs,
		end_secs,
		text,
		spans,
	})
}

fn parse_timing(line: &str) -> Option<(f32, f32)> {
	let (start, rest) = line.split_once("-->")?;
	let start = parse_timecode(start.split_whitespace().next_back()?)?;
	// WebVTT style settings (`align:start position:0%`) follow the end timecode.
	let end = parse_timecode(rest.split_whitespace().next()?)?;
	Some((start, end))
}

/// `HH:MM:SS,mmm`, `HH:MM:SS.mmm`, missing milliseconds, 1–3 ms digits and missing hours.
fn parse_timecode(token: &str) -> Option<f32> {
	let token = token.trim();
	let (clock, fraction) = match token.rsplit_once([',', '.']) {
		Some((clock, fraction)) => (clock, Some(fraction)),
		None => (token, None),
	};
	let millis = match fraction {
		Some(fraction) => {
			if fraction.is_empty() || fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
				return None;
			}
			let value: u64 = fraction.parse().ok()?;
			value * 10u64.pow(3 - fraction.len() as u32)
		}
		None => 0,
	};
	let parts: Vec<&str> = clock.split(':').collect();
	if parts.is_empty() || parts.len() > 3 {
		return None;
	}
	let mut total_ms: u64 = 0;
	for (index, part) in parts.iter().enumerate() {
		if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
			return None;
		}
		let value: u64 = part.parse().ok()?;
		let scale = 60u64.pow((parts.len() - 1 - index) as u32);
		total_ms = total_ms.checked_add(value.checked_mul(scale)?.checked_mul(1000)?)?;
	}
	let total_ms = total_ms.checked_add(millis)?;
	Some(total_ms as f32 / 1000.0)
}

/// An opening style tag.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TagKind {
	Bold,
	Italic,
	Underline,
	Font,
}

impl TagKind {
	fn patch(self, color: Option<[f32; 4]>) -> CharacterStylePatch {
		match self {
			Self::Bold => CharacterStylePatch {
				font_weight: Some(700),
				..CharacterStylePatch::default()
			},
			Self::Italic => CharacterStylePatch {
				italic: Some(true),
				..CharacterStylePatch::default()
			},
			Self::Underline => CharacterStylePatch {
				underline: Some(true),
				..CharacterStylePatch::default()
			},
			Self::Font => CharacterStylePatch {
				fill_color: color,
				..CharacterStylePatch::default()
			},
		}
	}
}

enum Tag {
	/// `<br>` and friends.
	Break,
	/// A known or unknown tag without visible effect.
	Ignore,
	/// An opening style tag, with the `<font>` color when there is one.
	Open(TagKind, Option<[f32; 4]>),
	Close(TagKind),
}

fn parse_tag(inner: &str) -> Option<Tag> {
	let trimmed = inner.trim();
	let (closing, body) = match trimmed.strip_prefix('/') {
		Some(body) => (true, body.trim_start()),
		None => (false, trimmed),
	};
	let name_end = body
		.find(|character: char| character.is_whitespace() || character == '/')
		.unwrap_or(body.len());
	let name = &body[..name_end];
	let attributes = body[name_end..].trim_matches(|character: char| character.is_whitespace() || character == '/');
	if name.is_empty() || !name.starts_with(|character: char| character.is_ascii_alphabetic()) {
		return None;
	}
	let name = name.to_ascii_lowercase();
	let kind = match name.as_str() {
		"b" | "strong" => Some(TagKind::Bold),
		"i" | "em" => Some(TagKind::Italic),
		"u" => Some(TagKind::Underline),
		"font" => Some(TagKind::Font),
		_ => None,
	};
	if closing {
		return Some(kind.map_or(Tag::Ignore, Tag::Close));
	}
	if name == "br" {
		return Some(Tag::Break);
	}
	let self_closing = body.trim_end().ends_with('/');
	match kind {
		Some(kind) if !self_closing => {
			let color = (kind == TagKind::Font)
				.then(|| parse_color_attribute(attributes))
				.flatten();
			if kind == TagKind::Font && color.is_none() {
				return Some(Tag::Ignore);
			}
			Some(Tag::Open(kind, color))
		}
		_ => Some(Tag::Ignore),
	}
}

/// Turns inline tags into text and spans. Unknown tags are stripped, `<br>` is `\n`, tags left
/// open at the end of the cue cover the rest of the text and a `<` that does not start a tag is
/// literal text.
fn parse_inline_tags(input: &str) -> (String, Vec<StyleSpan>) {
	let mut text = String::with_capacity(input.len());
	let mut spans = Vec::new();
	// Open tags in opening order: kind, patch, start offset in `text`.
	let mut open: Vec<(TagKind, CharacterStylePatch, usize)> = Vec::new();
	let mut index = 0;
	while index < input.len() {
		let rest = &input[index..];
		let character = rest.chars().next().unwrap_or_default();
		if character != '<' {
			text.push(character);
			index += character.len_utf8();
			continue;
		}
		let Some(close) = rest.find('>') else {
			text.push('<');
			index += 1;
			continue;
		};
		let Some(tag) = parse_tag(&rest[1..close]) else {
			text.push('<');
			index += 1;
			continue;
		};
		index += close + 1;
		match tag {
			Tag::Break => text.push('\n'),
			Tag::Ignore => {}
			Tag::Open(kind, color) => open.push((kind, kind.patch(color), text.len())),
			Tag::Close(kind) => close_tags(&mut open, &mut spans, &text, kind),
		}
	}
	// Tags never closed cover the rest of the text.
	while let Some((_, patch, start)) = open.pop() {
		push_span(&mut spans, &text, start, patch);
	}
	(text, spans)
}

/// Closes the innermost tag of `kind`, and any tag left open inside it (malformed nesting such as
/// `<b><i>x</b>` closes both at `x`).
fn close_tags(
	open: &mut Vec<(TagKind, CharacterStylePatch, usize)>,
	spans: &mut Vec<StyleSpan>,
	text: &str,
	kind: TagKind,
) {
	let Some(matched) = open.iter().rposition(|(open_kind, ..)| *open_kind == kind) else {
		return;
	};
	while open.len() > matched {
		let (_, patch, start) = open.pop().expect("index checked");
		push_span(spans, text, start, patch);
	}
}

fn push_span(spans: &mut Vec<StyleSpan>, text: &str, start: usize, patch: CharacterStylePatch) {
	if start < text.len() && !patch.is_empty() {
		spans.push(StyleSpan::new(start, text.len(), patch));
	}
}

fn parse_color_attribute(attributes: &str) -> Option<[f32; 4]> {
	let compact: String = attributes
		.chars()
		.filter(|character| !character.is_whitespace())
		.collect();
	let lower = compact.to_ascii_lowercase();
	let mut search = 0;
	while let Some(found) = lower[search..].find("color=") {
		let value_start = search + found + "color=".len();
		let value = compact[value_start..]
			.split(['"', '\'', ','])
			.find(|part| !part.is_empty())?;
		if let Some(color) = parse_color(value) {
			return Some(color);
		}
		search = value_start;
	}
	None
}

fn parse_color(value: &str) -> Option<[f32; 4]> {
	let value = value.trim();
	if let Some(hex) = value.strip_prefix('#') {
		return parse_hex_color(hex);
	}
	let rgb: [f32; 3] = match value.to_ascii_lowercase().as_str() {
		"red" => [1.0, 0.0, 0.0],
		"white" => [1.0, 1.0, 1.0],
		"yellow" => [1.0, 1.0, 0.0],
		"cyan" | "aqua" => [0.0, 1.0, 1.0],
		"green" | "lime" => [0.0, 1.0, 0.0],
		"blue" => [0.0, 0.0, 1.0],
		"orange" => [1.0, 0.5, 0.0],
		"black" => [0.0, 0.0, 0.0],
		"magenta" | "fuchsia" => [1.0, 0.0, 1.0],
		"gray" | "grey" => [0.5, 0.5, 0.5],
		_ => return None,
	};
	Some([rgb[0], rgb[1], rgb[2], 1.0])
}

/// `#RGB`, `#RRGGBB` and `#RRGGBBAA`.
fn parse_hex_color(hex: &str) -> Option<[f32; 4]> {
	if !hex.is_ascii() {
		return None;
	}
	fn nibble(text: &str) -> Option<f32> {
		u8::from_str_radix(text, 16).ok().map(|value| f32::from(value) / 255.0)
	}
	let channel = |text: &str| -> Option<f32> {
		match text.len() {
			1 => nibble(text).map(|value| value * 17.0),
			2 => nibble(text),
			_ => None,
		}
	};
	let (red, green, blue, alpha) = match hex.len() {
		3 => (channel(&hex[0..1])?, channel(&hex[1..2])?, channel(&hex[2..3])?, 1.0),
		6 => (channel(&hex[0..2])?, channel(&hex[2..4])?, channel(&hex[4..6])?, 1.0),
		8 => (
			channel(&hex[0..2])?,
			channel(&hex[2..4])?,
			channel(&hex[4..6])?,
			channel(&hex[6..8])?,
		),
		_ => return None,
	};
	Some([red, green, blue, alpha])
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::paragraph::WritingMode;
	use crate::model::rich_text::style_at;
	use crate::model::style::CharacterStyle;

	fn text() -> &'static str {
		"\u{FEFF}1\r\n\
		 00:00:01,000 --> 00:00:03,500\r\n\
		 こんにちは\r\n\
		 世界\r\n\
		 \r\n\
		 \r\n\
		 2\r\n\
		 00:00:04,000 --> 00:00:06,000\r\n\
		 Second line\r\n"
	}

	fn style(cue: &SubtitleCue, needle: &str) -> CharacterStyle {
		let offset = cue
			.text
			.find(needle)
			.unwrap_or_else(|| panic!("{needle} in {:?}", cue.text));
		style_at(&CharacterStyle::default(), &cue.spans, offset)
	}

	#[test]
	fn parses_standard_srt_with_bom_and_crlf() {
		let cues = parse_srt(text());
		assert_eq!(cues.len(), 2);
		assert_eq!(cues[0].index, 1);
		assert_eq!(cues[0].start_secs, 1.0);
		assert_eq!(cues[0].end_secs, 3.5);
		assert_eq!(cues[0].text, "こんにちは\n世界");
		assert!(cues[0].spans.is_empty());
		assert_eq!(cues[0].duration(), 2.5);
		assert_eq!(cues[1].index, 2);
		assert_eq!(cues[1].text, "Second line");
		assert_eq!(cues[1].start_secs, 4.0);
		assert_eq!(parse_srt(""), Vec::new());
		assert!(parse_srt("\r\n\r\n   \r\n").is_empty());
	}

	#[test]
	fn parses_inline_tags_into_spans() {
		let srt = "1\n00:00:00,000 --> 00:00:02,000\n\
		           <b>Bold</b> <i>Italic</i> <u>Under</u> \
		           <font color=\"#FF8800\">Orange</font> <font color=\"yellow\">Yellow</font>\n";
		let cues = parse_srt(srt);
		let cue = &cues[0];
		assert_eq!(cue.text, "Bold Italic Under Orange Yellow");
		assert_eq!(style(cue, "Bold").font.weight, 700);
		assert!(style(cue, "Italic").font.italic);
		assert!(style(cue, "Under").decoration.underline);
		assert_eq!(style(cue, "Orange").fill_color, Some([1.0, 136.0 / 255.0, 0.0, 1.0]));
		assert_eq!(style(cue, "Yellow").fill_color, Some([1.0, 1.0, 0.0, 1.0]));
		assert_eq!(style(cue, " ").font.weight, 400);

		// Nested tags merge, named/short hex colors parse.
		let nested =
			parse_srt("1\n00:00:00,000 --> 00:00:01,000\n<b><font color=\"#FF0000\">Important</font></b> plain\n");
		let cue = &nested[0];
		assert_eq!(cue.text, "Important plain");
		let important = style(cue, "Important");
		assert_eq!(important.font.weight, 700);
		assert_eq!(important.fill_color, Some([1.0, 0.0, 0.0, 1.0]));
		assert_eq!(style(cue, "plain").fill_color, None);

		let short = parse_srt("1\n00:00:00,000 --> 00:00:01,000\n<font color=#F80>t</font>\n");
		assert_eq!(short[0].spans[0].style.fill_color, Some([1.0, 136.0 / 255.0, 0.0, 1.0]));
		let alpha = parse_srt("1\n00:00:00,000 --> 00:00:01,000\n<font color=\"#00FF0080\">t</font>\n");
		assert_eq!(alpha[0].spans[0].style.fill_color, Some([0.0, 1.0, 0.0, 128.0 / 255.0]));
	}

	#[test]
	fn handles_breaks_unclosed_unknown_and_literal_tags() {
		let cues = parse_srt(
			"1\n00:00:00,000 --> 00:00:01,000\nfirst<br>second<br/>third\n\n\
			 2\n00:00:02,000 --> 00:00:03,000\n<b>unclosed bold\n\n\
			 3\n00:00:04,000 --> 00:00:05,000\n<font face=\"Arial\">Plain <unknown>x</unknown></font> end\n\n\
			 4\n00:00:06,000 --> 00:00:07,000\nx < 5 and y > 3\n",
		);
		assert_eq!(cues.len(), 4);
		assert_eq!(cues[0].text, "first\nsecond\nthird");
		assert_eq!(cues[1].text, "unclosed bold");
		assert_eq!(cues[1].spans.len(), 1);
		assert_eq!(cues[1].spans[0].start, 0);
		assert_eq!(cues[1].spans[0].end, cues[1].text.len());
		assert_eq!(style(&cues[1], "unclosed").font.weight, 700);
		assert_eq!(cues[2].text, "Plain x end");
		assert!(cues[2].spans.is_empty());
		assert_eq!(cues[3].text, "x < 5 and y > 3");
	}

	#[test]
	fn skips_malformed_blocks_and_accepts_loose_timing() {
		let srt = "1\n00:00:09,000 --> 00:00:08,000\nreversed\n\n\
		           \n\n\
		           garbage line\n00:00:00,000 --> 00:00:00,000\nzero length\n\n\
		           --> 00:00:01,000\nbroken timing\n\n\
		           00:00:01.5 --> 00:00:02.25\nshort ms\n\n\
		           7\n00:00:05,000 --> 00:00:06,000 align:start position:10%\nwebvtt settings\n\n\
		           not a number\n00:00:10,000 --> 00:00:11,000\nmissing index\n\n\
		           1\n00:00:20,000 --> 00:00:21,000\n<b></b>\n\n\
		           1\n00:00:30,000 --> 00:00:31,000\n   \n";
		let cues = parse_srt(srt);
		assert_eq!(
			cues.iter()
				.map(|cue| (cue.start_secs, cue.end_secs, cue.text.as_str()))
				.collect::<Vec<_>>(),
			vec![
				(1.5, 2.25, "short ms"),
				(5.0, 6.0, "webvtt settings"),
				(10.0, 11.0, "missing index"),
			]
		);
		assert_eq!(cues[0].index, 4, "fallback index counts every block");
		assert_eq!(cues[1].index, 7, "a real index line wins");
		assert_eq!(cues[2].index, 6);
	}

	#[test]
	fn sorts_cues_by_time() {
		let cues = parse_srt(
			"1\n00:00:05,000 --> 00:00:06,000\nlate\n\n\
			 2\n00:00:01,000 --> 00:00:02,000\nearly\n\n\
			 3\n00:00:01,000 --> 00:00:01,500\nearlier end\n",
		);
		assert_eq!(
			cues.iter().map(|cue| cue.text.as_str()).collect::<Vec<_>>(),
			vec!["earlier end", "early", "late"]
		);
	}

	#[test]
	fn timecode_parser_is_tolerant() {
		assert_eq!(parse_timecode("00:00:01,000"), Some(1.0));
		assert_eq!(parse_timecode("01:02:03,004"), Some(3723.004));
		assert_eq!(parse_timecode("00:00:01.5"), Some(1.5));
		assert_eq!(parse_timecode("00:00:01"), Some(1.0));
		assert_eq!(parse_timecode("02:03,500"), Some(123.5));
		assert_eq!(parse_timecode("00:00:01,0000"), None);
		assert_eq!(parse_timecode("-00:00:01,000"), None);
		assert_eq!(parse_timecode("00:00:xx,000"), None);
		assert_eq!(parse_timecode(""), None);
		assert_eq!(
			parse_color("#ABC"),
			Some([170.0 / 255.0, 187.0 / 255.0, 204.0 / 255.0, 1.0])
		);
		assert_eq!(parse_color("Red"), Some([1.0, 0.0, 0.0, 1.0]));
		assert_eq!(parse_color("chartreuse"), None);
	}

	#[test]
	fn source_text_document_holds_cues_and_blanks_the_gaps() {
		let cues = parse_srt(
			"1\n00:00:01,000 --> 00:00:03,000\n<b>First</b>\n\n\
			 2\n00:00:05,000 --> 00:00:06,000\nSecond\n",
		);
		let (start, duration, document) = cues_to_source_text_document(&cues).expect("document");
		assert_eq!(start, 1.0);
		assert!((duration - 5.0).abs() < 1e-5);
		assert_eq!(
			document.source_text.key_times(),
			vec![1.0, 3.0, 5.0, 6.0],
			"cue starts, gap and final blank"
		);

		let (text, spans) = document.source_text.evaluate_at(1.0, &document.text, &document.spans);
		assert_eq!(text, "First");
		assert_eq!(spans, cues[0].spans);
		assert_eq!(
			document.source_text.evaluate_at(2.5, &document.text, &document.spans).0,
			"First"
		);
		assert_eq!(
			document.source_text.evaluate_at(4.0, &document.text, &document.spans).0,
			"",
			"the gap between cues is blank"
		);
		assert_eq!(
			document.source_text.evaluate_at(5.5, &document.text, &document.spans).0,
			"Second"
		);
		assert_eq!(
			document.source_text.evaluate_at(6.0, &document.text, &document.spans).0,
			""
		);
		assert_eq!(
			document.source_text.evaluate_at(9.0, &document.text, &document.spans).0,
			""
		);
		assert_eq!(document.text, "");

		// The subtitle look never eats the keys.
		assert_eq!(document.default_style.font_size, 42.0);
		assert!(document.appearance.background.enabled);
		assert_eq!(document.paragraph.alignment, TextAlign::Center);
		let evaluated = document.evaluate(1.5);
		assert_eq!(evaluated.text, "First");
		assert_eq!(evaluated.style_at(0).font.weight, 700);
		assert_eq!(evaluated.spans, flatten_spans("First", &cues[0].spans));
		assert!(cues_to_source_text_document(&[]).is_none());
	}

	#[test]
	fn source_text_document_blanks_after_the_last_cue_and_keeps_overlaps() {
		let cues = parse_srt(
			"1\n00:00:00,000 --> 00:00:02,000\nA\n\n\
			 2\n00:00:01,500 --> 00:00:03,000\nB\n",
		);
		let (start, duration, document) = cues_to_source_text_document(&cues).unwrap();
		assert_eq!(start, 0.0);
		assert_eq!(duration, 3.0);
		// The overlapping cue takes over at 1.5 s; no blank key kills it at 2.0 s.
		assert_eq!(document.source_text.key_times(), vec![0.0, 1.5, 3.0]);
		assert_eq!(document.source_text.evaluate_at(1.75, "", &[]).0, "B");
		assert_eq!(document.source_text.evaluate_at(2.5, "", &[]).0, "B");
		assert_eq!(document.source_text.evaluate_at(3.0, "", &[]).0, "");
	}

	#[test]
	fn clips_carry_timing_spans_and_the_subtitle_look() {
		let cues = parse_srt(
			"1\n00:00:01,500 --> 00:00:04,000\nFirst <i>line</i>\nsecond line\n\n\
			 2\n00:00:05,000 --> 00:00:06,250\n",
		);
		// The second cue has no text lines, so only the first survives.
		assert_eq!(cues.len(), 1);
		let clips = cues_to_clips(&cues);
		assert_eq!(clips.len(), 1);
		let clip = &clips[0];
		assert_eq!(clip.name, "First line");
		assert_eq!(clip.start_time, 1.5);
		assert_eq!(clip.duration, 2.5);
		assert_eq!(clip.document.text, cues[0].text);
		assert_eq!(clip.document.spans, cues[0].spans);
		assert_eq!(clip.document.default_style.font_size, 42.0);
		assert!(clip.document.appearance.background.enabled);
		assert!(cues_to_clips(&[]).is_empty());

		// Names stay short and never split a character.
		let mut cue = cues[0].clone();
		cue.text = "縦書きのとても長い字幕タイトルがここにあります".repeat(2);
		cue.spans.clear();
		let clip = &cues_to_clips(&[cue.clone()])[0];
		assert!(clip.name.chars().count() <= MAX_CLIP_NAME_CHARS + 1);
		assert!(clip.name.ends_with('…'));
		assert!(cue.text.starts_with(&clip.name[..clip.name.len() - '…'.len_utf8()]));
	}

	#[test]
	fn subtitles_stay_horizontal() {
		let cues = parse_srt("1\n00:00:00,000 --> 00:00:01,000\nx\n");
		let (_, _, document) = cues_to_source_text_document(&cues).unwrap();
		assert_eq!(document.paragraph.writing_mode, WritingMode::HorizontalTb);
	}

	fn programmatic_cue(index: u32, start_secs: f32, end_secs: f32, text: &str) -> SubtitleCue {
		SubtitleCue {
			index,
			start_secs,
			end_secs,
			text: text.into(),
			spans: Vec::new(),
		}
	}

	#[test]
	fn invalid_programmatic_cues_are_skipped() {
		let cues = vec![
			programmatic_cue(1, f32::NAN, 2.0, "nan start"),
			programmatic_cue(2, 1.0, f32::INFINITY, "inf end"),
			programmatic_cue(3, -1.0, 2.0, "negative"),
			programmatic_cue(4, 5.0, 4.0, "reversed"),
			programmatic_cue(5, 6.0, 6.0, "empty"),
			programmatic_cue(6, 2.0, 3.0, "valid"),
		];
		assert!(cues.iter().filter(|cue| is_valid_cue(cue)).count() == 1);

		let clips = cues_to_clips(&cues);
		assert_eq!(clips.len(), 1);
		assert_eq!(clips[0].name, "valid");
		assert_eq!((clips[0].start_time, clips[0].duration), (2.0, 1.0));

		let (start, duration, document) = cues_to_source_text_document(&cues).unwrap();
		assert_eq!((start, duration), (2.0, 1.0));
		assert_eq!(document.source_text.key_times(), vec![2.0, 3.0]);
		assert!(document.source_text.keys.iter().all(|key| key.time.is_finite()));

		let only_invalid = &cues[..5];
		assert!(cues_to_source_text_document(only_invalid).is_none());
		assert!(cues_to_clips(only_invalid).is_empty());
	}
}
