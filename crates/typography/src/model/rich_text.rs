//! Byte ranged style spans and manual kerning.

use serde::{Deserialize, Serialize};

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

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
	while index > 0 && !text.is_char_boundary(index) {
		index -= 1;
	}
	index
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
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
