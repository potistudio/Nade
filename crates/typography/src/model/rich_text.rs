//! Byte ranged style spans and manual kerning, plus the UTF-8 / grapheme boundary helpers the
//! editing API ([`TextDocument::insert_str`](super::document::TextDocument::insert_str) & co.)
//! and cursor movement are built on.
//!
//! Every helper taking a byte offset accepts any `usize`: offsets past the end clamp to
//! `text.len()` and offsets inside a UTF-8 sequence snap back to its first byte.

use serde::{Deserialize, Serialize};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use std::ops::Range;

use super::style::{CharacterStyle, CharacterStylePatch};

/// Style override for `text[start..end]` (UTF-8 byte offsets). Later spans win.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StyleSpan {
	pub start: usize,
	pub end: usize,
	pub style: CharacterStylePatch,
}

impl StyleSpan {
	pub fn new(start: usize, end: usize, style: CharacterStylePatch) -> Self {
		Self { start, end, style }
	}

	pub fn contains(&self, byte_offset: usize) -> bool {
		(self.start..self.end).contains(&byte_offset)
	}

	pub fn is_empty(&self) -> bool {
		self.start >= self.end
	}
}

/// Manual kerning after the character starting at `byte_offset`, in 1/1000 em.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KerningOverride {
	pub byte_offset: usize,
	pub value: f32,
}

impl KerningOverride {
	pub const fn new(byte_offset: usize, value: f32) -> Self {
		Self { byte_offset, value }
	}
}

/// Spans clamped to `text` and snapped outwards to char boundaries. Empty spans are dropped;
/// order (and so priority) is kept.
pub fn normalize_spans(text: &str, spans: &[StyleSpan]) -> Vec<StyleSpan> {
	spans
		.iter()
		.filter_map(|span| {
			let start = floor_char_boundary(text, span.start.min(text.len()));
			let end = ceil_char_boundary(text, span.end.min(text.len()));
			(start < end && !span.style.is_empty()).then(|| StyleSpan::new(start, end, span.style.clone()))
		})
		.collect()
}

/// Overrides that land on a char boundary inside `text`, merged per offset and sorted.
pub fn normalize_kerning(text: &str, overrides: &[KerningOverride]) -> Vec<KerningOverride> {
	let mut normalized: Vec<KerningOverride> = Vec::new();
	for kerning in overrides {
		if kerning.byte_offset >= text.len() || !text.is_char_boundary(kerning.byte_offset) || kerning.value == 0.0 {
			continue;
		}
		match normalized
			.iter_mut()
			.find(|existing| existing.byte_offset == kerning.byte_offset)
		{
			Some(existing) => existing.value += kerning.value,
			None => normalized.push(*kerning),
		}
	}
	normalized.sort_by_key(|kerning| kerning.byte_offset);
	normalized
}

/// Effective style of the character at `byte_offset`.
pub fn style_at(default_style: &CharacterStyle, spans: &[StyleSpan], byte_offset: usize) -> CharacterStyle {
	let mut style = default_style.clone();
	for span in spans.iter().filter(|span| span.contains(byte_offset)) {
		span.style.apply_to(&mut style);
	}
	style
}

/// Manual kerning (1/1000 em) after the character at `byte_offset`.
pub fn kerning_at(overrides: &[KerningOverride], byte_offset: usize) -> f32 {
	overrides
		.iter()
		.filter(|kerning| kerning.byte_offset == byte_offset)
		.map(|kerning| kerning.value)
		.sum()
}

/// Byte offsets where the effective style changes (always includes `0` for non-empty text and
/// `text.len()`), sorted and deduplicated.
pub fn style_boundaries(text: &str, spans: &[StyleSpan]) -> Vec<usize> {
	let mut boundaries = vec![0, text.len()];
	for span in spans {
		boundaries.push(span.start.min(text.len()));
		boundaries.push(span.end.min(text.len()));
	}
	boundaries.sort_unstable();
	boundaries.dedup();
	boundaries
}

/// Canonical spans: sorted, non-overlapping, non-empty, with adjacent equal patches coalesced.
/// Overlapping input spans are flattened (later spans win), so the effective style of every
/// character is unchanged.
pub fn flatten_spans(text: &str, spans: &[StyleSpan]) -> Vec<StyleSpan> {
	let spans = normalize_spans(text, spans);
	if spans.is_empty() {
		return spans;
	}
	let mut flat = Vec::with_capacity(spans.len());
	for pair in style_boundaries(text, &spans).windows(2) {
		let (start, end) = (pair[0], pair[1]);
		let mut patch = CharacterStylePatch::default();
		for span in spans.iter().filter(|span| span.start <= start && end <= span.end) {
			patch.merge(&span.style);
		}
		flat.push(StyleSpan::new(start, end, patch));
	}
	coalesce_spans(&mut flat);
	flat
}

/// Drops empty spans / patches and joins touching spans with equal patches. `spans` must be
/// sorted and non-overlapping.
pub fn coalesce_spans(spans: &mut Vec<StyleSpan>) {
	let mut coalesced: Vec<StyleSpan> = Vec::with_capacity(spans.len());
	for span in spans.drain(..) {
		if span.is_empty() || span.style.is_empty() {
			continue;
		}
		match coalesced.last_mut() {
			Some(last) if last.end == span.start && last.style == span.style => last.end = span.end,
			_ => coalesced.push(span),
		}
	}
	*spans = coalesced;
}

/// `byte_offset` clamped to `text` and snapped back to a char boundary.
pub fn snap_char_boundary(text: &str, byte_offset: usize) -> usize {
	floor_char_boundary(text, byte_offset.min(text.len()))
}

/// Previous grapheme cluster boundary strictly before `byte_offset` (`0` at the start). From
/// inside a grapheme: that grapheme's start.
pub fn prev_grapheme_boundary(text: &str, byte_offset: usize) -> usize {
	let offset = snap_char_boundary(text, byte_offset);
	if offset == 0 {
		return 0;
	}
	let mut cursor = GraphemeCursor::new(offset, text.len(), true);
	cursor.prev_boundary(text, 0).ok().flatten().unwrap_or(0)
}

/// Next grapheme cluster boundary strictly after `byte_offset` (`text.len()` at the end).
pub fn next_grapheme_boundary(text: &str, byte_offset: usize) -> usize {
	let offset = snap_char_boundary(text, byte_offset);
	if offset >= text.len() {
		return text.len();
	}
	let mut cursor = GraphemeCursor::new(offset, text.len(), true);
	cursor.next_boundary(text, 0).ok().flatten().unwrap_or(text.len())
}

/// `byte_offset` if it is a grapheme boundary, else the start of its grapheme.
pub fn floor_grapheme_boundary(text: &str, byte_offset: usize) -> usize {
	let offset = snap_char_boundary(text, byte_offset);
	if is_grapheme_boundary(text, offset) {
		offset
	} else {
		prev_grapheme_boundary(text, offset)
	}
}

/// `byte_offset` if it is a grapheme boundary, else the end of its grapheme.
pub fn ceil_grapheme_boundary(text: &str, byte_offset: usize) -> usize {
	let offset = snap_char_boundary(text, byte_offset);
	if is_grapheme_boundary(text, offset) {
		offset
	} else {
		next_grapheme_boundary(text, offset)
	}
}

/// Whether `byte_offset` (clamped / snapped) separates two grapheme clusters.
pub fn is_grapheme_boundary(text: &str, byte_offset: usize) -> bool {
	let offset = snap_char_boundary(text, byte_offset);
	if offset == 0 || offset == text.len() {
		return true;
	}
	GraphemeCursor::new(offset, text.len(), true)
		.is_boundary(text, 0)
		.unwrap_or(true)
}

/// UAX #29 word segments holding a letter or digit (whitespace and punctuation are skipped).
fn words(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
	text.split_word_bound_indices()
		.filter(|(_, segment)| segment.chars().any(char::is_alphanumeric))
		.map(|(start, segment)| start..start + segment.len())
}

/// Start of the word containing or before `byte_offset` (`0` when there is none), like
/// Option+← on macOS.
pub fn prev_word_boundary(text: &str, byte_offset: usize) -> usize {
	let offset = snap_char_boundary(text, byte_offset);
	words(text)
		.take_while(|word| word.start < offset)
		.last()
		.map_or(0, |word| word.start)
}

/// End of the word containing or after `byte_offset` (`text.len()` when there is none), like
/// Option+→ on macOS.
pub fn next_word_boundary(text: &str, byte_offset: usize) -> usize {
	let offset = snap_char_boundary(text, byte_offset);
	words(text)
		.find(|word| word.end > offset)
		.map_or(text.len(), |word| word.end)
}

pub(crate) fn floor_char_boundary(text: &str, mut index: usize) -> usize {
	while index > 0 && !text.is_char_boundary(index) {
		index -= 1;
	}
	index
}

pub(crate) fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
	while index < text.len() && !text.is_char_boundary(index) {
		index += 1;
	}
	index
}

#[cfg(test)]
mod tests {
	use super::*;

	fn bold() -> CharacterStylePatch {
		CharacterStylePatch {
			font_weight: Some(700),
			..CharacterStylePatch::default()
		}
	}

	#[test]
	fn spans_snap_to_char_boundaries() {
		let text = "aあb";
		// "あ" occupies bytes 1..4.
		let spans = normalize_spans(text, &[StyleSpan::new(2, 3, bold()), StyleSpan::new(9, 12, bold())]);
		assert_eq!(spans, vec![StyleSpan::new(1, 4, bold())]);
		assert!(normalize_spans(text, &[StyleSpan::new(0, 2, CharacterStylePatch::default())]).is_empty());
	}

	#[test]
	fn later_spans_win() {
		let spans = vec![
			StyleSpan::new(0, 4, bold()),
			StyleSpan::new(
				2,
				4,
				CharacterStylePatch {
					font_weight: Some(300),
					..CharacterStylePatch::default()
				},
			),
		];
		let base = CharacterStyle::default();
		assert_eq!(style_at(&base, &spans, 0).font.weight, 700);
		assert_eq!(style_at(&base, &spans, 3).font.weight, 300);
		assert_eq!(style_at(&base, &spans, 4).font.weight, 400);
		assert_eq!(style_boundaries("abcdef", &spans), vec![0, 2, 4, 6]);
	}

	#[test]
	fn flattening_keeps_effective_styles() {
		let light = CharacterStylePatch {
			font_weight: Some(300),
			..CharacterStylePatch::default()
		};
		let red = CharacterStylePatch {
			fill_color: Some([1.0, 0.0, 0.0, 1.0]),
			..CharacterStylePatch::default()
		};
		let text = "abcdefgh";
		let spans = vec![
			StyleSpan::new(0, 6, bold()),
			StyleSpan::new(2, 4, light.clone()),
			StyleSpan::new(4, 8, red.clone()),
			StyleSpan::new(1, 1, red.clone()),
		];
		let flat = flatten_spans(text, &spans);
		let mut bold_red = bold();
		bold_red.merge(&red);
		assert_eq!(
			flat,
			vec![
				StyleSpan::new(0, 2, bold()),
				StyleSpan::new(2, 4, light),
				StyleSpan::new(4, 6, bold_red),
				StyleSpan::new(6, 8, red),
			]
		);
		let base = CharacterStyle::default();
		for byte in 0..text.len() {
			assert_eq!(style_at(&base, &flat, byte), style_at(&base, &spans, byte), "{byte}");
		}
	}

	#[test]
	fn coalescing_joins_touching_equal_spans() {
		let mut spans = vec![
			StyleSpan::new(0, 2, bold()),
			StyleSpan::new(2, 2, bold()),
			StyleSpan::new(2, 5, bold()),
			StyleSpan::new(5, 6, CharacterStylePatch::default()),
			StyleSpan::new(7, 9, bold()),
		];
		coalesce_spans(&mut spans);
		assert_eq!(spans, vec![StyleSpan::new(0, 5, bold()), StyleSpan::new(7, 9, bold())]);
	}

	#[test]
	fn grapheme_boundaries_keep_clusters_whole() {
		let family = "👨‍👩‍👧‍👦";
		let text = format!("a{family}e\u{301}あ");
		let emoji_end = 1 + family.len();
		let accent_end = emoji_end + "e\u{301}".len();
		assert_eq!(next_grapheme_boundary(&text, 0), 1);
		assert_eq!(next_grapheme_boundary(&text, 1), emoji_end);
		assert_eq!(next_grapheme_boundary(&text, 3), emoji_end, "from inside the emoji");
		assert_eq!(next_grapheme_boundary(&text, emoji_end), accent_end);
		assert_eq!(next_grapheme_boundary(&text, accent_end), text.len());
		assert_eq!(next_grapheme_boundary(&text, 999), text.len());
		assert_eq!(prev_grapheme_boundary(&text, text.len()), accent_end);
		assert_eq!(prev_grapheme_boundary(&text, accent_end), emoji_end);
		assert_eq!(prev_grapheme_boundary(&text, emoji_end), 1);
		assert_eq!(prev_grapheme_boundary(&text, 6), 1, "from inside the emoji");
		assert_eq!(prev_grapheme_boundary(&text, 1), 0);
		assert_eq!(prev_grapheme_boundary(&text, 0), 0);
		assert_eq!(floor_grapheme_boundary(&text, 6), 1);
		assert_eq!(ceil_grapheme_boundary(&text, 6), emoji_end);
		assert_eq!(ceil_grapheme_boundary(&text, emoji_end), emoji_end);
		assert!(!is_grapheme_boundary(&text, emoji_end + 1));
		assert_eq!(prev_grapheme_boundary("", 5), 0);
		assert_eq!(next_grapheme_boundary("", 5), 0);
		assert_eq!(next_grapheme_boundary("a\r\nb", 1), 3, "CRLF is one grapheme");
	}

	#[test]
	fn word_boundaries_skip_spaces_and_punctuation() {
		let text = "Hello, big  world!";
		assert_eq!(next_word_boundary(text, 0), 5);
		assert_eq!(next_word_boundary(text, 5), 10);
		assert_eq!(next_word_boundary(text, 7), 10);
		assert_eq!(next_word_boundary(text, 10), 17);
		assert_eq!(next_word_boundary(text, 17), text.len());
		assert_eq!(prev_word_boundary(text, text.len()), 12);
		assert_eq!(prev_word_boundary(text, 12), 7);
		assert_eq!(prev_word_boundary(text, 9), 7);
		assert_eq!(prev_word_boundary(text, 7), 0);
		assert_eq!(prev_word_boundary(text, 0), 0);
		assert_eq!(prev_word_boundary("  ", 2), 0);
		assert_eq!(next_word_boundary("  ", 0), 2);
		// Never panics inside a UTF-8 sequence.
		assert_eq!(next_word_boundary("日本", 1), next_word_boundary("日本", 0));
	}

	#[test]
	fn kerning_is_filtered_and_merged() {
		let text = "aあb";
		let overrides = normalize_kerning(
			text,
			&[
				KerningOverride::new(4, 10.0),
				KerningOverride::new(2, 50.0),
				KerningOverride::new(0, 5.0),
				KerningOverride::new(0, 5.0),
				KerningOverride::new(40, 5.0),
			],
		);
		assert_eq!(
			overrides,
			vec![KerningOverride::new(0, 10.0), KerningOverride::new(4, 10.0)]
		);
		assert_eq!(kerning_at(&overrides, 0), 10.0);
		assert_eq!(kerning_at(&overrides, 1), 0.0);
	}
}
