//! Paint description of a laid out text: which clusters are drawn together, and what each group
//! gets on top of its paint (effects, transform, opacity, blend). The renderer rasterizes every
//! [`PaintNode`]'s coverage, tints it with the text's paint, runs the node's effects and
//! composites the nodes in order; nothing here touches pixels.
//!
//! The three layers of a text (see `docs/architecture/text-rendering.md`):
//!
//! * **Coverage** ([`TextCoverage`]): which pixels are inside the letter shapes of the node's
//!   clusters — glyph outlines (with faux bold), stroke expansions, decoration lines and,
//!   optionally, the background boxes.
//! * **Paint**: the colors put on that coverage — the [`TextAppearance`] fill / strokes /
//!   background of the [`EvaluatedText`] with its per-span overrides and animator blends. Fill
//!   and stroke are paint, never effects.
//! * **Effects** ([`PaintNode::effects`]): what happens to the painted node afterwards (blur,
//!   glow, drop shadow, color changes…), as plain surface processing that knows nothing about
//!   glyphs or spans.
//!
//! [`TextAppearance`]: crate::TextAppearance

use nade_core::{Affine, BlendMode};
use nade_effect_model::EvaluatedEffect;

use crate::layout::TextLayout;
use crate::model::document::EvaluatedText;

/// The clusters ([`TextLayout::clusters`] indices) a node covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClusterSelection {
	All,
	/// Sorted, without duplicates.
	Only(Vec<usize>),
}

impl ClusterSelection {
	pub fn contains(&self, cluster: usize) -> bool {
		match self {
			Self::All => true,
			Self::Only(clusters) => clusters.binary_search(&cluster).is_ok(),
		}
	}
}

/// Coverage of a [`PaintNode`]: the glyph runs (fill), expanded outlines (strokes) and lines
/// (underline / strikethrough) of `clusters`, plus the background boxes when `background`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextCoverage {
	pub clusters: ClusterSelection,
	/// Background boxes belong to the whole text, so exactly one node of a list draws them.
	pub background: bool,
}

impl TextCoverage {
	/// Every cluster and the background: the whole text layer.
	pub const fn all() -> Self {
		Self {
			clusters: ClusterSelection::All,
			background: true,
		}
	}
}

/// One drawable of a text: a coverage painted with the text's appearance, then run through its
/// own effect stack and composited onto the text's group.
#[derive(Debug, Clone, PartialEq)]
pub struct PaintNode {
	pub coverage: TextCoverage,
	/// Enabled effects evaluated at the text's time, applied in order to the painted node.
	pub effects: Vec<EvaluatedEffect>,
	/// Node space → layer space (layer px), applied before the layer matrix.
	pub transform: Affine,
	pub opacity: f32,
	/// How the node composites onto the nodes before it.
	pub blend: BlendMode,
}

impl PaintNode {
	/// A plain node of `coverage`: no effects, no transform, opaque, normal blend.
	pub fn new(coverage: TextCoverage) -> Self {
		Self {
			coverage,
			effects: Vec::new(),
			transform: Affine::IDENTITY,
			opacity: 1.0,
			blend: BlendMode::Normal,
		}
	}

	/// Whether the node draws exactly like the plain text layer of its coverage (nothing to do
	/// after painting it).
	pub fn is_plain(&self) -> bool {
		self.effects.is_empty()
			&& self.transform == Affine::IDENTITY
			&& self.opacity == 1.0
			&& self.blend == BlendMode::Normal
	}
}

/// The [`PaintNode`]s of a text, in compositing order (first is bottom).
#[derive(Debug, Clone, PartialEq)]
pub struct TextPaintList {
	pub nodes: Vec<PaintNode>,
}

impl TextPaintList {
	/// The paint list of `evaluated` laid out as `layout`.
	///
	/// Every cluster and the background go into one plain node, which renders exactly like the
	/// whole text layer.
	pub fn new(_layout: &TextLayout, _evaluated: &EvaluatedText) -> Self {
		Self {
			nodes: vec![PaintNode::new(TextCoverage::all())],
		}
	}

	/// The whole text in one plain node.
	pub fn is_single_plain(&self) -> bool {
		matches!(self.nodes.as_slice(), [node] if node.is_plain() && node.coverage == TextCoverage::all())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::font_catalog::FontCatalog;
	use crate::layout::layout_text;
	use crate::model::document::TextDocument;

	#[test]
	fn plain_text_is_one_plain_node() {
		let evaluated = TextDocument::new("Hello").evaluate(0.0);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		let list = TextPaintList::new(&layout, &evaluated);
		assert!(list.is_single_plain());
	}

	#[test]
	fn selections_contain_their_clusters() {
		let only = ClusterSelection::Only(vec![1, 4]);
		assert!(only.contains(4) && !only.contains(2));
		assert!(ClusterSelection::All.contains(usize::MAX));
	}
}
