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
use nade_effect_model::{EffectStack, EvaluatedEffect};

use crate::layout::TextLayout;
use crate::model::document::EvaluatedText;
use crate::model::rich_text::style_boundaries;
use crate::model::style::{CharacterStyle, TextEffectScope};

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
	/// Clusters are grouped by the effect stack of their style ([`CharacterStyle::effects`]),
	/// evaluated at the text's time:
	///
	/// * clusters without enabled effects, plus the background boxes, form the first (bottom)
	///   plain node — for a text without effects, the whole text layer;
	/// * [`TextEffectScope::Span`] clusters with equal stacks are batched into one node, however
	///   far apart they are;
	/// * [`TextEffectScope::Glyph`] clusters get one node each.
	///
	/// Effect nodes follow in the order of their first cluster.
	///
	/// [`CharacterStyle::effects`]: crate::CharacterStyle::effects
	pub fn new(layout: &TextLayout, evaluated: &EvaluatedText) -> Self {
		let plain = || PaintNode::new(TextCoverage::all());
		let has_effects = evaluated.default_style.effects.has_enabled()
			|| evaluated
				.spans
				.iter()
				.any(|span| span.style.effects.as_ref().is_some_and(EffectStack::has_enabled));
		if !has_effects {
			return Self { nodes: vec![plain()] };
		}

		// Effective effects of every style segment, looked up per cluster.
		let boundaries = style_boundaries(&evaluated.text, &evaluated.spans);
		let segments: Vec<(usize, CharacterStyle)> = boundaries
			.windows(2)
			.filter(|pair| pair[0] < pair[1])
			.map(|pair| (pair[1], evaluated.style_at(pair[0])))
			.collect();
		let style_of = |byte: usize| {
			let index = segments.partition_point(|(end, _)| *end <= byte);
			segments.get(index).map(|(_, style)| style)
		};

		let mut unaffected = Vec::new();
		// (stack, clusters) of the span scoped stacks, in order of their first cluster.
		let mut spans: Vec<(&EffectStack, Vec<usize>)> = Vec::new();
		let mut nodes_after: Vec<(usize, PaintNode)> = Vec::new();
		for (index, cluster) in layout.clusters.iter().enumerate() {
			let Some(style) = style_of(cluster.byte_range.start).filter(|style| style.effects.has_enabled()) else {
				unaffected.push(index);
				continue;
			};
			match style.effect_scope {
				TextEffectScope::Span => match spans.iter_mut().find(|(stack, _)| **stack == style.effects) {
					Some((_, clusters)) => clusters.push(index),
					None => spans.push((&style.effects, vec![index])),
				},
				TextEffectScope::Glyph => {
					nodes_after.push((index, effect_node(&style.effects, vec![index], evaluated)))
				}
			}
		}
		nodes_after.extend(
			spans
				.into_iter()
				.map(|(stack, clusters)| (clusters[0], effect_node(stack, clusters, evaluated))),
		);
		nodes_after.sort_by_key(|(first, _)| *first);

		let mut nodes = Vec::with_capacity(nodes_after.len() + 1);
		nodes.push(PaintNode::new(TextCoverage {
			clusters: ClusterSelection::Only(unaffected),
			background: true,
		}));
		nodes.extend(nodes_after.into_iter().map(|(_, node)| node));
		Self { nodes }
	}

	/// The whole text in one plain node.
	pub fn is_single_plain(&self) -> bool {
		matches!(self.nodes.as_slice(), [node] if node.is_plain() && node.coverage == TextCoverage::all())
	}
}

/// A node of `clusters` (sorted) running `stack` at the text's time.
fn effect_node(stack: &EffectStack, clusters: Vec<usize>, evaluated: &EvaluatedText) -> PaintNode {
	PaintNode {
		effects: stack.evaluate(evaluated.time),
		..PaintNode::new(TextCoverage {
			clusters: ClusterSelection::Only(clusters),
			background: false,
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::font_catalog::FontCatalog;
	use crate::layout::layout_text;
	use crate::model::document::TextDocument;
	use crate::model::rich_text::StyleSpan;
	use crate::model::style::CharacterStylePatch;
	use nade_effect_model::EffectKind;

	#[test]
	fn plain_text_is_one_plain_node() {
		let evaluated = TextDocument::new("Hello").evaluate(0.0);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		let list = TextPaintList::new(&layout, &evaluated);
		assert!(list.is_single_plain());
	}

	fn effected(text: &str, spans: &[(std::ops::Range<usize>, EffectKind, TextEffectScope)]) -> TextPaintList {
		let mut document = TextDocument::new(text);
		for (range, kind, scope) in spans {
			let mut effects = EffectStack::new();
			effects.add(*kind);
			document.spans.push(StyleSpan::new(
				range.start,
				range.end,
				CharacterStylePatch {
					effects: Some(effects),
					effect_scope: Some(*scope),
					..CharacterStylePatch::default()
				},
			));
		}
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		TextPaintList::new(&layout, &evaluated)
	}

	fn clusters(node: &PaintNode) -> Vec<usize> {
		match &node.coverage.clusters {
			ClusterSelection::All => panic!("expected a selection"),
			ClusterSelection::Only(clusters) => clusters.clone(),
		}
	}

	#[test]
	fn span_effects_batch_equal_stacks_into_one_node() {
		let list = effected(
			"abcdef",
			&[
				(1..2, EffectKind::Glow, TextEffectScope::Span),
				(4..6, EffectKind::Glow, TextEffectScope::Span),
				(2..3, EffectKind::Invert, TextEffectScope::Span),
			],
		);
		assert_eq!(list.nodes.len(), 3);
		assert!(list.nodes[0].coverage.background && list.nodes[0].is_plain());
		assert_eq!(clusters(&list.nodes[0]), [0, 3]);
		assert_eq!(clusters(&list.nodes[1]), [1, 4, 5]);
		assert_eq!(list.nodes[1].effects[0].kind, EffectKind::Glow);
		assert_eq!(clusters(&list.nodes[2]), [2]);
		assert!(!list.nodes[2].coverage.background);
		assert!(!list.is_single_plain());
	}

	#[test]
	fn glyph_effects_split_per_cluster() {
		let list = effected("abcd", &[(1..4, EffectKind::GaussianBlur, TextEffectScope::Glyph)]);
		let split: Vec<Vec<usize>> = list.nodes.iter().map(clusters).collect();
		assert_eq!(split, [vec![0], vec![1], vec![2], vec![3]]);
		assert!(list.nodes[1..].iter().all(|node| node.effects.len() == 1));
	}

	#[test]
	fn disabled_effects_keep_the_fast_path() {
		let mut document = TextDocument::new("abc");
		let id = document.default_style.effects.add(EffectKind::Glow);
		document.default_style.effects.get_mut(id).unwrap().enabled = false;
		let evaluated = document.evaluate(0.0);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		assert!(TextPaintList::new(&layout, &evaluated).is_single_plain());
	}

	#[test]
	fn selections_contain_their_clusters() {
		let only = ClusterSelection::Only(vec![1, 4]);
		assert!(only.contains(4) && !only.contains(2));
		assert!(ClusterSelection::All.contains(usize::MAX));
	}
}
