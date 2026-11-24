//! Interactive geometry of a [`TextLayout`]: hit testing, carets, selection highlights and
//! cursor movement, in layer-local px for both writing modes.
//!
//! A line is handled as a row of *items* in visual order: one grapheme (all the clusters
//! sharing its [`LaidOutCluster::grapheme_index`]) or one whole tate-chu-yoko unit. Hits always
//! land on item edges, so they never split a grapheme. A [`Caret`] pairs an offset with a
//! [`CaretAffinity`], which picks one of the two positions an offset has at a direction boundary
//! inside a line; offset-only APIs use downstream affinity. The offset where a soft-wrapped line
//! ends is always drawn at the start of the next line.
//!
//! * [`WritingMode::HorizontalTb`](crate::WritingMode::HorizontalTb): inline axis = x, lines stack downward (+Y).
//! * [`WritingMode::VerticalRl`](crate::WritingMode::VerticalRl): inline axis = y, line 0 is the rightmost column and lines
//!   stack toward −X. Inside a tate-chu-yoko unit the digits run along x: a caret between two of
//!   them is a vertical bar, and a click selects between them by x.

use std::ops::Range;

use crate::layout::{LaidOutCluster, LaidOutLine, Rect, TextLayout};
use crate::model::rich_text::{
	next_grapheme_boundary, next_word_boundary, prev_grapheme_boundary, prev_word_boundary, snap_char_boundary,
};
use crate::model::style::DEFAULT_FONT_SIZE;

/// Thickness of the highlight of a selected empty line, relative to the line's thickness.
pub const EMPTY_LINE_SELECTION_RATIO: f32 = 0.35;
/// Part of a tate-chu-yoko slot at each end (along the column) that hits the unit's edge
/// instead of a position between its characters.
const TCY_EDGE_BAND: f32 = 0.25;
/// Tolerance for "same position" comparisons, px.
const EPSILON: f32 = 1e-4;

/// Which side of a caret offset the caret belongs to, where one byte offset has two visual
/// positions (a direction boundary inside a line).
///
/// `Downstream` draws the caret at the leading edge of the item that starts at the offset;
/// `Upstream` at the trailing edge of the item that ends there. In `"abc אבג"` offset 4 is both
/// the right edge of `' '` (upstream) and the right edge of the right-to-left run (downstream).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CaretAffinity {
	#[default]
	Downstream,
	Upstream,
}

/// A caret: a byte offset plus the side of it the caret is drawn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Caret {
	pub offset: usize,
	pub affinity: CaretAffinity,
}

impl Caret {
	pub fn downstream(offset: usize) -> Self {
		Self {
			offset,
			affinity: CaretAffinity::Downstream,
		}
	}

	pub fn upstream(offset: usize) -> Self {
		Self {
			offset,
			affinity: CaretAffinity::Upstream,
		}
	}
}

/// Tolerance for "same caret stop" along the line, px.
const STOP_EPSILON: f32 = 1e-3;

/// One visual caret stop of a line: an item edge.
#[derive(Debug, Clone, Copy)]
struct CaretStop {
	inline: f32,
	caret: Caret,
	/// The right edge of its item (else the left edge).
	right_edge: bool,
}

/// Caret movement for [`TextLayout::move_caret`] / [`TextLayout::move_cursor`].
///
/// `Left` / `Right` / `Up` / `Down` are visual: they step graphemes along the inline axis
/// (`Left` / `Right` horizontally, `Up` / `Down` vertically) and change lines across it,
/// keeping the caret's inline position. In horizontal text `Left` / `Right` move to the nearest
/// caret position on screen, so they follow right-to-left runs visually (past the line's
/// visual end they continue on the next / previous line in the paragraph's direction);
/// `PrevGrapheme` / `NextGrapheme` always step logically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorMove {
	Left,
	Right,
	Up,
	Down,
	/// Start of the visual line.
	LineStart,
	/// End of the visual line (before the last grapheme of a soft-wrapped line, whose end offset
	/// belongs to the next line).
	LineEnd,
	DocStart,
	DocEnd,
	PrevGrapheme,
	NextGrapheme,
	PrevWord,
	NextWord,
}

/// One hit-testable unit of a line.
#[derive(Debug, Clone)]
struct Item {
	/// Indices into [`TextLayout::clusters`].
	clusters: Range<usize>,
	bytes: Range<usize>,
	/// Physical inline extent `(low, high)`: x (horizontal) or y (vertical).
	inline: (f32, f32),
	rtl: bool,
	tcy: bool,
}

impl Item {
	/// Inline coordinate of the edge before `bytes.start` (logical start).
	fn leading(&self) -> f32 {
		if self.rtl { self.inline.1 } else { self.inline.0 }
	}

	/// Inline coordinate of the edge after `bytes.end` (logical end).
	fn trailing(&self) -> f32 {
		if self.rtl { self.inline.0 } else { self.inline.1 }
	}

	fn distance(&self, inline: f32) -> f32 {
		if inline < self.inline.0 {
			self.inline.0 - inline
		} else if inline > self.inline.1 {
			inline - self.inline.1
		} else {
			0.0
		}
	}
}

/// Caret position inside a line.
#[derive(Debug, Clone, Copy, PartialEq)]
enum CaretPosition {
	/// Across the line at this inline coordinate.
	Inline(f32),
	/// Between two characters of a tate-chu-yoko unit: along the column at `x`, over the slot.
	Cross { x: f32, inline: (f32, f32) },
}

impl CaretPosition {
	fn inline(self) -> f32 {
		match self {
			Self::Inline(inline) => inline,
			Self::Cross { inline, .. } => (inline.0 + inline.1) * 0.5,
		}
	}
}

impl TextLayout {
	/// Caret byte offset closest to the layer-local point `local` ([`Self::hit_test_caret`]
	/// without its affinity).
	pub fn hit_test(&self, local: [f32; 2]) -> usize {
		self.hit_test_caret(local).offset
	}

	/// Caret closest to the layer-local point `local`: the nearest line along the block axis,
	/// then the nearest grapheme edge along the inline axis. The affinity keeps the caret on the
	/// clicked edge where a direction boundary gives one offset two positions.
	pub fn hit_test_caret(&self, local: [f32; 2]) -> Caret {
		let local = local.map(|value| if value.is_finite() { value } else { 0.0 });
		if self.lines.is_empty() {
			return Caret::downstream(0);
		}
		let line = self.closest_line(self.block_coordinate(local));
		self.hit_line_caret(line, local)
	}

	/// Caret line `(p0, p1)` at `byte_offset` with downstream affinity
	/// ([`Self::caret_segment_for`]).
	pub fn caret_segment(&self, byte_offset: usize) -> ([f32; 2], [f32; 2]) {
		self.caret_segment_for(Caret::downstream(byte_offset))
	}

	/// Caret line `(p0, p1)` of `caret`, layer-local: across the line's box at the caret's
	/// inline position (vertical bar in horizontal text, horizontal bar in vertical text; a
	/// vertical bar over the slot between two tate-chu-yoko characters).
	pub fn caret_segment_for(&self, caret: Caret) -> ([f32; 2], [f32; 2]) {
		let vertical = self.is_vertical();
		let Some(line_index) = self.line_index_at(caret.offset) else {
			return if vertical {
				([-DEFAULT_FONT_SIZE * 0.5, 0.0], [DEFAULT_FONT_SIZE * 0.5, 0.0])
			} else {
				([0.0, -DEFAULT_FONT_SIZE * 0.8], [0.0, DEFAULT_FONT_SIZE * 0.2])
			};
		};
		let line = &self.lines[line_index];
		let (low, high) = self.line_block_extent(line);
		let caret = Caret {
			offset: caret.offset.min(self.text_len),
			..caret
		};
		match self.caret_position(line, caret) {
			CaretPosition::Inline(inline) if vertical => ([low, inline], [high, inline]),
			CaretPosition::Inline(inline) => ([inline, low], [inline, high]),
			CaretPosition::Cross { x, inline } => ([x, inline.0], [x, inline.1]),
		}
	}

	/// Highlight rects of `range` (either order), line by line in visual order. Selected
	/// graphemes that touch on a line merge into one rect spanning the line's thickness; a
	/// selected empty line gets a strip [`EMPTY_LINE_SELECTION_RATIO`] of its thickness wide.
	pub fn selection_rects(&self, range: Range<usize>) -> Vec<Rect> {
		let start = range.start.min(range.end).min(self.text_len);
		let end = range.start.max(range.end).min(self.text_len);
		let mut rects = Vec::new();
		if start == end {
			return rects;
		}
		for line in &self.lines {
			if line.byte_range.end < start || line.byte_range.start > end {
				continue;
			}
			let block = self.line_block_extent(line);
			let items = self.line_items(line);
			if items.is_empty() {
				if line.byte_range.is_empty() && (start..end).contains(&line.byte_range.start) {
					let inline = line.inline_start;
					let thickness = (block.1 - block.0) * EMPTY_LINE_SELECTION_RATIO;
					rects.push(self.logical_rect((inline, inline + thickness), block));
				}
				continue;
			}
			let mut run: Option<Rect> = None;
			for item in &items {
				let selected = item.bytes.start < end && item.bytes.end > start;
				let whole = start <= item.bytes.start && item.bytes.end <= end;
				if !selected || (item.tcy && !whole) {
					rects.extend(run.take());
				}
				if !selected {
					continue;
				}
				if item.tcy && !whole {
					// Part of a tate-chu-yoko unit: its characters' horizontal slices.
					let slices = self.clusters[item.clusters.clone()]
						.iter()
						.filter(|cluster| cluster.byte_range.start < end && cluster.byte_range.end > start)
						.map(|cluster| cluster.bounds)
						.reduce(|a, b| a.union(&b));
					rects.extend(slices);
					continue;
				}
				let rect = self.logical_rect(item.inline, block);
				run = Some(run.map_or(rect, |run| run.union(&rect)));
			}
			rects.extend(run);
		}
		rects
	}

	/// Caret offset after moving from `byte_offset` in `direction`. `text` is the laid out text
	/// (for grapheme and word boundaries); the result is a char boundary in `0..=text.len()`.
	///
	/// Offsets alone cannot tell the two positions of a direction boundary apart, so horizontal
	/// `Left` / `Right` here step to the nearest *offset* whose downstream caret lies in that
	/// direction (which can skip an edge inside mixed-direction lines). Use [`Self::move_caret`]
	/// to visit every visual edge.
	pub fn move_cursor(&self, text: &str, byte_offset: usize, direction: CursorMove) -> usize {
		match direction {
			CursorMove::Left | CursorMove::Right if !self.is_vertical() => {
				let offset = snap_char_boundary(text, byte_offset);
				snap_char_boundary(
					text,
					self.move_visual_offset(text, offset, direction == CursorMove::Right),
				)
			}
			_ => self.move_caret(text, Caret::downstream(byte_offset), direction).offset,
		}
	}

	/// Caret after moving from `caret` in `direction`. `text` is the laid out text (for grapheme
	/// and word boundaries); the result's offset is a char boundary in `0..=text.len()`.
	///
	/// Horizontal `Left` / `Right` visit every item edge of the line in screen order, through
	/// right-to-left runs as well. At a direction boundary two edges share one logical offset
	/// (told apart by [`Caret`] affinity), so a visual step across a BiDi boundary may jump
	/// across the logical run rather than changing the logical offset by one grapheme.
	pub fn move_caret(&self, text: &str, caret: Caret, direction: CursorMove) -> Caret {
		let offset = snap_char_boundary(text, caret.offset);
		let caret = Caret { offset, ..caret };
		let vertical = self.is_vertical();
		let moved = match direction {
			CursorMove::DocStart => Caret::downstream(0),
			CursorMove::DocEnd => Caret::downstream(text.len()),
			CursorMove::PrevGrapheme => Caret::downstream(prev_grapheme_boundary(text, offset)),
			CursorMove::NextGrapheme => Caret::downstream(next_grapheme_boundary(text, offset)),
			CursorMove::PrevWord => Caret::downstream(prev_word_boundary(text, offset)),
			CursorMove::NextWord => Caret::downstream(next_word_boundary(text, offset)),
			CursorMove::LineStart => Caret::downstream(
				self.line_index_at(offset)
					.map_or(0, |index| self.lines[index].byte_range.start),
			),
			CursorMove::LineEnd => Caret::downstream(
				self.line_index_at(offset)
					.map_or(text.len(), |index| self.line_end(index)),
			),
			CursorMove::Left if !vertical => self.move_visual_caret(text, caret, false),
			CursorMove::Right if !vertical => self.move_visual_caret(text, caret, true),
			CursorMove::Up if vertical => Caret::downstream(prev_grapheme_boundary(text, offset)),
			CursorMove::Down if vertical => Caret::downstream(next_grapheme_boundary(text, offset)),
			// Previous line: above (horizontal) / the column to the right (vertical).
			CursorMove::Up | CursorMove::Right => self.move_line(caret, false).unwrap_or(Caret::downstream(0)),
			// Next line: below (horizontal) / the column to the left (vertical).
			CursorMove::Down | CursorMove::Left => self.move_line(caret, true).unwrap_or(Caret::downstream(text.len())),
		};
		Caret {
			offset: snap_char_boundary(text, moved.offset),
			..moved
		}
	}

	/// Horizontal text: the next item edge to the right (`rightward`) or left of `caret` on its
	/// line. Where the edges of two neighbouring items meet, the edge of the item just crossed
	/// wins (so one step crosses exactly one item). Past the line's visual end it moves to the
	/// line that logically follows / precedes in that direction (the paragraph's direction
	/// decides which).
	fn move_visual_caret(&self, text: &str, caret: Caret, rightward: bool) -> Caret {
		let Some(index) = self.line_index_at(caret.offset) else {
			return Caret::downstream(if rightward {
				next_grapheme_boundary(text, caret.offset)
			} else {
				prev_grapheme_boundary(text, caret.offset)
			});
		};
		let line = &self.lines[index];
		let current = self.caret_position(line, caret).inline();
		// A soft-wrapped line's end offset is drawn on the next line.
		let wrapped = !line.is_hard_break_end && index + 1 < self.lines.len();
		let stops: Vec<CaretStop> = self
			.line_items(line)
			.iter()
			.flat_map(|item| {
				let (left, right) = if item.rtl {
					(Caret::upstream(item.bytes.end), Caret::downstream(item.bytes.start))
				} else {
					(Caret::downstream(item.bytes.start), Caret::upstream(item.bytes.end))
				};
				[
					CaretStop {
						inline: item.inline.0,
						caret: left,
						right_edge: false,
					},
					CaretStop {
						inline: item.inline.1,
						caret: right,
						right_edge: true,
					},
				]
			})
			.filter(|stop| !(wrapped && stop.caret.offset == line.byte_range.end))
			.collect();
		let ahead = |stop: &&CaretStop| {
			if rightward {
				stop.inline > current + STOP_EPSILON
			} else {
				stop.inline < current - STOP_EPSILON
			}
		};
		let nearest = stops
			.iter()
			.filter(ahead)
			.map(|stop| stop.inline)
			.reduce(|a, b| if rightward { a.min(b) } else { a.max(b) });
		if let Some(target) = nearest {
			let mut tied = stops.iter().filter(|stop| (stop.inline - target).abs() <= STOP_EPSILON);
			// Rightward: the right edge of the item just crossed (first in visual order);
			// leftward: the left edge of the item just crossed (last in visual order).
			let chosen = if rightward {
				tied.clone().find(|stop| stop.right_edge).or_else(|| tied.next())
			} else {
				tied.clone()
					.rev()
					.find(|stop| !stop.right_edge)
					.or_else(|| tied.next_back())
			};
			if let Some(stop) = chosen {
				return stop.caret;
			}
		}
		// Visual end of the line: continue on the logically next / previous line.
		if rightward != line.is_rtl {
			match self.lines.get(index + 1) {
				Some(next) => Caret::downstream(next.byte_range.start),
				None => caret,
			}
		} else {
			match index.checked_sub(1) {
				Some(previous) => Caret::downstream(self.line_end(previous)),
				None => caret,
			}
		}
	}

	/// Offset-only [`Self::move_visual_caret`] for [`Self::move_cursor`]: the offset whose
	/// downstream caret is nearest to the caret at `offset` on its line, to the right
	/// (`rightward`) or left on screen.
	fn move_visual_offset(&self, text: &str, offset: usize, rightward: bool) -> usize {
		let Some(index) = self.line_index_at(offset) else {
			return if rightward {
				next_grapheme_boundary(text, offset)
			} else {
				prev_grapheme_boundary(text, offset)
			};
		};
		let line = &self.lines[index];
		let current = self.caret_position(line, Caret::downstream(offset)).inline();
		// A soft-wrapped line's end offset is drawn on the next line.
		let wrapped = !line.is_hard_break_end && index + 1 < self.lines.len();
		let mut candidates: Vec<usize> = self
			.line_items(line)
			.iter()
			.flat_map(|item| [item.bytes.start, item.bytes.end])
			.chain([line.byte_range.start, line.byte_range.end])
			.filter(|candidate| *candidate != offset && !(wrapped && *candidate == line.byte_range.end))
			.collect();
		candidates.sort_unstable();
		candidates.dedup();
		let nearest = candidates
			.into_iter()
			.map(|candidate| {
				let inline = self.caret_position(line, Caret::downstream(candidate)).inline();
				(candidate, inline)
			})
			.filter(|(_, inline)| {
				if rightward {
					*inline > current + EPSILON
				} else {
					*inline < current - EPSILON
				}
			})
			.min_by(|a, b| (a.1 - current).abs().total_cmp(&(b.1 - current).abs()));
		if let Some((candidate, _)) = nearest {
			return candidate;
		}
		// Visual end of the line: continue on the logically next / previous line.
		if rightward != line.is_rtl {
			match self.lines.get(index + 1) {
				Some(next) => next.byte_range.start,
				None => offset,
			}
		} else {
			match index.checked_sub(1) {
				Some(previous) => self.line_end(previous),
				None => offset,
			}
		}
	}

	fn is_vertical(&self) -> bool {
		self.writing_mode.is_vertical()
	}

	/// Coordinate along the line stacking axis: y (horizontal) or x (vertical).
	fn block_coordinate(&self, point: [f32; 2]) -> f32 {
		if self.is_vertical() { point[0] } else { point[1] }
	}

	/// Coordinate along the lines: x (horizontal) or y (vertical).
	fn inline_coordinate(&self, point: [f32; 2]) -> f32 {
		if self.is_vertical() { point[1] } else { point[0] }
	}

	/// Physical rect from inline and block-axis extents.
	fn logical_rect(&self, inline: (f32, f32), block: (f32, f32)) -> Rect {
		if self.is_vertical() {
			Rect::new(block.0, inline.0, block.1, inline.1)
		} else {
			Rect::new(inline.0, block.0, inline.1, block.1)
		}
	}

	/// `(low, high)` extent of the line box across the line (y horizontally, x vertically),
	/// with a font-size fallback for degenerate boxes.
	fn line_block_extent(&self, line: &LaidOutLine) -> (f32, f32) {
		let bounds = &line.bounds;
		let (low, high) = if self.is_vertical() {
			(bounds.min_x, bounds.max_x)
		} else {
			(bounds.min_y, bounds.max_y)
		};
		if low.is_finite() && high.is_finite() && high > low {
			(low, high)
		} else if self.is_vertical() {
			let axis = -line.baseline_or_center;
			(axis - DEFAULT_FONT_SIZE * 0.5, axis + DEFAULT_FONT_SIZE * 0.5)
		} else {
			let baseline = line.baseline_or_center;
			(baseline - DEFAULT_FONT_SIZE * 0.8, baseline + DEFAULT_FONT_SIZE * 0.2)
		}
	}

	/// Line the caret at `byte_offset` is drawn on: the last line starting at or before it.
	fn line_index_at(&self, byte_offset: usize) -> Option<usize> {
		if self.lines.is_empty() {
			return None;
		}
		let index = self.lines.partition_point(|line| line.byte_range.start <= byte_offset);
		Some(index.saturating_sub(1))
	}

	/// Line nearest to `block` (inside or closest edge; ties go to the nearer center).
	fn closest_line(&self, block: f32) -> usize {
		let key = |line: &LaidOutLine| {
			let (low, high) = self.line_block_extent(line);
			let gap = if block < low {
				low - block
			} else if block > high {
				block - high
			} else {
				0.0
			};
			(gap, (block - (low + high) * 0.5).abs())
		};
		self.lines
			.iter()
			.enumerate()
			.min_by(|(_, a), (_, b)| {
				let (a, b) = (key(a), key(b));
				a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
			})
			.map_or(0, |(index, _)| index)
	}

	/// Graphemes and tate-chu-yoko units of `line`, in visual order.
	fn line_items(&self, line: &LaidOutLine) -> Vec<Item> {
		let range = line.cluster_range.start.min(self.clusters.len())..line.cluster_range.end.min(self.clusters.len());
		let mut items = Vec::new();
		let mut index = range.start;
		while index < range.end {
			let first = &self.clusters[index];
			let tcy = first.is_tate_chu_yoko();
			let mut end = index + 1;
			while end < range.end {
				let next = &self.clusters[end];
				let same = if tcy {
					next.is_tate_chu_yoko() && (next.inline_pos - first.inline_pos).abs() <= EPSILON
				} else {
					!next.is_tate_chu_yoko() && next.grapheme_index == first.grapheme_index
				};
				if !same {
					break;
				}
				end += 1;
			}
			let group = &self.clusters[index..end];
			let bytes = group.iter().map(|cluster| cluster.byte_range.start).min().unwrap_or(0)
				..group.iter().map(|cluster| cluster.byte_range.end).max().unwrap_or(0);
			let inline = group
				.iter()
				.map(|cluster| self.cluster_inline_extent(line, cluster))
				.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
				.unwrap_or((line.inline_start, line.inline_start));
			items.push(Item {
				clusters: index..end,
				bytes,
				inline,
				rtl: first.is_rtl,
				tcy,
			});
			index = end;
		}
		items
	}

	/// `(low, high)` inline extent of a cluster: its advance (tracking and kerning after it
	/// included), or the slot of a tate-chu-yoko cluster.
	fn cluster_inline_extent(&self, line: &LaidOutLine, cluster: &LaidOutCluster) -> (f32, f32) {
		if cluster.is_tate_chu_yoko() {
			let bounds = &cluster.bounds;
			return (bounds.min_y.min(bounds.max_y), bounds.min_y.max(bounds.max_y));
		}
		let start = line.inline_start + cluster.inline_pos;
		let end = start + cluster.inline_advance;
		(start.min(end), start.max(end))
	}

	/// Caret on line `line_index` closest to `point`.
	fn hit_line_caret(&self, line_index: usize, point: [f32; 2]) -> Caret {
		let line = &self.lines[line_index];
		let items = self.line_items(line);
		let inline = self.inline_coordinate(point);
		let item = items.iter().find(|item| item.distance(inline) == 0.0).or_else(|| {
			items
				.iter()
				.min_by(|a, b| a.distance(inline).total_cmp(&b.distance(inline)))
		});
		let Some(item) = item else {
			return Caret::downstream(line.byte_range.start);
		};
		let caret = if item.tcy {
			self.hit_tate_chu_yoko(item, point)
		} else {
			let before_middle = inline < (item.inline.0 + item.inline.1) * 0.5;
			if before_middle != item.rtl {
				Caret::downstream(item.bytes.start)
			} else {
				Caret::upstream(item.bytes.end)
			}
		};
		if caret.offset == line.byte_range.end && !line.is_hard_break_end && line_index + 1 < self.lines.len() {
			// That offset is drawn on the next line: stay before this line's last grapheme.
			return Caret::downstream(self.line_end(line_index));
		}
		caret
	}

	/// Hit inside a tate-chu-yoko unit: its edges near the slot ends, else between its
	/// characters by x.
	fn hit_tate_chu_yoko(&self, item: &Item, point: [f32; 2]) -> Caret {
		let (low, high) = item.inline;
		let band = (high - low) * TCY_EDGE_BAND;
		let inline = point[1];
		if inline <= low + band {
			return Caret::downstream(item.bytes.start);
		}
		if inline >= high - band {
			return Caret::upstream(item.bytes.end);
		}
		let x = point[0];
		let distance = |cluster: &LaidOutCluster| {
			if x < cluster.bounds.min_x {
				cluster.bounds.min_x - x
			} else if x > cluster.bounds.max_x {
				x - cluster.bounds.max_x
			} else {
				0.0
			}
		};
		let clusters = &self.clusters[item.clusters.clone()];
		let cluster = clusters
			.iter()
			.find(|cluster| distance(cluster) == 0.0)
			.or_else(|| clusters.iter().min_by(|a, b| distance(a).total_cmp(&distance(b))));
		match cluster {
			Some(cluster) if x < cluster.bounds.center()[0] => Caret::downstream(cluster.byte_range.start),
			Some(cluster) => Caret::upstream(cluster.byte_range.end),
			None => Caret::downstream(item.bytes.start),
		}
	}

	/// Where `caret` sits on `line`. Downstream prefers the item starting at the offset, upstream
	/// the item ending there; an offset inside an item is interpolated either way.
	fn caret_position(&self, line: &LaidOutLine, caret: Caret) -> CaretPosition {
		let offset = caret.offset;
		let items = self.line_items(line);
		let starting = || {
			items
				.iter()
				.find(|item| item.bytes.start == offset)
				.map(|item| CaretPosition::Inline(item.leading()))
		};
		let ending = || {
			items
				.iter()
				.find(|item| item.bytes.end == offset)
				.map(|item| CaretPosition::Inline(item.trailing()))
		};
		let inside = || {
			items
				.iter()
				.find(|item| item.bytes.start < offset && offset < item.bytes.end)
				.map(|item| self.caret_inside(item, offset))
		};
		let found = match caret.affinity {
			CaretAffinity::Downstream => starting().or_else(inside).or_else(ending),
			CaretAffinity::Upstream => ending().or_else(inside).or_else(starting),
		};
		if let Some(position) = found {
			return position;
		}
		let first = items.iter().min_by_key(|item| item.bytes.start);
		let last = items.iter().max_by_key(|item| item.bytes.end);
		match (first, last) {
			(Some(first), _) if offset <= first.bytes.start => CaretPosition::Inline(first.leading()),
			(_, Some(last)) => CaretPosition::Inline(last.trailing()),
			_ => CaretPosition::Inline(line.inline_start),
		}
	}

	/// Caret strictly inside an item: between tate-chu-yoko characters, or interpolated through
	/// a multi-character cluster (ligature).
	fn caret_inside(&self, item: &Item, offset: usize) -> CaretPosition {
		if item.tcy {
			let clusters = &self.clusters[item.clusters.clone()];
			let x = clusters
				.iter()
				.find(|cluster| cluster.byte_range.start == offset)
				.map(|cluster| cluster.bounds.min_x)
				.or_else(|| {
					clusters
						.iter()
						.find(|cluster| cluster.byte_range.end == offset)
						.map(|cluster| cluster.bounds.max_x)
				})
				.or_else(|| {
					clusters
						.iter()
						.find(|cluster| cluster.byte_range.contains(&offset))
						.map(|cluster| {
							let t = fraction(&cluster.byte_range, offset);
							cluster.bounds.min_x + (cluster.bounds.max_x - cluster.bounds.min_x) * t
						})
				});
			if let Some(x) = x {
				return CaretPosition::Cross { x, inline: item.inline };
			}
		}
		let t = fraction(&item.bytes, offset);
		let (low, high) = item.inline;
		CaretPosition::Inline(if item.rtl {
			high - (high - low) * t
		} else {
			low + (high - low) * t
		})
	}

	/// End offset of a visual line for [`CursorMove::LineEnd`]: the line's end, or before the
	/// last grapheme of a soft-wrapped line (its end offset is drawn on the next line).
	fn line_end(&self, line_index: usize) -> usize {
		let line = &self.lines[line_index];
		if line.is_hard_break_end || line_index + 1 >= self.lines.len() {
			return line.byte_range.end;
		}
		self.line_items(line)
			.iter()
			.max_by_key(|item| item.bytes.end)
			.map_or(line.byte_range.start, |item| item.bytes.start)
			.max(line.byte_range.start)
	}

	/// Caret on the previous / next line at the current inline position; `None` past the
	/// first / last line.
	fn move_line(&self, caret: Caret, forward: bool) -> Option<Caret> {
		let current = self.line_index_at(caret.offset)?;
		let target = if forward {
			current.checked_add(1).filter(|index| *index < self.lines.len())?
		} else {
			current.checked_sub(1)?
		};
		let inline = self.caret_position(&self.lines[current], caret).inline();
		let (low, high) = self.line_block_extent(&self.lines[target]);
		let block = (low + high) * 0.5;
		let point = if self.is_vertical() {
			[block, inline]
		} else {
			[inline, block]
		};
		Some(self.hit_line_caret(target, point))
	}
}

/// Position of `offset` inside `range` as `0..=1`.
fn fraction(range: &Range<usize>, offset: usize) -> f32 {
	let length = range.end.saturating_sub(range.start);
	if length == 0 {
		return 0.0;
	}
	(offset.saturating_sub(range.start).min(length)) as f32 / length as f32
}

#[cfg(test)]
mod tests {
	use unicode_segmentation::UnicodeSegmentation;

	use super::*;
	use crate::font_catalog::FontCatalog;
	use crate::layout::layout_text;
	use crate::model::document::TextDocument;
	use crate::model::paragraph::{BlockAlign, BoxMode, OverflowMode, WritingMode};
	use crate::model::rich_text::StyleSpan;
	use crate::model::style::CharacterStylePatch;

	const FAMILY: &str = "👨‍👩‍👧‍👦";

	fn catalog() -> FontCatalog {
		FontCatalog::with_bundled_only()
	}

	fn horizontal(text: &str) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.paragraph.block_alignment = BlockAlign::FirstBaseline;
		document
	}

	fn vertical(text: &str) -> TextDocument {
		let mut document = TextDocument::new(text);
		document.paragraph.writing_mode = WritingMode::VerticalRl;
		document.paragraph.block_alignment = BlockAlign::Start;
		document
	}

	fn area(mut document: TextDocument, width: f32, height: f32) -> TextDocument {
		document.paragraph.box_mode = BoxMode::Area {
			width,
			height,
			overflow: OverflowMode::Visible,
		};
		document
	}

	fn tate_chu_yoko(mut document: TextDocument, range: Range<usize>) -> TextDocument {
		document.spans.push(StyleSpan::new(
			range.start,
			range.end,
			CharacterStylePatch {
				tate_chu_yoko: Some(true),
				..CharacterStylePatch::default()
			},
		));
		document
	}

	fn layout(document: &TextDocument, catalog: &FontCatalog) -> TextLayout {
		layout_text(&document.evaluate(0.0), catalog)
	}

	fn midpoint((p0, p1): ([f32; 2], [f32; 2])) -> [f32; 2] {
		[(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5]
	}

	fn close(a: f32, b: f32) -> bool {
		(a - b).abs() < 1e-3
	}

	fn grapheme_boundaries(text: &str) -> Vec<usize> {
		let mut boundaries: Vec<usize> = text.grapheme_indices(true).map(|(start, _)| start).collect();
		boundaries.push(text.len());
		boundaries
	}

	fn cluster(layout: &TextLayout, start: usize) -> &LaidOutCluster {
		layout
			.clusters
			.iter()
			.find(|cluster| cluster.byte_range.start == start)
			.unwrap()
	}

	#[test]
	fn hit_test_single_line() {
		let catalog = catalog();
		let result = layout(&horizontal("Hello"), &catalog);
		assert_eq!(result.text_len, 5);
		let y = result.lines[0].bounds.center()[1];
		assert_eq!(result.hit_test([-1000.0, y]), 0);
		assert_eq!(result.hit_test([1000.0, y]), 5);
		assert_eq!(result.hit_test([0.0, -1000.0]), 0, "above the line still hits it");
		for cluster in &result.clusters {
			let bounds = cluster.bounds;
			let quarter = bounds.width() * 0.25;
			assert_eq!(result.hit_test([bounds.min_x + quarter, y]), cluster.byte_range.start);
			assert_eq!(result.hit_test([bounds.max_x - quarter, y]), cluster.byte_range.end);
		}
		assert_eq!(result.hit_test([f32::NAN, f32::INFINITY]), result.hit_test([0.0, 0.0]));
	}

	#[test]
	fn hit_test_right_to_left_clusters() {
		let catalog = catalog();
		// "אבג" (bytes 4..10) is a right-to-left run: visually ג ב א.
		let text = "abc אבג";
		let result = layout(&horizontal(text), &catalog);
		let y = result.lines[0].bounds.center()[1];
		for start in [4, 6, 8] {
			let cluster = cluster(&result, start);
			assert!(cluster.is_rtl);
			let bounds = cluster.bounds;
			let quarter = bounds.width() * 0.25;
			assert_eq!(result.hit_test([bounds.max_x - quarter, y]), start, "right half: start");
			assert_eq!(
				result.hit_test([bounds.min_x + quarter, y]),
				start + 2,
				"left half: end"
			);
			// The caret at a character's start is its right edge.
			assert!(close(result.caret_segment(start).0[0], bounds.max_x));
		}
		assert!(!cluster(&result, 0).is_rtl);
	}

	#[test]
	fn hit_test_multiple_lines_and_empty_lines() {
		let catalog = catalog();
		let result = layout(&horizontal("A\n\nB"), &catalog);
		assert_eq!(result.lines.len(), 3);
		let line_y = |index: usize| result.lines[index].bounds.center()[1];
		assert_eq!(result.hit_test([-1000.0, line_y(0)]), 0);
		assert_eq!(result.hit_test([1000.0, line_y(0)]), 1);
		// The empty line only has its start.
		assert_eq!(result.hit_test([-1000.0, line_y(1)]), 2);
		assert_eq!(result.hit_test([1000.0, line_y(1)]), 2);
		assert_eq!(result.hit_test([1000.0, line_y(2)]), 4);
		assert_eq!(result.hit_test([1000.0, 1e6]), 4, "below everything: last line");

		let empty = layout(&horizontal(""), &catalog);
		assert_eq!(empty.text_len, 0);
		for point in [[0.0, 0.0], [-50.0, 300.0], [80.0, -40.0]] {
			assert_eq!(empty.hit_test(point), 0);
		}
	}

	#[test]
	fn hit_test_wrapped_area_text() {
		let catalog = catalog();
		let text = "alpha beta gamma delta";
		let result = layout(&area(horizontal(text), 300.0, 400.0), &catalog);
		assert!(result.lines.len() > 1, "{:?}", result.lines);
		for (index, line) in result.lines.iter().enumerate() {
			let y = line.bounds.center()[1];
			assert_eq!(result.hit_test([-1000.0, y]), line.byte_range.start);
			let far_right = result.hit_test([1000.0, y]);
			if index + 1 < result.lines.len() {
				// The soft-wrap end belongs to the next line: stay before the trailing space.
				assert_eq!(far_right, line.byte_range.end - 1, "line {index}");
				assert_eq!(&text[far_right..line.byte_range.end], " ");
			} else {
				assert_eq!(far_right, text.len());
			}
		}
	}

	#[test]
	fn hit_test_vertical_columns() {
		let catalog = catalog();
		let result = layout(&vertical("ab\ncd"), &catalog);
		assert_eq!(result.lines.len(), 2);
		let (right, left) = (&result.lines[0], &result.lines[1]);
		assert!(
			left.bounds.max_x <= right.bounds.min_x + 1e-3,
			"line 1 is left of line 0"
		);
		let top = right.bounds.min_y - 1000.0;
		let bottom = right.bounds.max_y + 1000.0;
		assert_eq!(result.hit_test([right.bounds.center()[0], top]), 0);
		assert_eq!(result.hit_test([right.bounds.center()[0], bottom]), 2);
		assert_eq!(result.hit_test([left.bounds.center()[0], top]), 3);
		assert_eq!(result.hit_test([left.bounds.center()[0], bottom]), 5);
		assert_eq!(result.hit_test([-1e5, top]), 3, "far left: the last column");
		assert_eq!(result.hit_test([1e5, bottom]), 2, "far right: the first column");
		// Bottom half of a character → its end, top half → its start.
		for start in [0, 1, 3, 4] {
			let bounds = cluster(&result, start).bounds;
			let x = bounds.center()[0];
			let quarter = bounds.height() * 0.25;
			assert_eq!(result.hit_test([x, bounds.max_y - quarter]), start + 1);
			assert_eq!(result.hit_test([x, bounds.min_y + quarter]), start);
		}
	}

	#[test]
	fn hit_test_inside_tate_chu_yoko() {
		let catalog = catalog();
		// "あ" 0..3, "12" 3..5 (tate-chu-yoko), "い" 5..8.
		let result = layout(&tate_chu_yoko(vertical("あ12い"), 3..5), &catalog);
		let (one, two) = (cluster(&result, 3).bounds, cluster(&result, 4).bounds);
		let y = one.center()[1];
		assert_eq!(result.hit_test([one.min_x + one.width() * 0.25, y]), 3);
		assert_eq!(result.hit_test([one.max_x - one.width() * 0.1, y]), 4);
		assert_eq!(result.hit_test([two.max_x - two.width() * 0.1, y]), 5);
		assert_eq!(
			result.hit_test([one.center()[0], one.min_y + 0.5]),
			3,
			"top of the slot"
		);
		assert_eq!(
			result.hit_test([one.center()[0], one.max_y - 0.5]),
			5,
			"bottom of the slot"
		);
	}

	fn assert_round_trip(result: &TextLayout, text: &str) {
		for offset in grapheme_boundaries(text) {
			let segment = result.caret_segment(offset);
			assert_eq!(
				result.hit_test(midpoint(segment)),
				offset,
				"{text:?} at {offset}: {segment:?}"
			);
		}
	}

	#[test]
	fn caret_segments_round_trip_through_hit_test() {
		let catalog = catalog();
		let texts = [
			"Hello world\nab\n\nxyz",
			"",
			"\n",
			"tail\n",
			&format!("a{FAMILY}b\ne\u{301}f"),
			"日本語の\nテキスト",
		];
		for text in texts {
			let horizontal_layout = layout(&horizontal(text), &catalog);
			assert_round_trip(&horizontal_layout, text);
			let vertical_layout = layout(&vertical(text), &catalog);
			assert_round_trip(&vertical_layout, text);
		}
		let wrapped = "alpha beta gamma delta epsilon";
		let horizontal_layout = layout(&area(horizontal(wrapped), 120.0, 400.0), &catalog);
		assert!(horizontal_layout.lines.len() > 2);
		assert_round_trip(&horizontal_layout, wrapped);
		let vertical_layout = layout(&area(vertical(wrapped), 400.0, 120.0), &catalog);
		assert!(vertical_layout.lines.len() > 2);
		assert_round_trip(&vertical_layout, wrapped);

		let tcy_text = "あ12い\nう34";
		let tcy = layout(
			&tate_chu_yoko(tate_chu_yoko(vertical(tcy_text), 3..5), 12..14),
			&catalog,
		);
		assert_round_trip(&tcy, tcy_text);
	}

	#[test]
	fn caret_segments_follow_the_writing_mode() {
		let catalog = catalog();
		let result = layout(&horizontal("ab\ncd"), &catalog);
		for offset in 0..=5 {
			let (p0, p1) = result.caret_segment(offset);
			let line = &result.lines[if offset <= 2 { 0 } else { 1 }];
			assert!(close(p0[0], p1[0]), "vertical bar");
			assert!(close(p0[1], line.bounds.min_y) && close(p1[1], line.bounds.max_y));
		}
		// Line start / end are the line's inline edges.
		let line = &result.lines[0];
		assert!(close(result.caret_segment(0).0[0], line.bounds.min_x));
		assert!(close(result.caret_segment(2).0[0], line.bounds.max_x));
		assert!(close(result.caret_segment(3).0[0], result.lines[1].bounds.min_x));
		assert_eq!(result.caret_segment(99), result.caret_segment(5), "clamped to the text");

		let vertical_layout = layout(&vertical("ab\ncd"), &catalog);
		for offset in 0..=5 {
			let (p0, p1) = vertical_layout.caret_segment(offset);
			let line = &vertical_layout.lines[if offset <= 2 { 0 } else { 1 }];
			assert!(close(p0[1], p1[1]), "horizontal bar");
			assert!(close(p0[0], line.bounds.min_x) && close(p1[0], line.bounds.max_x));
		}
		assert!(close(
			vertical_layout.caret_segment(2).0[1],
			cluster(&vertical_layout, 1).bounds.max_y
		));

		for document in [horizontal(""), vertical("")] {
			let empty = layout(&document, &catalog);
			let (p0, p1) = empty.caret_segment(0);
			assert!((p1[0] - p0[0]).abs() + (p1[1] - p0[1]).abs() > 1.0, "visible caret");
		}

		// Between tate-chu-yoko digits the caret runs along the column.
		let tcy = layout(&tate_chu_yoko(vertical("あ12い"), 3..5), &catalog);
		let (p0, p1) = tcy.caret_segment(4);
		let one = cluster(&tcy, 3).bounds;
		assert!(close(p0[0], p1[0]) && close(p0[0], one.max_x));
		assert!(close(p0[1], one.min_y) && close(p1[1], one.max_y));
		let (p0, p1) = tcy.caret_segment(3);
		assert!(close(p0[1], p1[1]) && close(p0[1], one.min_y));
	}

	#[test]
	fn soft_wrap_offsets_are_drawn_on_the_next_line() {
		let catalog = catalog();
		let result = layout(&area(horizontal("alpha beta gamma"), 80.0, 400.0), &catalog);
		assert!(result.lines.len() > 1);
		let boundary = result.lines[1].byte_range.start;
		assert_eq!(result.lines[0].byte_range.end, boundary);
		let (p0, _) = result.caret_segment(boundary);
		assert!(close(p0[0], result.lines[1].bounds.min_x));
		assert!(close(p0[1], result.lines[1].bounds.min_y));
	}

	#[test]
	fn selection_rects_cover_selected_clusters() {
		let catalog = catalog();
		let result = layout(&horizontal("Hello"), &catalog);
		assert!(result.selection_rects(2..2).is_empty());
		let rects = result.selection_rects(Range { start: 3, end: 1 });
		assert_eq!(rects.len(), 1, "touching clusters merge");
		let line = &result.lines[0];
		let expected = Rect::new(
			cluster(&result, 1).bounds.min_x,
			line.bounds.min_y,
			cluster(&result, 2).bounds.max_x,
			line.bounds.max_y,
		);
		assert_eq!(rects[0], expected);
		let all = result.selection_rects(0..usize::MAX);
		assert_eq!(all, vec![line.bounds]);

		// Multi-line with an empty line in the middle.
		let result = layout(&horizontal("ab\n\ncd"), &catalog);
		let rects = result.selection_rects(1..5);
		assert_eq!(rects.len(), 3, "{rects:?}");
		let (first, empty, last) = (&result.lines[0], &result.lines[1], &result.lines[2]);
		assert!(close(rects[0].min_x, cluster(&result, 1).bounds.min_x));
		assert!(close(rects[0].max_x, first.bounds.max_x));
		assert!(close(rects[1].min_x, empty.inline_start));
		assert!(close(
			rects[1].width(),
			empty.bounds.height() * EMPTY_LINE_SELECTION_RATIO
		));
		assert!(close(rects[1].min_y, empty.bounds.min_y) && close(rects[1].max_y, empty.bounds.max_y));
		assert_eq!(
			rects[2],
			Rect::new(
				last.bounds.min_x,
				last.bounds.min_y,
				cluster(&result, 4).bounds.max_x,
				last.bounds.max_y
			)
		);
		// Selecting only the newline before the empty line does not highlight it.
		assert_eq!(result.selection_rects(2..3).len(), 0);
		assert_eq!(result.selection_rects(3..4).len(), 1);
	}

	#[test]
	fn vertical_selection_rects() {
		let catalog = catalog();
		let result = layout(&vertical("abc\ndef"), &catalog);
		let rects = result.selection_rects(1..6);
		assert_eq!(rects.len(), 2);
		let (right, left) = (&result.lines[0], &result.lines[1]);
		assert_eq!(
			rects[0],
			Rect::new(
				right.bounds.min_x,
				cluster(&result, 1).bounds.min_y,
				right.bounds.max_x,
				right.bounds.max_y
			)
		);
		assert_eq!(
			rects[1],
			Rect::new(
				left.bounds.min_x,
				left.bounds.min_y,
				left.bounds.max_x,
				cluster(&result, 5).bounds.max_y
			)
		);

		// Part of a tate-chu-yoko unit: only that digit's slice; the whole unit merges with
		// its neighbours.
		let tcy = layout(&tate_chu_yoko(vertical("あ12い"), 3..5), &catalog);
		assert_eq!(tcy.selection_rects(3..4), vec![cluster(&tcy, 3).bounds]);
		assert_eq!(tcy.selection_rects(4..8).len(), 2);
		let whole = tcy.selection_rects(0..8);
		assert_eq!(whole.len(), 1);
		for cluster in &tcy.clusters {
			let bounds = cluster.bounds;
			assert!(whole[0].contains([bounds.min_x, bounds.min_y]) && whole[0].contains([bounds.max_x, bounds.max_y]));
		}
	}

	#[test]
	fn horizontal_cursor_movement() {
		let catalog = catalog();
		let text = "abc def\nabc def";
		let result = layout(&horizontal(text), &catalog);
		let step = |offset, direction| result.move_cursor(text, offset, direction);
		assert_eq!(step(0, CursorMove::Right), 1);
		assert_eq!(step(1, CursorMove::Left), 0);
		assert_eq!(step(0, CursorMove::Left), 0);
		assert_eq!(step(2, CursorMove::Down), 10);
		assert_eq!(step(10, CursorMove::Up), 2);
		assert_eq!(step(7, CursorMove::Down), 15);
		assert_eq!(step(2, CursorMove::Up), 0, "first line: document start");
		assert_eq!(step(10, CursorMove::Down), text.len(), "last line: document end");
		assert_eq!(step(5, CursorMove::LineStart), 0);
		assert_eq!(step(5, CursorMove::LineEnd), 7);
		assert_eq!(step(9, CursorMove::LineStart), 8);
		assert_eq!(step(9, CursorMove::LineEnd), 15);
		assert_eq!(step(5, CursorMove::PrevWord), 4);
		assert_eq!(step(4, CursorMove::PrevWord), 0);
		assert_eq!(step(0, CursorMove::NextWord), 3);
		assert_eq!(step(3, CursorMove::NextWord), 7);
		assert_eq!(step(7, CursorMove::NextWord), 11);
		assert_eq!(step(6, CursorMove::DocStart), 0);
		assert_eq!(step(6, CursorMove::DocEnd), text.len());
		assert_eq!(step(7, CursorMove::NextGrapheme), 8);
		assert_eq!(step(8, CursorMove::PrevGrapheme), 7);

		let emoji = format!("a{FAMILY}b");
		let result = layout(&horizontal(&emoji), &catalog);
		assert_eq!(result.move_cursor(&emoji, 1, CursorMove::Right), 1 + FAMILY.len());
		assert_eq!(result.move_cursor(&emoji, 1 + FAMILY.len(), CursorMove::Left), 1);
		assert_eq!(result.move_cursor(&emoji, 4, CursorMove::Right), 1 + FAMILY.len());
	}

	#[test]
	fn left_and_right_move_visually_through_right_to_left_text() {
		let catalog = catalog();
		// "שלום" bytes 0..8, right to left: the caret at 0 is the right edge.
		let text = "שלום";
		let result = layout(&horizontal(text), &catalog);
		assert!(result.lines[0].is_rtl);
		let step = |offset, direction| result.move_cursor(text, offset, direction);
		let x = |offset| result.caret_segment(offset).0[0];
		assert_eq!(step(0, CursorMove::Left), 2, "left of the first letter is after it");
		assert_eq!(step(2, CursorMove::Right), 0);
		assert_eq!(step(0, CursorMove::Right), 0, "already at the right edge");
		assert_eq!(step(8, CursorMove::Left), 8, "already at the left edge");
		let mut offset = 0;
		let mut previous = x(0);
		while offset < text.len() {
			offset = step(offset, CursorMove::Left);
			assert!(x(offset) < previous, "every Left step moves left");
			previous = x(offset);
		}
		// Logical steps stay logical.
		assert_eq!(step(0, CursorMove::NextGrapheme), 2);
		assert_eq!(step(4, CursorMove::PrevGrapheme), 2);

		// Mixed: "abc " then a right-to-left run (bytes 4..10), visually "abc גבא".
		let text = "abc אבג";
		let result = layout(&horizontal(text), &catalog);
		assert!(!result.lines[0].is_rtl);
		let step = |offset, direction| result.move_cursor(text, offset, direction);
		let x = |offset| result.caret_segment(offset).0[0];
		let mut offset = 0;
		let mut visited = vec![0];
		loop {
			let next = step(offset, CursorMove::Right);
			if next == offset {
				break;
			}
			assert!(x(next) > x(offset), "{offset} → {next} moves right");
			visited.push(next);
			offset = next;
		}
		// Through the right-to-left run against its logical order, ending at its logical start.
		assert_eq!(visited.last(), Some(&4), "{visited:?}");
		assert!(visited.contains(&8) && visited.contains(&6), "{visited:?}");
		// And back left the same way.
		let mut back = vec![offset];
		loop {
			let next = step(offset, CursorMove::Left);
			if next == offset {
				break;
			}
			back.push(next);
			offset = next;
		}
		assert_eq!(back.last(), Some(&0), "{back:?}");

		// Lines: Right past a left-to-right line's end continues on the next line.
		let text = "ab\ncd";
		let result = layout(&horizontal(text), &catalog);
		assert_eq!(result.move_cursor(text, 2, CursorMove::Right), 3);
		assert_eq!(result.move_cursor(text, 3, CursorMove::Left), 2);
		// A right-to-left line ends on the left: Left continues on the next line.
		let text = "אב\nגד";
		let result = layout(&horizontal(text), &catalog);
		assert_eq!(result.move_cursor(text, 4, CursorMove::Left), 5);
		assert_eq!(result.move_cursor(text, 5, CursorMove::Right), 4);
	}

	#[test]
	fn wrapped_line_end_stays_on_its_line() {
		let catalog = catalog();
		let text = "alpha beta gamma";
		let result = layout(&area(horizontal(text), 80.0, 400.0), &catalog);
		assert!(result.lines.len() > 1);
		let first = &result.lines[0];
		let end = result.move_cursor(text, 0, CursorMove::LineEnd);
		assert_eq!(end, first.byte_range.end - 1);
		assert_eq!(result.move_cursor(text, end, CursorMove::LineStart), 0);
		let last = result.lines.len() - 1;
		let tail = result.lines[last].byte_range.start;
		assert_eq!(result.move_cursor(text, tail, CursorMove::LineEnd), text.len());
	}

	#[test]
	fn vertical_cursor_movement() {
		let catalog = catalog();
		let text = "abc def\nabc def";
		let result = layout(&vertical(text), &catalog);
		let step = |offset, direction| result.move_cursor(text, offset, direction);
		// Along the column.
		assert_eq!(step(0, CursorMove::Down), 1);
		assert_eq!(step(1, CursorMove::Up), 0);
		// Left = next column (line 1), right = previous column (line 0).
		assert_eq!(step(2, CursorMove::Left), 10);
		assert_eq!(step(10, CursorMove::Right), 2);
		assert_eq!(step(2, CursorMove::Right), 0, "rightmost column: document start");
		assert_eq!(step(10, CursorMove::Left), text.len(), "leftmost column: document end");
		assert_eq!(step(5, CursorMove::LineStart), 0);
		assert_eq!(step(5, CursorMove::LineEnd), 7);
		assert_eq!(step(12, CursorMove::LineStart), 8);
		assert_eq!(step(12, CursorMove::LineEnd), 15);
		assert_eq!(step(5, CursorMove::PrevWord), 4);
		assert_eq!(step(4, CursorMove::NextWord), 7);
		assert_eq!(step(7, CursorMove::NextWord), 11);

		// Column moves keep the position along the column through tate-chu-yoko units.
		let tcy_text = "あ12い\nうえお";
		let tcy = layout(&tate_chu_yoko(vertical(tcy_text), 3..5), &catalog);
		assert_eq!(tcy.move_cursor(tcy_text, 0, CursorMove::Left), 9);
		assert_eq!(tcy.move_cursor(tcy_text, 15, CursorMove::Right), 5);
		assert_eq!(tcy.move_cursor(tcy_text, 3, CursorMove::Down), 4);
	}

	/// Every distinct item edge of `line`, left to right.
	fn visual_edges(result: &TextLayout, line: usize) -> Vec<f32> {
		let mut edges: Vec<f32> = result
			.line_items(&result.lines[line])
			.iter()
			.flat_map(|item| [item.inline.0, item.inline.1])
			.collect();
		edges.sort_by(f32::total_cmp);
		edges.dedup_by(|a, b| (*a - *b).abs() <= STOP_EPSILON);
		edges
	}

	#[test]
	fn move_caret_visits_every_edge_of_mixed_direction_lines() {
		let catalog = catalog();
		let text = "abc אבג def";
		let result = layout(&horizontal(text), &catalog);
		assert_eq!(result.lines.len(), 1);
		assert!(!result.lines[0].is_rtl);
		let edges = visual_edges(&result, 0);
		assert_eq!(edges.len(), 12, "11 graphemes, 12 edges: {edges:?}");
		let x = |caret: Caret| result.caret_segment_for(caret).0[0];

		// Right from the start: every edge once, strictly left to right.
		let mut caret = Caret::downstream(0);
		let mut xs = vec![x(caret)];
		let mut carets = vec![caret];
		loop {
			let next = result.move_caret(text, caret, CursorMove::Right);
			if next == caret {
				break;
			}
			assert!(x(next) > x(caret) + STOP_EPSILON, "{caret:?} → {next:?}");
			xs.push(x(next));
			carets.push(next);
			caret = next;
		}
		assert_eq!(xs.len(), edges.len(), "{carets:?}");
		for (visited, edge) in xs.iter().zip(&edges) {
			assert!(close(*visited, *edge), "{xs:?} vs {edges:?}");
		}
		// Each step crosses exactly one grapheme: the run "ג ב א" is entered at ג's left edge.
		assert_eq!(carets[4], Caret::upstream(4));
		assert_eq!(carets[5], Caret::downstream(8));
		assert_eq!(carets[7], Caret::downstream(4));
		assert_eq!(caret, Caret::upstream(text.len()));

		// Left from the end: the same edges in reverse.
		let mut caret = result.move_caret(text, Caret::downstream(5), CursorMove::DocEnd);
		let mut back = vec![x(caret)];
		loop {
			let next = result.move_caret(text, caret, CursorMove::Left);
			if next == caret {
				break;
			}
			assert!(x(next) < x(caret) - STOP_EPSILON, "{caret:?} → {next:?}");
			back.push(x(next));
			caret = next;
		}
		assert_eq!(back.len(), edges.len());
		for (visited, edge) in back.iter().zip(edges.iter().rev()) {
			assert!(close(*visited, *edge), "{back:?} vs {edges:?}");
		}
		assert_eq!(caret, Caret::downstream(0));
	}

	#[test]
	fn clicked_direction_boundary_keeps_its_position() {
		let catalog = catalog();
		let text = "abc אבג def";
		let result = layout(&horizontal(text), &catalog);
		let y = result.lines[0].bounds.center()[1];
		let items = result.line_items(&result.lines[0]);
		// ג (bytes 8..10) is the visually first letter of the run, right after the space.
		let gimel = items.iter().find(|item| item.bytes == (8..10)).unwrap();
		let space = items.iter().find(|item| item.bytes == (3..4)).unwrap();
		assert!(gimel.rtl && close(space.inline.1, gimel.inline.0));
		let edge = gimel.inline.0;
		let width = gimel.inline.1 - gimel.inline.0;

		// The left half of ג and the right half of the space both hit that edge, and the caret
		// is drawn there, not at the run's far (logical start) side.
		for clicked in [edge + width * 0.2, edge - (space.inline.1 - space.inline.0) * 0.2] {
			let caret = result.hit_test_caret([clicked, y]);
			let drawn = result.caret_segment_for(caret).0[0];
			assert!(close(drawn, edge), "{clicked}: {caret:?} drawn at {drawn}, edge {edge}");
		}
		assert_eq!(result.hit_test_caret([edge + width * 0.2, y]), Caret::upstream(10));
		assert_eq!(result.hit_test_caret([edge - 0.5, y]), Caret::upstream(4));
		// Downstream rendering of those offsets is the run's right side / the second space.
		assert!(result.caret_segment(4).0[0] > edge + width * 2.0);
		// Up / Down keep the clicked position (single line: document ends).
		assert_eq!(
			result.move_caret(text, Caret::upstream(10), CursorMove::Down),
			Caret::downstream(text.len())
		);
	}

	#[test]
	fn caret_affinity_on_wrapped_and_vertical_text() {
		let catalog = catalog();
		let text = "alpha beta gamma";
		let result = layout(&area(horizontal(text), 80.0, 400.0), &catalog);
		assert!(result.lines.len() > 1);
		let first = &result.lines[0];
		// Clicking past the end of a soft-wrapped line stays on it.
		let y = first.bounds.center()[1];
		let caret = result.hit_test_caret([1000.0, y]);
		assert_eq!(caret, Caret::downstream(first.byte_range.end - 1));
		// Right at a wrapped line's visual end continues at the next line's start.
		let end = result.move_caret(text, Caret::downstream(0), CursorMove::LineEnd);
		let mut caret = end;
		caret = result.move_caret(text, caret, CursorMove::Right);
		assert!(caret.offset > end.offset);
		let next = result.move_caret(text, caret, CursorMove::Right);
		assert_ne!(next.offset, first.byte_range.end, "{next:?}");

		// Vertical text keeps offset semantics.
		let text = "abc def\nabc def";
		let result = layout(&vertical(text), &catalog);
		assert_eq!(
			result.move_caret(text, Caret::downstream(0), CursorMove::Down),
			Caret::downstream(1)
		);
		assert_eq!(
			result.move_caret(text, Caret::downstream(2), CursorMove::Left).offset,
			10
		);
	}
}
