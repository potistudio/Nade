//! Rich text editing of a [`TextDocument`]: text insertion / deletion that keeps style spans and
//! manual kerning attached to their characters, style patching of ranges and pair kerning.
//!
//! Every operation accepts arbitrary byte offsets and never panics: offsets clamp to the text
//! and snap to UTF-8 char boundaries (ranges outwards), style ranges and kerning carets to
//! grapheme boundaries.
//! After an edit `spans` is canonical (see [`flatten_spans`]) and `kerning_overrides` normalized
//! ([`normalize_kerning`]). Only the base `text` is edited, not source text keys.

use std::ops::Range;

use super::document::TextDocument;
use super::rich_text::{
	KerningOverride, StyleSpan, ceil_char_boundary, ceil_grapheme_boundary, coalesce_spans, flatten_spans,
	floor_char_boundary, floor_grapheme_boundary, next_grapheme_boundary, next_word_boundary, normalize_kerning,
	prev_grapheme_boundary, prev_word_boundary, snap_char_boundary,
};
use nade_effect_model::EffectStack;

use super::style::{CharacterStylePatch, TextEffectScope};

/// Pair kerning closer to zero than this (1/1000 em) is removed.
pub const KERNING_EPSILON: f32 = 1e-3;

impl TextDocument {
	/// Inserts `inserted` at `byte_offset` and returns the offset right after it.
	///
	/// A span containing the offset, or ending at it, grows over the inserted text (typing
	/// continues the style before the caret); spans and kerning at or after the offset move with
	/// their characters. At the very start of the text there is no style before the caret, so a
	/// span starting there grows over the inserted text too (typing at index 0 of styled text
	/// keeps its style).
	pub fn insert_str(&mut self, byte_offset: usize, inserted: &str) -> usize {
		let at = snap_char_boundary(&self.text, byte_offset);
		if inserted.is_empty() {
			return at;
		}
		self.normalize_rich_text();
		let len = inserted.len();
		self.text.insert_str(at, inserted);
		for span in &mut self.spans {
			let leading = at == 0 && span.start == 0;
			if span.start >= at && !leading {
				span.start += len;
				span.end += len;
			} else if at <= span.end {
				span.end += len;
			}
		}
		coalesce_spans(&mut self.spans);
		for kerning in &mut self.kerning_overrides {
			if kerning.byte_offset >= at {
				kerning.byte_offset += len;
			}
		}
		at + len
	}

	/// Deletes `range` (either order) and returns the collapsed caret offset (its start).
	///
	/// Spans are clipped / shifted (emptied ones dropped, touching equal ones joined); kerning
	/// after a deleted character is dropped, later kerning shifts back.
	pub fn delete_range(&mut self, range: Range<usize>) -> usize {
		let (start, end) = self.char_range(range);
		if start == end {
			return start;
		}
		self.normalize_rich_text();
		self.text.replace_range(start..end, "");
		let deleted = end - start;
		let map = |offset: usize| match offset {
			offset if offset <= start => offset,
			offset if offset <= end => start,
			offset => offset - deleted,
		};
		for span in &mut self.spans {
			span.start = map(span.start);
			span.end = map(span.end);
		}
		coalesce_spans(&mut self.spans);
		self.kerning_overrides
			.retain(|kerning| !(start..end).contains(&kerning.byte_offset));
		for kerning in &mut self.kerning_overrides {
			kerning.byte_offset = map(kerning.byte_offset);
		}
		start
	}

	/// Replaces `range` with `replacement` and returns the offset after it. The replacement
	/// takes the style of the first replaced character; an empty range is a plain
	/// [`TextDocument::insert_str`].
	pub fn replace_range(&mut self, range: Range<usize>, replacement: &str) -> usize {
		let (start, end) = self.char_range(range);
		if start == end {
			return self.insert_str(start, replacement);
		}
		self.normalize_rich_text();
		let style = self
			.spans
			.iter()
			.find(|span| span.contains(start))
			.map(|span| span.style.clone());
		self.delete_range(start..end);
		let caret = self.insert_str(start, replacement);
		if caret > start {
			self.restyle(start, caret, |_| style.clone());
		}
		caret
	}

	/// Layers `patch` over the style of `range` (snapped outwards to grapheme boundaries),
	/// splitting the spans it partially covers.
	pub fn apply_style_patch(&mut self, range: Range<usize>, patch: CharacterStylePatch) {
		let (start, end) = self.grapheme_range(range);
		if start == end || patch.is_empty() {
			return;
		}
		self.normalize_rich_text();
		self.restyle(start, end, |existing| {
			let mut merged = existing.cloned().unwrap_or_default();
			merged.merge(&patch);
			Some(merged)
		});
	}

	/// Effect stack of the character starting at `byte_offset`: the last span over it that sets
	/// one, else the default style's (what [`style_at`](super::rich_text::style_at) resolves,
	/// without building the whole style).
	pub fn effects_at(&self, byte_offset: usize) -> &EffectStack {
		self.spans
			.iter()
			.rev()
			.filter(|span| span.contains(byte_offset))
			.find_map(|span| span.style.effects.as_ref())
			.unwrap_or(&self.default_style.effects)
	}

	/// Effect scope of the character starting at `byte_offset` (see [`Self::effects_at`]).
	pub fn effect_scope_at(&self, byte_offset: usize) -> TextEffectScope {
		self.spans
			.iter()
			.rev()
			.filter(|span| span.contains(byte_offset))
			.find_map(|span| span.style.effect_scope)
			.unwrap_or(self.default_style.effect_scope)
	}

	/// Resets `range` (snapped outwards to grapheme boundaries) to the default style.
	pub fn clear_style_in_range(&mut self, range: Range<usize>) {
		let (start, end) = self.grapheme_range(range);
		if start == end {
			return;
		}
		self.normalize_rich_text();
		self.restyle(start, end, |_| None);
	}

	/// Adds `delta` (1/1000 em) to the kerning of the pair around the caret at `byte_offset`
	/// (snapped to a grapheme boundary). Stored as a [`KerningOverride`] on the grapheme before
	/// the caret; removed once it is (near) zero. No-op at the text edges, next to a line break
	/// and for non-finite `delta`.
	pub fn adjust_kerning_at(&mut self, byte_offset: usize, delta: f32) {
		if !delta.is_finite() {
			return;
		}
		let Some(pair) = self.kerning_pair(byte_offset) else {
			return;
		};
		self.kerning_overrides = normalize_kerning(&self.text, &self.kerning_overrides);
		let value = self.kerning_at(byte_offset) + delta;
		self.kerning_overrides
			.retain(|kerning| !pair.contains(&kerning.byte_offset));
		if value.is_finite() && value.abs() >= KERNING_EPSILON {
			self.kerning_overrides.push(KerningOverride::new(pair.start, value));
			self.kerning_overrides.sort_by_key(|kerning| kerning.byte_offset);
		}
	}

	/// Manual kerning (1/1000 em) of the pair around the caret at `byte_offset`.
	pub fn kerning_at(&self, byte_offset: usize) -> f32 {
		let Some(pair) = self.kerning_pair(byte_offset) else {
			return 0.0;
		};
		self.kerning_overrides
			.iter()
			.filter(|kerning| pair.contains(&kerning.byte_offset) && kerning.value.is_finite())
			.map(|kerning| kerning.value)
			.sum()
	}

	pub fn prev_grapheme_boundary(&self, byte_offset: usize) -> usize {
		prev_grapheme_boundary(&self.text, byte_offset)
	}

	pub fn next_grapheme_boundary(&self, byte_offset: usize) -> usize {
		next_grapheme_boundary(&self.text, byte_offset)
	}

	pub fn prev_word_boundary(&self, byte_offset: usize) -> usize {
		prev_word_boundary(&self.text, byte_offset)
	}

	pub fn next_word_boundary(&self, byte_offset: usize) -> usize {
		next_word_boundary(&self.text, byte_offset)
	}

	/// Canonical spans and normalized kerning for the current text.
	fn normalize_rich_text(&mut self) {
		self.spans = flatten_spans(&self.text, &self.spans);
		self.kerning_overrides = normalize_kerning(&self.text, &self.kerning_overrides);
	}

	/// Sorted `(start, end)` clamped and snapped outwards to char boundaries (an empty range
	/// stays empty).
	fn char_range(&self, range: Range<usize>) -> (usize, usize) {
		let (start, end) = (range.start.min(range.end), range.start.max(range.end));
		if start == end {
			let at = snap_char_boundary(&self.text, start);
			return (at, at);
		}
		let len = self.text.len();
		(
			floor_char_boundary(&self.text, start.min(len)),
			ceil_char_boundary(&self.text, end.min(len)),
		)
	}

	/// Sorted `(start, end)` snapped outwards to grapheme boundaries.
	fn grapheme_range(&self, range: Range<usize>) -> (usize, usize) {
		let (start, end) = self.char_range(range);
		if start == end {
			return (start, end);
		}
		(
			floor_grapheme_boundary(&self.text, start),
			ceil_grapheme_boundary(&self.text, end),
		)
	}

	/// Bytes of the grapheme before the caret at `byte_offset`, when a kerning pair surrounds it.
	fn kerning_pair(&self, byte_offset: usize) -> Option<Range<usize>> {
		let caret = floor_grapheme_boundary(&self.text, byte_offset);
		if caret == 0 || caret >= self.text.len() {
			return None;
		}
		let before = prev_grapheme_boundary(&self.text, caret);
		let after = next_grapheme_boundary(&self.text, caret);
		let is_break = |slice: &str| matches!(slice, "\n" | "\r" | "\r\n" | "\u{2028}" | "\u{2029}");
		(!is_break(&self.text[before..caret]) && !is_break(&self.text[caret..after])).then_some(before..caret)
	}

	/// Rewrites the style of `start..end` (canonical spans required): `style(existing)` gives the
	/// new patch of each covered piece (`None` = default style), uncovered pieces get
	/// `style(None)`.
	fn restyle(
		&mut self,
		start: usize,
		end: usize,
		style: impl Fn(Option<&CharacterStylePatch>) -> Option<CharacterStylePatch>,
	) {
		let mut spans = Vec::with_capacity(self.spans.len() + 2);
		let mut cursor = start;
		let push = |spans: &mut Vec<StyleSpan>, range: Range<usize>, patch: Option<CharacterStylePatch>| {
			if let Some(patch) = patch
				&& range.start < range.end
			{
				spans.push(StyleSpan::new(range.start, range.end, patch));
			}
		};
		for span in std::mem::take(&mut self.spans) {
			if span.end <= start || span.start >= end {
				spans.push(span);
				continue;
			}
			let (inner_start, inner_end) = (span.start.max(start), span.end.min(end));
			push(&mut spans, span.start..start, Some(span.style.clone()));
			push(&mut spans, cursor..inner_start, style(None));
			push(&mut spans, inner_start..inner_end, style(Some(&span.style)));
			push(&mut spans, end..span.end, Some(span.style));
			cursor = inner_end;
		}
		push(&mut spans, cursor..end, style(None));
		spans.sort_by_key(|span| span.start);
		coalesce_spans(&mut spans);
		self.spans = spans;
	}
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

	fn red() -> CharacterStylePatch {
		CharacterStylePatch {
			fill_color: Some([1.0, 0.0, 0.0, 1.0]),
			..CharacterStylePatch::default()
		}
	}

	fn bold_red() -> CharacterStylePatch {
		let mut patch = bold();
		patch.merge(&red());
		patch
	}

	fn rich(text: &str, spans: &[(usize, usize, CharacterStylePatch)]) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.spans = spans
			.iter()
			.map(|(start, end, style)| StyleSpan::new(*start, *end, style.clone()))
			.collect();
		document
	}

	fn spans(document: &TextDocument) -> Vec<(usize, usize)> {
		document.spans.iter().map(|span| (span.start, span.end)).collect()
	}

	fn kerning(document: &TextDocument) -> Vec<(usize, f32)> {
		document
			.kerning_overrides
			.iter()
			.map(|kerning| (kerning.byte_offset, kerning.value))
			.collect()
	}

	#[test]
	fn insert_before_inside_at_end_and_after_a_span() {
		// "bc" bold.
		let base = rich("abcd", &[(1, 3, bold())]);

		let mut before = base.clone();
		assert_eq!(before.insert_str(0, "XY"), 2);
		assert_eq!(before.text, "XYabcd");
		assert_eq!(spans(&before), vec![(3, 5)]);

		// Typing at index 0 of text styled from its start keeps that style.
		let mut leading = rich("abcd", &[(0, 2, bold())]);
		assert_eq!(leading.insert_str(0, "XY"), 2);
		assert_eq!(leading.text, "XYabcd");
		assert_eq!(spans(&leading), vec![(0, 4)]);
		let mut whole = rich("ab", &[(0, 2, bold())]);
		whole.insert_str(0, "あ");
		assert_eq!(spans(&whole), vec![(0, 5)]);

		let mut at_start = base.clone();
		at_start.insert_str(1, "X");
		assert_eq!(
			spans(&at_start),
			vec![(2, 4)],
			"the span start moves with its character"
		);

		let mut inside = base.clone();
		assert_eq!(inside.insert_str(2, "XY"), 4);
		assert_eq!(inside.text, "abXYcd");
		assert_eq!(spans(&inside), vec![(1, 5)]);

		let mut at_end = base.clone();
		at_end.insert_str(3, "X");
		assert_eq!(at_end.text, "abcXd");
		assert_eq!(
			spans(&at_end),
			vec![(1, 4)],
			"typing continues the style before the caret"
		);

		let mut after = base.clone();
		after.insert_str(4, "X");
		assert_eq!(spans(&after), vec![(1, 3)]);

		let mut empty = base.clone();
		assert_eq!(empty.insert_str(2, ""), 2);
		assert_eq!(empty, base);
	}

	#[test]
	fn insert_handles_multibyte_text() {
		let family = "👨‍👩‍👧‍👦";
		// "本" (3..6) bold.
		let mut document = rich("日本語", &[(3, 6, bold())]);
		document.kerning_overrides = vec![KerningOverride::new(3, 50.0), KerningOverride::new(0, -20.0)];
		// Offset 4 is inside "本": snapped back to 3, before the span.
		assert_eq!(document.insert_str(4, family), 3 + family.len());
		assert_eq!(document.text, format!("日{family}本語"));
		assert_eq!(spans(&document), vec![(3 + family.len(), 6 + family.len())]);
		assert_eq!(kerning(&document), vec![(0, -20.0), (3 + family.len(), 50.0)]);
		assert_eq!(document.evaluate(0.0).style_at(3 + family.len()).font.weight, 700);

		// Inside the span: grows by the emoji's byte length.
		let end = document.text.len();
		let inside = 3 + family.len() + 3;
		document.insert_str(inside, "ü");
		assert_eq!(spans(&document), vec![(3 + family.len(), 6 + family.len() + 2)]);
		assert_eq!(document.text.len(), end + 2);
		let caret = document.insert_str(usize::MAX, "!");
		assert_eq!(caret, document.text.len());
	}

	#[test]
	fn delete_clips_spans_and_prunes_kerning() {
		// 0123456789
		// aaBBccDDee : "BB" bold, "cc" red, "DD" bold.
		let mut document = rich("aaBBccDDee", &[(2, 4, bold()), (4, 6, red()), (6, 8, bold())]);
		document.kerning_overrides = vec![
			KerningOverride::new(1, 10.0),
			KerningOverride::new(3, 20.0),
			KerningOverride::new(5, 30.0),
			KerningOverride::new(8, 40.0),
		];
		// Delete "Bcc" (partially inside the first span, the whole second one): spans 2..3 and
		// 3..5 become touching bold spans and coalesce.
		assert_eq!(
			document.delete_range(Range { start: 6, end: 3 }),
			3,
			"reversed ranges are fine"
		);
		assert_eq!(document.text, "aaBDDee");
		assert_eq!(spans(&document), vec![(2, 5)]);
		assert_eq!(kerning(&document), vec![(1, 10.0), (5, 40.0)]);

		// Delete across the end of the span and beyond the text.
		assert_eq!(document.delete_range(4..usize::MAX), 4);
		assert_eq!(document.text, "aaBD");
		assert_eq!(spans(&document), vec![(2, 4)]);
		assert_eq!(kerning(&document), vec![(1, 10.0)]);

		// Delete a whole span.
		document.delete_range(2..4);
		assert!(document.spans.is_empty());
		assert_eq!(document.delete_range(1..1), 1);
	}

	#[test]
	fn delete_snaps_to_char_boundaries() {
		let mut document = rich("aあb", &[(1, 4, bold())]);
		// 2..3 is inside "あ" (1..4): widened to the whole character.
		assert_eq!(document.delete_range(2..3), 1);
		assert_eq!(document.text, "ab");
		assert!(document.spans.is_empty());
	}

	#[test]
	fn replace_keeps_the_style_of_the_replaced_text() {
		let mut document = rich("aBCd", &[(1, 3, bold())]);
		assert_eq!(document.replace_range(1..3, "XYZ"), 4);
		assert_eq!(document.text, "aXYZd");
		assert_eq!(spans(&document), vec![(1, 4)]);

		// Replacing unstyled text right after a span does not inherit the span.
		assert_eq!(document.replace_range(4..5, "e"), 5);
		assert_eq!(document.text, "aXYZe");
		assert_eq!(spans(&document), vec![(1, 4)]);

		// The style of the first replaced character wins.
		let mut mixed = rich("abcd", &[(1, 2, bold()), (2, 3, red())]);
		mixed.replace_range(1..3, "日本");
		assert_eq!(mixed.text, "a日本d");
		assert_eq!(mixed.spans, vec![StyleSpan::new(1, 7, bold())]);

		// Empty replacement = delete, empty range = insert.
		assert_eq!(mixed.replace_range(1..7, ""), 1);
		assert!(mixed.spans.is_empty());
		assert_eq!(mixed.replace_range(1..1, "x"), 2);
		assert_eq!(mixed.text, "axd");
	}

	#[test]
	fn style_patch_splits_and_coalesces() {
		let mut document = rich("abcdefgh", &[(1, 7, bold())]);
		document.apply_style_patch(3..5, red());
		assert_eq!(
			document.spans,
			vec![
				StyleSpan::new(1, 3, bold()),
				StyleSpan::new(3, 5, bold_red()),
				StyleSpan::new(5, 7, bold()),
			]
		);
		// Covering the uncovered tail creates a new span next to the split ones.
		document.apply_style_patch(6..8, red());
		assert_eq!(
			document.spans,
			vec![
				StyleSpan::new(1, 3, bold()),
				StyleSpan::new(3, 5, bold_red()),
				StyleSpan::new(5, 6, bold()),
				StyleSpan::new(6, 7, bold_red()),
				StyleSpan::new(7, 8, red()),
			]
		);
		// Re-applying the same style over everything coalesces back into one span.
		document.apply_style_patch(0..8, bold_red());
		assert_eq!(document.spans, vec![StyleSpan::new(0, 8, bold_red())]);

		document.clear_style_in_range(2..4);
		assert_eq!(spans(&document), vec![(0, 2), (4, 8)]);
		document.clear_style_in_range(0..100);
		assert!(document.spans.is_empty());
		document.apply_style_patch(0..3, CharacterStylePatch::default());
		assert!(document.spans.is_empty(), "empty patches are ignored");
	}

	#[test]
	fn reapplying_an_identical_style_restores_one_span() {
		let mut document = rich("abcdef", &[(0, 6, bold())]);
		document.clear_style_in_range(2..4);
		assert_eq!(spans(&document), vec![(0, 2), (4, 6)]);
		document.apply_style_patch(2..4, bold());
		assert_eq!(document.spans, vec![StyleSpan::new(0, 6, bold())]);
	}

	#[test]
	fn style_ranges_snap_to_whole_graphemes() {
		let family = "👨‍👩‍👧‍👦";
		let mut document = TextDocument::new(format!("a{family}b"));
		// 5..6 is inside the emoji: the whole emoji is styled.
		document.apply_style_patch(5..6, bold());
		assert_eq!(spans(&document), vec![(1, 1 + family.len())]);
	}

	#[test]
	fn overlapping_legacy_spans_are_flattened_on_edit() {
		let mut document = rich("abcd", &[(0, 4, bold()), (1, 2, red())]);
		let before: Vec<_> = (0..4).map(|byte| document.evaluate(0.0).style_at(byte)).collect();
		document.insert_str(4, "e");
		let after = document.evaluate(0.0);
		for (byte, style) in before.iter().enumerate() {
			assert_eq!(&after.style_at(byte), style);
		}
		assert_eq!(spans(&document), vec![(0, 1), (1, 2), (2, 5)]);
	}

	#[test]
	fn pair_kerning_accumulates_and_vanishes_at_zero() {
		let mut document = TextDocument::new("AVあ\nB");
		document.adjust_kerning_at(1, -40.0);
		document.adjust_kerning_at(1, -10.0);
		assert_eq!(document.kerning_at(1), -50.0);
		assert_eq!(kerning(&document), vec![(0, -50.0)]);
		// Stored after the character before the caret, as layout expects.
		assert_eq!(
			document.evaluate(0.0).kerning_overrides,
			vec![KerningOverride::new(0, -50.0)]
		);

		// Caret inside "あ" snaps to its start: the V|あ pair.
		document.adjust_kerning_at(3, 25.0);
		assert_eq!(document.kerning_at(2), 25.0);
		assert_eq!(kerning(&document), vec![(0, -50.0), (1, 25.0)]);

		document.adjust_kerning_at(1, 50.0);
		assert_eq!(document.kerning_at(1), 0.0);
		assert_eq!(kerning(&document), vec![(1, 25.0)]);
		document.adjust_kerning_at(2, -25.0 + 1e-5);
		assert!(document.kerning_overrides.is_empty(), "near-zero kerning is removed");

		// Edges, line breaks and non-finite deltas are ignored.
		let untouched = document.clone();
		for caret in [0, 5, 6, 7, 100] {
			document.adjust_kerning_at(caret, 10.0);
		}
		document.adjust_kerning_at(1, f32::NAN);
		document.adjust_kerning_at(1, f32::INFINITY);
		assert_eq!(document, untouched);
		assert_eq!(document.kerning_at(0), 0.0);
	}

	#[test]
	fn navigation_methods_delegate_to_the_text() {
		let document = TextDocument::new("ab cd");
		assert_eq!(document.next_grapheme_boundary(0), 1);
		assert_eq!(document.prev_grapheme_boundary(5), 4);
		assert_eq!(document.next_word_boundary(0), 2);
		assert_eq!(document.prev_word_boundary(5), 3);
	}

	#[test]
	fn effects_resolve_like_styles_and_survive_edits() {
		let mut document = TextDocument::new("Hello world");
		document
			.default_style
			.effects
			.add(nade_effect_model::EffectKind::Invert);
		let mut glow = EffectStack::new();
		glow.add(nade_effect_model::EffectKind::Glow);
		document.apply_style_patch(
			6..11,
			CharacterStylePatch {
				effects: Some(glow.clone()),
				effect_scope: Some(TextEffectScope::Glyph),
				..CharacterStylePatch::default()
			},
		);
		assert_eq!(document.effects_at(0), &document.default_style.effects);
		assert_eq!(document.effect_scope_at(0), TextEffectScope::Span);
		assert_eq!(document.effects_at(7), &glow);
		assert_eq!(document.effect_scope_at(7), TextEffectScope::Glyph);
		assert_eq!(document.evaluate(0.0).style_at(7).effects, glow);
		// The span follows the text it styles.
		document.insert_str(0, ">> ");
		assert_eq!(document.effects_at(10), &glow);
		assert_ne!(document.effects_at(3), &glow);
	}
}
