//! Per-glyph evaluation of [`TextAnimator`]s on a laid out text, plus built-in animator presets.
//!
//! [`evaluate_animators`] turns the enabled animators of an [`EvaluatedText`] into one
//! [`GlyphEvalTransform`] per [`LaidOutGlyph`]:
//!
//! 1. **Units**: every cluster gets an index in the selector's unit
//!    ([`RangeUnit::Characters`] in logical order, [`RangeUnit::CharactersExcludingSpaces`] with
//!    weight `0` on whitespace, [`RangeUnit::Words`], [`RangeUnit::Lines`]) and a selection weight
//!    `w ∈ [-1, 1]` ([`crate::EvaluatedRangeSelector::weights`]).
//! 2. **Tracking**: the extra tracking of each unit (`w · tracking / 1000 · font_size` px) is
//!    accumulated along the inline axis of its line (`+X` horizontal, `+Y` vertical) and the line
//!    is re-anchored by its [`TextAlign`] (start fixed, center fixed, end fixed). A tate-chu-yoko
//!    unit moves as one slot.
//! 3. **Anchors**: each animator transforms around the pivot of its own [`AnchorGrouping`] group
//!    (character, word, line or the whole text), measured on the tracked layout. The default pivot
//!    (`grouping_alignment = [0, 0]`) is the group's inline center on the baseline (horizontal) /
//!    center axis (vertical); `grouping_alignment` moves it by percent of the group size
//!    (`[0, -50]` lifts it by half the group height).
//! 4. **Blending**, in stacking order: position, rotation, skew and tracking add (`w · value`),
//!    scale multiplies (`lerp(1, scale, w)` per axis), opacity multiplies
//!    (`lerp(1, opacity, |w|)`), and fill color, stroke color and stroke width blend from the
//!    previous result towards each animator's target by `|w|` ([`TargetBlend`]).
//!
//! The composed [`GlyphEvalTransform::matrix`] maps layer-local px to layer-local px:
//!
//! `matrix = translate(Σ position) · Pₙ · … · P₁ · translate(tracking_offset)` with
//! `Pᵢ = translate(pivotᵢ) · rotate · skew · scale · translate(-pivotᵢ)`,
//!
//! so animators sharing a grouping compose exactly like one combined animator (rotations add,
//! scales multiply), and positions are never rotated by later animators.

use std::collections::BTreeMap;

use nade_core::{Affine, AnimationCurve, Interpolation};

use crate::layout::{LaidOutGlyph, Rect, TextLayout};
use crate::model::animation::{AnchorGrouping, EvaluatedAnimator, RangeShape, RangeUnit, TextAnimator};
use crate::model::document::EvaluatedText;
use crate::model::paragraph::TextAlign;

/// Skew is clamped to this many degrees (either way) so the shear stays finite.
pub const MAX_SKEW_DEG: f32 = 85.0;

// =============================================================================
// Results
// =============================================================================

/// A value blended `amount` (`0..=1`) of the way from whatever the glyph had towards `value`.
///
/// Stacking two blends composes exactly: blending `base → a` by `wa` and then `→ b` by `wb`
/// equals one blend `base → value` by `amount = 1 − (1 − wa)(1 − wb)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TargetBlend<const N: usize> {
	pub value: [f32; N],
	pub amount: f32,
}

/// RGBA target blend.
pub type ColorBlend = TargetBlend<4>;
/// Scalar (stroke width, px) target blend.
pub type WidthBlend = TargetBlend<1>;

impl<const N: usize> TargetBlend<N> {
	/// `base` blended towards the target.
	pub fn apply(&self, base: [f32; N]) -> [f32; N] {
		std::array::from_fn(|index| base[index] + (self.value[index] - base[index]) * self.amount)
	}

	/// `previous` followed by a blend towards `target` by `weight` (`0..=1`).
	fn stack(previous: Option<Self>, target: [f32; N], weight: f32) -> Option<Self> {
		if weight <= 0.0 || target.iter().any(|value| !value.is_finite()) {
			return previous;
		}
		let Some(previous) = previous else {
			return Some(Self {
				value: target,
				amount: weight,
			});
		};
		let amount = previous.amount + weight - previous.amount * weight;
		let value = std::array::from_fn(|index| {
			(previous.value[index] * previous.amount * (1.0 - weight) + target[index] * weight) / amount
		});
		Some(Self { value, amount })
	}
}

impl TargetBlend<1> {
	pub fn apply_scalar(&self, base: f32) -> f32 {
		self.apply([base])[0]
	}
}

/// What the animators do to one glyph (every glyph of a cluster gets the same transform).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphEvalTransform {
	/// Layer-local px → layer-local px. Draw the glyph with
	/// `matrix · glyph.local_transform()` ([`Self::glyph_transform`]).
	pub matrix: Affine,
	/// Summed position offset, px.
	pub position: [f32; 2],
	/// Product of the weighted scales.
	pub scale: [f32; 2],
	/// Summed rotation, degrees clockwise.
	pub rotation_deg: f32,
	/// Summed skew, degrees.
	pub skew_deg: f32,
	/// Skew axis of the last animator that skews this glyph, degrees.
	pub skew_axis_deg: f32,
	/// Opacity factor `0..=1`.
	pub opacity: f32,
	/// Extra tracking after this glyph's unit, px.
	pub tracking_px: f32,
	/// Displacement along the inline axis from animated tracking (line alignment applied), px.
	pub tracking_offset: [f32; 2],
	pub fill_color: Option<ColorBlend>,
	pub stroke_color: Option<ColorBlend>,
	pub stroke_width: Option<WidthBlend>,
}

impl Default for GlyphEvalTransform {
	fn default() -> Self {
		Self::IDENTITY
	}
}

impl GlyphEvalTransform {
	pub const IDENTITY: Self = Self {
		matrix: Affine::IDENTITY,
		position: [0.0, 0.0],
		scale: [1.0, 1.0],
		rotation_deg: 0.0,
		skew_deg: 0.0,
		skew_axis_deg: 0.0,
		opacity: 1.0,
		tracking_px: 0.0,
		tracking_offset: [0.0, 0.0],
		fill_color: None,
		stroke_color: None,
		stroke_width: None,
	};

	/// Nothing to apply.
	pub fn is_identity(&self) -> bool {
		*self == Self::IDENTITY
	}

	/// Full glyph outline → layer-local transform with the animators applied.
	pub fn glyph_transform(&self, glyph: &LaidOutGlyph) -> Affine {
		self.matrix.then_apply(glyph.local_transform())
	}

	/// Fill color after the animators, from the glyph's own fill color.
	pub fn apply_fill_color(&self, base: [f32; 4]) -> [f32; 4] {
		self.fill_color.map_or(base, |blend| blend.apply(base))
	}

	/// Color of a stroke after the animators.
	pub fn apply_stroke_color(&self, base: [f32; 4]) -> [f32; 4] {
		self.stroke_color.map_or(base, |blend| blend.apply(base))
	}

	/// Width of a stroke after the animators, px.
	pub fn apply_stroke_width(&self, base: f32) -> f32 {
		self.stroke_width
			.map_or(base, |blend| blend.apply_scalar(base))
			.max(0.0)
	}
}

// =============================================================================
// Evaluation
// =============================================================================

/// The animators of `evaluated` applied to its layout. One entry per glyph.
pub fn animate_layout(evaluated: &EvaluatedText, layout: &TextLayout) -> Vec<GlyphEvalTransform> {
	evaluate_animators(layout, &evaluated.animators, evaluated.paragraph.alignment)
}

/// One [`GlyphEvalTransform`] per glyph of `layout` (identity everywhere without animators).
/// `alignment` is the paragraph alignment the layout was made with (it decides which end of a
/// line stays put when tracking is animated).
pub fn evaluate_animators(
	layout: &TextLayout,
	animators: &[EvaluatedAnimator],
	alignment: TextAlign,
) -> Vec<GlyphEvalTransform> {
	let clusters = evaluate_cluster_animators(layout, animators, alignment);
	layout
		.glyphs
		.iter()
		.map(|glyph| {
			clusters
				.get(glyph.cluster_index)
				.copied()
				.unwrap_or(GlyphEvalTransform::IDENTITY)
		})
		.collect()
}

/// Like [`evaluate_animators`], one entry per cluster of `layout`.
pub fn evaluate_cluster_animators(
	layout: &TextLayout,
	animators: &[EvaluatedAnimator],
	alignment: TextAlign,
) -> Vec<GlyphEvalTransform> {
	let count = layout.clusters.len();
	if count == 0 || animators.is_empty() {
		return vec![GlyphEvalTransform::IDENTITY; count];
	}
	let units = UnitIndices::new(layout);
	let weights: Vec<Vec<f32>> = animators
		.iter()
		.map(|animator| units.cluster_weights(animator))
		.collect();

	let tracking_px: Vec<f32> = (0..count)
		.map(|cluster| {
			let font_size = finite_or_zero(layout.clusters[cluster].font_size);
			animators
				.iter()
				.zip(&weights)
				.map(|(animator, weights)| {
					weights[cluster] * finite_or_zero(animator.properties.tracking) / 1000.0 * font_size
				})
				.sum()
		})
		.collect();
	let tracking_offsets = tracking_offsets(layout, &tracking_px, alignment);

	let mut groups: [Option<Groups>; 4] = Default::default();
	for animator in animators {
		let slot = &mut groups[grouping_slot(animator.anchor_grouping)];
		if slot.is_none() {
			*slot = Some(Groups::new(layout, animator.anchor_grouping, &tracking_offsets));
		}
	}

	(0..count)
		.map(|cluster| {
			let mut result = GlyphEvalTransform {
				tracking_px: tracking_px[cluster],
				tracking_offset: tracking_offsets[cluster],
				..GlyphEvalTransform::IDENTITY
			};
			let [offset_x, offset_y] = tracking_offsets[cluster];
			let mut matrix = Affine::translate(offset_x, offset_y);
			for (animator, weights) in animators.iter().zip(&weights) {
				let weight = weights[cluster];
				if weight == 0.0 {
					continue;
				}
				let Some(groups) = &groups[grouping_slot(animator.anchor_grouping)] else {
					continue;
				};
				let pivot = groups.pivot(cluster, animator.grouping_alignment);
				matrix = apply_animator(&mut result, animator, weight, pivot).then_apply(matrix);
			}
			result.matrix = Affine::translate(result.position[0], result.position[1]).then_apply(matrix);
			result
		})
		.collect()
}

/// Accumulates one animator into `result` and returns its pivot-local transform.
fn apply_animator(
	result: &mut GlyphEvalTransform,
	animator: &EvaluatedAnimator,
	weight: f32,
	pivot: [f32; 2],
) -> Affine {
	let properties = &animator.properties;
	let strength = weight.abs();

	let position = properties.position.map(finite_or_zero);
	result.position[0] += position[0] * weight;
	result.position[1] += position[1] * weight;

	let rotation = finite_or_zero(properties.rotation) * weight;
	result.rotation_deg += rotation;

	let skew = (finite_or_zero(properties.skew) * weight).clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG);
	let skew_axis = finite_or_zero(properties.skew_axis);
	if skew != 0.0 {
		result.skew_deg += skew;
		result.skew_axis_deg = skew_axis;
	}

	let scale = properties.scale.map(|factor| {
		if factor.is_finite() {
			1.0 + (factor - 1.0) * weight
		} else {
			1.0
		}
	});
	result.scale[0] *= scale[0];
	result.scale[1] *= scale[1];

	if let Some(opacity) = properties.opacity.filter(|opacity| opacity.is_finite()) {
		result.opacity *= 1.0 + (opacity.clamp(0.0, 1.0) - 1.0) * strength;
		result.opacity = result.opacity.clamp(0.0, 1.0);
	}
	if let Some(color) = properties.fill_color {
		result.fill_color = TargetBlend::stack(result.fill_color, color, strength);
	}
	if let Some(color) = properties.stroke_color {
		result.stroke_color = TargetBlend::stack(result.stroke_color, color, strength);
	}
	if let Some(width) = properties.stroke_width {
		result.stroke_width = TargetBlend::stack(result.stroke_width, [width.max(0.0)], strength);
	}

	let linear = Affine::rotate(rotation)
		.then_apply(skew_matrix(skew, skew_axis))
		.then_apply(Affine::scale(scale[0], scale[1]));
	Affine::translate(pivot[0], pivot[1])
		.then_apply(linear)
		.then_apply(Affine::translate(-pivot[0], -pivot[1]))
}

/// Shear by `skew_deg` (positive leans right) along the direction `axis_deg`.
fn skew_matrix(skew_deg: f32, axis_deg: f32) -> Affine {
	if skew_deg == 0.0 {
		return Affine::IDENTITY;
	}
	let shear = Affine {
		c: -skew_deg.to_radians().tan(),
		..Affine::IDENTITY
	};
	Affine::rotate(axis_deg)
		.then_apply(shear)
		.then_apply(Affine::rotate(-axis_deg))
}

fn finite_or_zero(value: f32) -> f32 {
	if value.is_finite() { value } else { 0.0 }
}

/// Sanitized selection weight.
fn sanitize_weight(weight: f32) -> f32 {
	if weight.is_finite() {
		weight.clamp(-1.0, 1.0)
	} else {
		0.0
	}
}

// =============================================================================
// Units
// =============================================================================

/// Unit index of every cluster for each [`RangeUnit`].
struct UnitIndices {
	characters: Vec<usize>,
	/// `None` on whitespace.
	non_space: Vec<Option<usize>>,
	non_space_count: usize,
	word_count: usize,
	line_count: usize,
	cluster_count: usize,
	words: Vec<usize>,
	lines: Vec<usize>,
}

impl UnitIndices {
	fn new(layout: &TextLayout) -> Self {
		let clusters = &layout.clusters;
		// Logical (text) order; clusters are stored in visual order per line.
		let mut order: Vec<usize> = (0..clusters.len()).collect();
		order.sort_by_key(|&cluster| clusters[cluster].byte_range.start);
		let mut characters = vec![0; clusters.len()];
		let mut non_space = vec![None; clusters.len()];
		let mut non_space_count = 0;
		for (rank, &cluster) in order.iter().enumerate() {
			characters[cluster] = rank;
			if !clusters[cluster].is_whitespace {
				non_space[cluster] = Some(non_space_count);
				non_space_count += 1;
			}
		}
		let words: Vec<usize> = clusters.iter().map(|cluster| cluster.word_index).collect();
		let lines: Vec<usize> = clusters.iter().map(|cluster| cluster.line_index).collect();
		let word_count = words
			.iter()
			.map(|word| word + 1)
			.max()
			.unwrap_or(0)
			.max(layout.word_count);
		let line_count = lines
			.iter()
			.map(|line| line + 1)
			.max()
			.unwrap_or(0)
			.max(layout.lines.len());
		Self {
			characters,
			non_space,
			non_space_count,
			word_count,
			line_count,
			cluster_count: clusters.len(),
			words,
			lines,
		}
	}

	/// Selection weight of every cluster for one animator.
	fn cluster_weights(&self, animator: &EvaluatedAnimator) -> Vec<f32> {
		let selector = &animator.selector;
		let (count, index): (usize, Box<dyn Fn(usize) -> Option<usize> + '_>) = match selector.unit {
			RangeUnit::Characters => (self.cluster_count, Box::new(|cluster| Some(self.characters[cluster]))),
			RangeUnit::CharactersExcludingSpaces => (self.non_space_count, Box::new(|cluster| self.non_space[cluster])),
			RangeUnit::Words => (self.word_count, Box::new(|cluster| Some(self.words[cluster]))),
			RangeUnit::Lines => (self.line_count, Box::new(|cluster| Some(self.lines[cluster]))),
		};
		let unit_weights = selector.weights(count);
		(0..self.cluster_count)
			.map(|cluster| {
				index(cluster)
					.and_then(|unit| unit_weights.get(unit).copied())
					.map_or(0.0, sanitize_weight)
			})
			.collect()
	}
}

// =============================================================================
// Tracking
// =============================================================================

/// Physical displacement of every cluster from the animated tracking of the units before it on
/// its line, re-anchored by `alignment`.
fn tracking_offsets(layout: &TextLayout, tracking_px: &[f32], alignment: TextAlign) -> Vec<[f32; 2]> {
	let vertical = layout.writing_mode.is_vertical();
	let mut offsets = vec![[0.0, 0.0]; layout.clusters.len()];
	for line in &layout.lines {
		let range = line.cluster_range.start.min(offsets.len())..line.cluster_range.end.min(offsets.len());
		// Slots: single clusters, or a whole tate-chu-yoko unit.
		let mut slots: Vec<std::ops::Range<usize>> = Vec::new();
		for cluster in range {
			let joins = layout.clusters[cluster].is_tate_chu_yoko()
				&& slots
					.last()
					.is_some_and(|slot| slot.end == cluster && layout.clusters[slot.start].is_tate_chu_yoko());
			match slots.last_mut() {
				Some(slot) if joins => slot.end = cluster + 1,
				_ => slots.push(cluster..cluster + 1),
			}
		}
		if slots.is_empty() {
			continue;
		}
		// The gap after the last slot does not widen the line.
		let total: f32 = slots[..slots.len() - 1]
			.iter()
			.map(|slot| tracking_px[slot.start])
			.sum();
		let anchor = match alignment {
			TextAlign::Start | TextAlign::Justify => 0.0,
			TextAlign::Center => total * 0.5,
			TextAlign::End => total,
		};
		let mut shift = -anchor;
		for slot in &slots {
			for cluster in slot.clone() {
				offsets[cluster] = if vertical { [0.0, shift] } else { [shift, 0.0] };
			}
			shift += tracking_px[slot.start];
		}
	}
	offsets
}

// =============================================================================
// Anchor groups
// =============================================================================

fn grouping_slot(grouping: AnchorGrouping) -> usize {
	match grouping {
		AnchorGrouping::Character => 0,
		AnchorGrouping::Word => 1,
		AnchorGrouping::Line => 2,
		AnchorGrouping::All => 3,
	}
}

/// Anchor groups of one [`AnchorGrouping`] on the tracked layout.
struct Groups {
	/// Group of every cluster.
	of_cluster: Vec<usize>,
	/// Bounds of every group.
	bounds: Vec<Rect>,
	/// Pivot at `grouping_alignment = [0, 0]`.
	anchors: Vec<[f32; 2]>,
}

impl Groups {
	fn new(layout: &TextLayout, grouping: AnchorGrouping, offsets: &[[f32; 2]]) -> Self {
		let clusters = &layout.clusters;
		let vertical = layout.writing_mode.is_vertical();
		let shifted = |cluster: usize| {
			let [x, y] = offsets[cluster];
			let bounds = clusters[cluster].bounds;
			Rect::new(bounds.min_x + x, bounds.min_y + y, bounds.max_x + x, bounds.max_y + y)
		};
		// Block coordinate (physical y horizontally, x vertically) of a line's baseline / axis.
		let line_block = |line: usize| {
			layout.lines.get(line).map(|line| {
				if vertical {
					-line.baseline_or_center
				} else {
					line.baseline_or_center
				}
			})
		};
		let default_anchor = |bounds: Rect, block: f32| {
			if vertical {
				[block, bounds.center()[1]]
			} else {
				[bounds.center()[0], block]
			}
		};

		// Group keys, ordered for determinism.
		let keys: Vec<(usize, usize)> = match grouping {
			AnchorGrouping::Character => {
				let mut keys = Vec::with_capacity(clusters.len());
				for (index, cluster) in clusters.iter().enumerate() {
					// A tate-chu-yoko unit is one character slot.
					let joins = index > 0
						&& cluster.is_tate_chu_yoko()
						&& clusters[index - 1].is_tate_chu_yoko()
						&& clusters[index - 1].line_index == cluster.line_index;
					let key = if joins { keys[index - 1] } else { (index, 0) };
					keys.push(key);
				}
				keys
			}
			AnchorGrouping::Word => clusters
				.iter()
				.map(|cluster| (cluster.line_index, cluster.word_index))
				.collect(),
			AnchorGrouping::Line => clusters.iter().map(|cluster| (cluster.line_index, 0)).collect(),
			AnchorGrouping::All => vec![(0, 0); clusters.len()],
		};
		let mut ids = BTreeMap::new();
		let of_cluster: Vec<usize> = keys
			.iter()
			.map(|key| {
				let next = ids.len();
				*ids.entry(*key).or_insert(next)
			})
			.collect();
		let group_count = ids.len();

		// Bounds: visible clusters only (trailing spaces do not shift a word's center), unless a
		// group holds nothing else.
		let mut visible: Vec<Option<Rect>> = vec![None; group_count];
		let mut any: Vec<Option<Rect>> = vec![None; group_count];
		let mut first_line = vec![usize::MAX; group_count];
		let mut last_line = vec![0; group_count];
		for (cluster, &group) in of_cluster.iter().enumerate() {
			let rect = shifted(cluster);
			let union = |slot: &mut Option<Rect>| *slot = Some(slot.map_or(rect, |bounds| bounds.union(&rect)));
			union(&mut any[group]);
			if !clusters[cluster].is_whitespace {
				union(&mut visible[group]);
			}
			first_line[group] = first_line[group].min(clusters[cluster].line_index);
			last_line[group] = last_line[group].max(clusters[cluster].line_index);
		}
		let bounds: Vec<Rect> = visible
			.iter()
			.zip(&any)
			.map(|(visible, any)| visible.or(*any).unwrap_or_default())
			.collect();

		let mut anchors: Vec<[f32; 2]> = (0..group_count)
			.map(|group| {
				let block = match (line_block(first_line[group]), line_block(last_line[group])) {
					(Some(first), Some(last)) => (first + last) * 0.5,
					_ => {
						let center = bounds[group].center();
						if vertical { center[0] } else { center[1] }
					}
				};
				default_anchor(bounds[group], block)
			})
			.collect();
		if grouping == AnchorGrouping::Character {
			// The layout's own anchor point (advance middle on the baseline / axis, unit center for
			// tate-chu-yoko).
			for (cluster, &group) in of_cluster.iter().enumerate() {
				let first_of_group = cluster == 0 || of_cluster[cluster - 1] != group;
				if first_of_group && !clusters[cluster].is_tate_chu_yoko() {
					let [x, y] = offsets[cluster];
					let [anchor_x, anchor_y] = clusters[cluster].anchor_point;
					anchors[group] = [anchor_x + x, anchor_y + y];
				} else if first_of_group {
					anchors[group] = bounds[group].center();
				}
			}
		}

		Self {
			of_cluster,
			bounds,
			anchors,
		}
	}

	/// Pivot of `cluster`'s group, moved by `alignment` percent of the group size.
	fn pivot(&self, cluster: usize, alignment: [f32; 2]) -> [f32; 2] {
		let Some(&group) = self.of_cluster.get(cluster) else {
			return [0.0, 0.0];
		};
		let bounds = self.bounds[group];
		let [anchor_x, anchor_y] = self.anchors[group];
		let [align_x, align_y] = alignment.map(finite_or_zero);
		[
			anchor_x + align_x / 100.0 * bounds.width(),
			anchor_y + align_y / 100.0 * bounds.height(),
		]
	}
}

// =============================================================================
// Presets
// =============================================================================

/// Built-in animators, ready to add to a text layer. Each one plays from 0 s to 1 s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextAnimatorPreset {
	/// Characters fade in while rising into place, one after another.
	FadeUp,
	/// Characters appear one by one.
	Typewriter,
	/// Characters grow from nothing, one after another.
	ScalePop,
	/// Letter spacing opens up.
	TrackingExpand,
}

impl TextAnimatorPreset {
	pub const ALL: [Self; 4] = [Self::FadeUp, Self::Typewriter, Self::ScalePop, Self::TrackingExpand];

	pub fn label(self) -> &'static str {
		match self {
			Self::FadeUp => "Fade Up",
			Self::Typewriter => "Typewriter",
			Self::ScalePop => "Scale Pop",
			Self::TrackingExpand => "Tracking Expand",
		}
	}

	/// The animator, keyed from 0 s to 1 s, with `id` (use
	/// [`crate::TextDocument::add_animator`] to get a free id instead).
	pub fn build(self, id: u32) -> TextAnimator {
		let mut animator = TextAnimator::new(id, self.label());
		match self {
			Self::FadeUp => {
				// A ramp sweeping across the text: units past it are hidden and lowered.
				animator.selector.shape = RangeShape::RampUp;
				animator.selector.end = 50.0;
				animator.selector.offset_curve = keyed(&[(0.0, -50.0), (1.0, 100.0)], Interpolation::Bezier);
				animator.properties.opacity = Some(0.0);
				animator.properties.position = [0.0, 24.0];
			}
			Self::Typewriter => {
				animator.selector.unit = RangeUnit::CharactersExcludingSpaces;
				animator.selector.start_curve = keyed(&[(0.0, 0.0), (1.0, 100.0)], Interpolation::Linear);
				animator.properties.opacity = Some(0.0);
			}
			Self::ScalePop => {
				animator.selector.shape = RangeShape::RampUp;
				animator.selector.end = 30.0;
				animator.selector.offset_curve = keyed(&[(0.0, -30.0), (1.0, 100.0)], Interpolation::Bezier);
				// Grow around the middle of each character.
				animator.grouping_alignment = [0.0, -35.0];
				animator.properties.scale = [0.0, 0.0];
				animator.properties.opacity = Some(0.0);
			}
			Self::TrackingExpand => {
				animator.anchor_grouping = AnchorGrouping::All;
				animator.properties.tracking_curve = keyed(&[(0.0, 0.0), (1.0, 200.0)], Interpolation::Bezier);
			}
		}
		animator
	}
}

/// A curve through `points`, every key with `interpolation` (Bezier keys are eased).
fn keyed(points: &[(f32, f32)], interpolation: Interpolation) -> AnimationCurve {
	let mut curve = AnimationCurve::default();
	for &(time, value) in points {
		let id = curve.add_key(time, value);
		curve.set_interpolation(id, interpolation);
	}
	if interpolation == Interpolation::Bezier {
		let ids: Vec<u64> = curve.keys().iter().map(|key| key.id).collect();
		for id in ids {
			curve.easy_ease(id);
		}
	}
	curve
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::font_catalog::FontCatalog;
	use crate::layout::layout_text;
	use crate::model::document::TextDocument;
	use crate::model::paragraph::{BlockAlign, WritingMode};
	use crate::model::rich_text::StyleSpan;
	use crate::model::style::CharacterStylePatch;

	const EM: f32 = 48.0;

	fn close(a: f32, b: f32) -> bool {
		(a - b).abs() < 1e-3
	}

	fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
		close(a[0], b[0]) && close(a[1], b[1])
	}

	fn close_affine(a: Affine, b: Affine) -> bool {
		[a.a - b.a, a.b - b.b, a.c - b.c, a.d - b.d, a.tx - b.tx, a.ty - b.ty]
			.iter()
			.all(|delta| delta.abs() < 1e-3)
	}

	fn document(text: &str) -> TextDocument {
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

	/// Layout and per-cluster transforms at `time`.
	fn run(document: &TextDocument, time: f32) -> (TextLayout, Vec<GlyphEvalTransform>) {
		let evaluated = document.evaluate(time);
		let layout = layout_text(&evaluated, &FontCatalog::with_bundled_only());
		let clusters = evaluate_cluster_animators(&layout, &evaluated.animators, evaluated.paragraph.alignment);
		assert_eq!(clusters.len(), layout.clusters.len());
		assert_eq!(animate_layout(&evaluated, &layout).len(), layout.glyphs.len());
		(layout, clusters)
	}

	fn with_animator(text: &str, edit: impl FnOnce(&mut TextAnimator)) -> TextDocument {
		let mut document = document(text);
		let mut animator = TextAnimator::default();
		edit(&mut animator);
		document.add_animator(animator);
		document
	}

	fn opacities(transforms: &[GlyphEvalTransform]) -> Vec<f32> {
		transforms.iter().map(|transform| transform.opacity).collect()
	}

	/// Fixed point of a 180° rotation (the pivot it turns around).
	fn half_turn_pivot(transform: &GlyphEvalTransform) -> [f32; 2] {
		assert!(close(transform.matrix.a, -1.0) && close(transform.matrix.d, -1.0));
		[transform.matrix.tx * 0.5, transform.matrix.ty * 0.5]
	}

	#[test]
	fn without_animators_everything_is_identity() {
		let (layout, clusters) = run(&document("Hi there"), 0.0);
		assert!(clusters.iter().all(GlyphEvalTransform::is_identity));
		let glyphs = evaluate_animators(&layout, &[], TextAlign::Start);
		assert_eq!(glyphs.len(), layout.glyphs.len());
		let glyph = &layout.glyphs[0];
		assert_eq!(glyphs[0].glyph_transform(glyph), glyph.local_transform());
		assert_eq!(glyphs[0].apply_fill_color([0.1, 0.2, 0.3, 1.0]), [0.1, 0.2, 0.3, 1.0]);
		assert_eq!(glyphs[0].apply_stroke_width(3.0), 3.0);
	}

	#[test]
	fn character_units_follow_the_selector() {
		let text = with_animator("abcd", |animator| {
			animator.selector.end = 50.0;
			animator.properties.opacity = Some(0.0);
		});
		let (_, clusters) = run(&text, 0.0);
		assert_eq!(opacities(&clusters), vec![0.0, 0.0, 1.0, 1.0]);
	}

	#[test]
	fn excluding_spaces_skips_whitespace() {
		let text = with_animator("ab cd", |animator| {
			animator.selector.unit = RangeUnit::CharactersExcludingSpaces;
			animator.selector.end = 75.0;
			animator.properties.opacity = Some(0.0);
		});
		let (layout, clusters) = run(&text, 0.0);
		assert!(layout.clusters[2].is_whitespace);
		// Four units (a b c d): three selected, the space never is.
		assert_eq!(opacities(&clusters), vec![0.0, 0.0, 1.0, 0.0, 1.0]);

		// Counting spaces, 75 % of five units covers a, b, space and 3/4 of c.
		let with_spaces = with_animator("ab cd", |animator| {
			animator.selector.end = 75.0;
			animator.properties.opacity = Some(0.0);
		});
		let (_, clusters) = run(&with_spaces, 0.0);
		let opacity = opacities(&clusters);
		assert_eq!(&opacity[..3], &[0.0, 0.0, 0.0]);
		assert!(close(opacity[3], 0.25));
		assert_eq!(opacity[4], 1.0);
	}

	#[test]
	fn word_units_select_whole_words() {
		let text = with_animator("ab cd ef gh", |animator| {
			animator.selector.unit = RangeUnit::Words;
			animator.selector.start = 25.0;
			animator.selector.end = 50.0;
			animator.properties.opacity = Some(0.0);
		});
		let (layout, clusters) = run(&text, 0.0);
		assert_eq!(layout.word_count, 4);
		let opacity = opacities(&clusters);
		// Whitespace belongs to the preceding word.
		assert_eq!(opacity, vec![1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
	}

	#[test]
	fn line_units_select_whole_lines() {
		let text = with_animator("ab\ncde", |animator| {
			animator.selector.unit = RangeUnit::Lines;
			animator.selector.start = 50.0;
			animator.properties.position = [0.0, 10.0];
		});
		let (layout, clusters) = run(&text, 0.0);
		for (cluster, transform) in layout.clusters.iter().zip(&clusters) {
			let expected = if cluster.line_index == 1 { 10.0 } else { 0.0 };
			assert_eq!(transform.position, [0.0, expected]);
			assert!(close(transform.matrix.ty, expected));
		}
	}

	#[test]
	fn anchor_groupings_pick_distinct_pivots() {
		let pivots = |grouping, alignment| {
			let text = with_animator("ab cd\nef", |animator| {
				animator.anchor_grouping = grouping;
				animator.grouping_alignment = alignment;
				animator.properties.rotation = 180.0;
			});
			let (layout, clusters) = run(&text, 0.0);
			let pivots: Vec<[f32; 2]> = clusters.iter().map(half_turn_pivot).collect();
			(layout, pivots)
		};

		let (layout, character) = pivots(AnchorGrouping::Character, [0.0, 0.0]);
		for (cluster, pivot) in layout.clusters.iter().zip(&character) {
			assert!(
				close2(*pivot, cluster.anchor_point),
				"{pivot:?} vs {:?}",
				cluster.anchor_point
			);
		}
		let baseline = |line: usize| layout.lines[line].baseline_or_center;
		let union = |range: std::ops::Range<usize>| {
			layout.clusters[range]
				.iter()
				.map(|cluster| cluster.bounds)
				.reduce(|a, b| a.union(&b))
				.unwrap()
		};

		// Word: "ab" (with its trailing space) turns around the middle of "ab" on the baseline.
		let (_, word) = pivots(AnchorGrouping::Word, [0.0, 0.0]);
		let ab = union(0..2);
		assert!(close2(word[0], [ab.center()[0], baseline(0)]));
		assert!(close2(word[1], word[0]) && close2(word[2], word[0]));
		assert!(!close2(word[3], word[0]));
		assert!(!close2(word[0], character[0]));

		// Line: one pivot per line.
		let (_, line) = pivots(AnchorGrouping::Line, [0.0, 0.0]);
		let first_line = union(0..5);
		assert!(close2(line[0], [first_line.center()[0], baseline(0)]));
		assert!(close2(line[4], line[0]));
		assert!(close(line[5][1], baseline(1)));
		assert!(!close2(line[5], line[0]));

		// All: one pivot between the first and last baselines.
		let (_, all) = pivots(AnchorGrouping::All, [0.0, 0.0]);
		assert!(all.iter().all(|pivot| close2(*pivot, all[0])));
		assert!(close(all[0][1], (baseline(0) + baseline(1)) * 0.5));
		assert!(!close2(all[0], line[0]));

		// Alignment moves the pivot by percent of the group size.
		let (_, lifted) = pivots(AnchorGrouping::Word, [100.0, -50.0]);
		assert!(close2(
			lifted[0],
			[word[0][0] + ab.width(), word[0][1] - ab.height() * 0.5]
		));
	}

	#[test]
	fn scaling_differs_per_grouping() {
		let scaled = |grouping| {
			let text = with_animator("ab cd", |animator| {
				animator.anchor_grouping = grouping;
				animator.properties.scale = [2.0, 2.0];
			});
			run(&text, 0.0).1
		};
		let character = scaled(AnchorGrouping::Character);
		let word = scaled(AnchorGrouping::Word);
		let all = scaled(AnchorGrouping::All);
		assert!(character.iter().all(|transform| transform.scale == [2.0, 2.0]));
		assert!(!close_affine(character[1].matrix, word[1].matrix));
		assert!(!close_affine(word[0].matrix, all[0].matrix));
		// Characters grow in place: the anchor point stays put.
		let (layout, _) = run(&document("ab cd"), 0.0);
		let anchor = layout.clusters[1].anchor_point;
		assert!(close2(character[1].matrix.apply(anchor), anchor));
	}

	#[test]
	fn animators_stack_additively_and_multiplicatively() {
		let mut text = document("ab");
		let mut first = TextAnimator::default();
		first.properties.position = [10.0, 0.0];
		first.properties.rotation = 10.0;
		first.properties.scale = [2.0, 1.0];
		first.properties.opacity = Some(0.5);
		first.properties.tracking = 100.0;
		first.properties.fill_color = Some([1.0, 0.0, 0.0, 1.0]);
		first.properties.stroke_width = Some(4.0);
		text.add_animator(first);
		let mut second = TextAnimator::default();
		second.selector.amount = 50.0;
		second.properties.position = [0.0, 6.0];
		second.properties.rotation = 40.0;
		second.properties.scale = [3.0, 3.0];
		second.properties.opacity = Some(0.0);
		second.properties.tracking = 100.0;
		second.properties.fill_color = Some([0.0, 0.0, 1.0, 1.0]);
		text.add_animator(second);

		let (_, clusters) = run(&text, 0.0);
		let transform = clusters[0];
		assert!(close2(transform.position, [10.0, 3.0]));
		assert!(close(transform.rotation_deg, 30.0));
		assert!(close2(transform.scale, [4.0, 2.0]));
		assert!(close(transform.opacity, 0.25));
		assert!(close(transform.tracking_px, 150.0 / 1000.0 * EM));
		// Red at full weight, then half way to blue.
		let fill = transform.apply_fill_color([1.0, 1.0, 1.0, 1.0]);
		assert!(close(fill[0], 0.5) && close(fill[1], 0.0) && close(fill[2], 0.5));
		assert!(close(transform.apply_stroke_width(1.0), 4.0));
		assert_eq!(transform.stroke_color, None);

		// Same grouping: one combined rotation / scale around the shared pivot.
		let pivot = run(&document("ab"), 0.0).0.clusters[0].anchor_point;
		let linear = Affine::rotate(30.0).then_apply(Affine::scale(2.0, 1.0).then_apply(Affine::scale(2.0, 2.0)));
		let expected = Affine::translate(10.0 + pivot[0], 3.0 + pivot[1])
			.then_apply(linear)
			.then_apply(Affine::translate(-pivot[0], -pivot[1]));
		assert!(close_affine(transform.matrix, expected), "{:?}", transform.matrix);
	}

	#[test]
	fn negative_amounts_invert_deltas_but_not_targets() {
		let text = with_animator("a", |animator| {
			animator.selector.amount = -50.0;
			animator.properties.position = [10.0, 0.0];
			animator.properties.opacity = Some(0.0);
		});
		let (_, clusters) = run(&text, 0.0);
		assert!(close2(clusters[0].position, [-5.0, 0.0]));
		assert!(close(clusters[0].opacity, 0.5));
	}

	#[test]
	fn color_blends_compose_like_sequential_lerps() {
		let base = [0.2, 0.4, 0.6, 1.0];
		let a = [1.0, 0.0, 0.0, 1.0];
		let b = [0.0, 1.0, 0.0, 0.5];
		let stacked = TargetBlend::stack(TargetBlend::stack(None, a, 0.3), b, 0.6).unwrap();
		let lerp = |from: [f32; 4], to: [f32; 4], t: f32| -> [f32; 4] {
			std::array::from_fn(|index| from[index] + (to[index] - from[index]) * t)
		};
		let sequential = lerp(lerp(base, a, 0.3), b, 0.6);
		let composed = stacked.apply(base);
		for index in 0..4 {
			assert!(close(composed[index], sequential[index]));
		}
		assert_eq!(TargetBlend::stack(None, a, 0.0), None);
		assert_eq!(TargetBlend::stack(None, [f32::NAN, 0.0, 0.0, 1.0], 1.0), None);
	}

	#[test]
	fn non_finite_inputs_are_ignored() {
		let text = with_animator("ab", |animator| {
			animator.properties.position = [f32::NAN, 5.0];
			animator.properties.rotation = f32::INFINITY;
			animator.properties.scale = [f32::NAN, 2.0];
			animator.properties.opacity = Some(f32::NAN);
			animator.properties.tracking = f32::NAN;
			animator.grouping_alignment = [f32::NAN, 0.0];
		});
		let (_, clusters) = run(&text, 0.0);
		for transform in &clusters {
			let matrix = transform.matrix;
			assert!(
				[matrix.a, matrix.b, matrix.c, matrix.d, matrix.tx, matrix.ty]
					.iter()
					.all(|value| value.is_finite())
			);
			assert!(close2(transform.position, [0.0, 5.0]));
			assert!(close2(transform.scale, [1.0, 2.0]));
			assert_eq!(transform.opacity, 1.0);
			assert_eq!(transform.tracking_px, 0.0);
		}

		let mut weights = with_animator("ab", |animator| animator.properties.position = [1.0, 0.0]);
		weights.animators[0].selector.amount = f32::NAN;
		let (_, clusters) = run(&weights, 0.0);
		assert!(clusters.iter().all(|transform| transform.position == [0.0, 0.0]));
	}

	fn tracking_offsets_for(mut text: TextDocument, alignment: TextAlign) -> (TextLayout, Vec<[f32; 2]>) {
		text.paragraph.alignment = alignment;
		let mut animator = TextAnimator::default();
		animator.properties.tracking = 100.0;
		text.add_animator(animator);
		let (layout, clusters) = run(&text, 0.0);
		let offsets = clusters.iter().map(|transform| transform.tracking_offset).collect();
		(layout, offsets)
	}

	#[test]
	fn tracking_spreads_lines_around_their_alignment() {
		let step = 100.0 / 1000.0 * EM;
		let inline = |offsets: &[[f32; 2]]| offsets.iter().map(|offset| offset[0]).collect::<Vec<_>>();
		let expect = |actual: Vec<f32>, expected: [f32; 4]| {
			assert!(
				actual.iter().zip(expected).all(|(a, b)| close(*a, b)),
				"{actual:?} vs {expected:?}"
			);
		};

		let (_, start) = tracking_offsets_for(document("abcd"), TextAlign::Start);
		expect(inline(&start), [0.0, step, 2.0 * step, 3.0 * step]);
		assert!(start.iter().all(|offset| offset[1] == 0.0));

		let (_, center) = tracking_offsets_for(document("abcd"), TextAlign::Center);
		expect(inline(&center), [-1.5 * step, -0.5 * step, 0.5 * step, 1.5 * step]);

		let (_, end) = tracking_offsets_for(document("abcd"), TextAlign::End);
		expect(inline(&end), [-3.0 * step, -2.0 * step, -step, 0.0]);

		// Each line spreads on its own.
		let (layout, lines) = tracking_offsets_for(document("ab\ncd"), TextAlign::Start);
		assert_eq!(layout.clusters[2].line_index, 1);
		expect(inline(&lines), [0.0, step, 0.0, step]);
	}

	#[test]
	fn tracked_characters_turn_around_their_moved_anchor() {
		let mut text = document("abc");
		let mut animator = TextAnimator::default();
		animator.properties.tracking = 200.0;
		animator.properties.rotation = 180.0;
		text.add_animator(animator);
		let (layout, clusters) = run(&text, 0.0);
		let step = 200.0 / 1000.0 * EM;
		for (index, transform) in clusters.iter().enumerate() {
			let anchor = layout.clusters[index].anchor_point;
			let moved = [anchor[0] + step * index as f32, anchor[1]];
			// The anchor is carried by the tracking and then stays put while turning.
			assert!(close(transform.matrix.a, -1.0));
			assert!(close2(transform.matrix.apply(anchor), moved));
		}
	}

	#[test]
	fn vertical_tracking_runs_down_the_column() {
		let step = 100.0 / 1000.0 * EM;
		let (layout, offsets) = tracking_offsets_for(vertical("あいう"), TextAlign::Start);
		assert_eq!(layout.clusters.len(), 3);
		for (index, offset) in offsets.iter().enumerate() {
			assert!(close2(*offset, [0.0, step * index as f32]), "{offsets:?}");
		}
		let (_, centered) = tracking_offsets_for(vertical("あいう"), TextAlign::Center);
		assert!(close2(centered[0], [0.0, -step]) && close2(centered[2], [0.0, step]));
	}

	#[test]
	fn tate_chu_yoko_units_move_together() {
		let step = 100.0 / 1000.0 * EM;
		let mut text = vertical("あ12い");
		text.spans.push(StyleSpan::new(
			3,
			5,
			CharacterStylePatch {
				tate_chu_yoko: Some(true),
				..CharacterStylePatch::default()
			},
		));
		let (layout, offsets) = tracking_offsets_for(text.clone(), TextAlign::Start);
		let tcy: Vec<usize> = (0..layout.clusters.len())
			.filter(|&index| layout.clusters[index].is_tate_chu_yoko())
			.collect();
		assert_eq!(tcy, vec![1, 2]);
		// あ | 12 (one slot) | い
		assert!(close2(offsets[0], [0.0, 0.0]));
		assert!(close2(offsets[1], [0.0, step]) && close2(offsets[2], [0.0, step]));
		assert!(close2(offsets[3], [0.0, 2.0 * step]));

		// Character grouping turns the unit around one pivot.
		let mut animator = TextAnimator::default();
		animator.properties.rotation = 180.0;
		text.add_animator(animator);
		let (layout, clusters) = run(&text, 0.0);
		let unit = layout.clusters[1].bounds.union(&layout.clusters[2].bounds);
		assert!(close2(half_turn_pivot(&clusters[1]), unit.center()));
		assert!(close2(half_turn_pivot(&clusters[2]), unit.center()));
		assert!(close2(half_turn_pivot(&clusters[0]), layout.clusters[0].anchor_point));
	}

	fn with_preset(text: &str, preset: TextAnimatorPreset) -> TextDocument {
		let mut document = document(text);
		document.add_animator(preset.build(0));
		document
	}

	#[test]
	fn presets_have_labels_and_ids() {
		for (index, preset) in TextAnimatorPreset::ALL.into_iter().enumerate() {
			let animator = preset.build(7);
			assert_eq!(animator.id, 7);
			assert_eq!(animator.name, preset.label());
			assert!(!animator.key_times().is_empty(), "{preset:?} is animated");
			assert_eq!(animator.key_times(), vec![0.0, 1.0]);
			assert!(
				TextAnimatorPreset::ALL[..index]
					.iter()
					.all(|other| other.label() != preset.label())
			);
		}
	}

	#[test]
	fn fade_up_reveals_from_the_start() {
		let text = with_preset("abcd", TextAnimatorPreset::FadeUp);
		let (_, hidden) = run(&text, 0.0);
		assert!(
			hidden
				.iter()
				.all(|transform| transform.opacity == 0.0 && close(transform.position[1], 24.0))
		);
		let (_, middle) = run(&text, 0.5);
		let opacity = opacities(&middle);
		assert_eq!(opacity[0], 1.0);
		assert_eq!(opacity[3], 0.0);
		assert!(opacity.windows(2).all(|pair| pair[0] >= pair[1]), "{opacity:?}");
		assert!(middle[1].opacity > 0.0 && middle[1].opacity < 1.0);
		let (_, shown) = run(&text, 1.0);
		assert!(shown.iter().all(GlyphEvalTransform::is_identity));
	}

	#[test]
	fn typewriter_reveals_characters_in_order() {
		let text = with_preset("abcd", TextAnimatorPreset::Typewriter);
		assert_eq!(opacities(&run(&text, 0.0).1), vec![0.0; 4]);
		assert_eq!(opacities(&run(&text, 0.5).1), vec![1.0, 1.0, 0.0, 0.0]);
		assert_eq!(opacities(&run(&text, 1.0).1), vec![1.0; 4]);

		// Spaces are not counted: "ab cd" at half time shows "ab".
		let spaced = with_preset("ab cd", TextAnimatorPreset::Typewriter);
		assert_eq!(opacities(&run(&spaced, 0.5).1), vec![1.0, 1.0, 1.0, 0.0, 0.0]);
	}

	#[test]
	fn scale_pop_grows_characters_in_order() {
		let text = with_preset("abcd", TextAnimatorPreset::ScalePop);
		let (_, start) = run(&text, 0.0);
		assert!(
			start
				.iter()
				.all(|transform| transform.scale == [0.0, 0.0] && transform.opacity == 0.0)
		);
		let (_, middle) = run(&text, 0.5);
		let scales: Vec<f32> = middle.iter().map(|transform| transform.scale[0]).collect();
		assert_eq!(scales[0], 1.0);
		assert!(scales.windows(2).all(|pair| pair[0] >= pair[1]), "{scales:?}");
		assert!(scales[3] < 1.0);
		let (_, end) = run(&text, 1.0);
		assert!(end.iter().all(GlyphEvalTransform::is_identity));
	}

	#[test]
	fn tracking_expand_opens_up_over_time() {
		let text = with_preset("abcd", TextAnimatorPreset::TrackingExpand);
		let last_offset = |time| run(&text, time).1[3].tracking_offset[0];
		assert_eq!(last_offset(0.0), 0.0);
		let middle = last_offset(0.5);
		let end = last_offset(1.0);
		assert!(middle > 0.0 && middle < end, "{middle} / {end}");
		assert!(close(end, 3.0 * 200.0 / 1000.0 * EM));
		let (_, clusters) = run(&text, 1.0);
		assert!(clusters.iter().all(|transform| close(transform.tracking_px, 9.6)));
	}
}
