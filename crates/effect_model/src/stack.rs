//! An ordered, id-addressed list of effects.

use std::ops::Deref;

use crate::effect::{EffectKind, EvaluatedEffect, LayerEffect};

/// Effects applied top to bottom to whatever they are attached to (a layer, a text span or a
/// glyph). Ids are unique within the stack and stable across reordering.
///
/// Serializes as the plain list of its effects, so a stack reads back what a `Vec` of
/// [`LayerEffect`]s wrote and an absent stack (`#[serde(default)]`) reads as empty.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct EffectStack {
	effects: Vec<LayerEffect>,
}

impl Deref for EffectStack {
	type Target = [LayerEffect];

	fn deref(&self) -> &[LayerEffect] {
		&self.effects
	}
}

impl FromIterator<LayerEffect> for EffectStack {
	fn from_iter<I: IntoIterator<Item = LayerEffect>>(iter: I) -> Self {
		Self {
			effects: iter.into_iter().collect(),
		}
	}
}

impl<'a> IntoIterator for &'a EffectStack {
	type Item = &'a LayerEffect;
	type IntoIter = std::slice::Iter<'a, LayerEffect>;

	fn into_iter(self) -> Self::IntoIter {
		self.effects.iter()
	}
}

impl EffectStack {
	pub const fn new() -> Self {
		Self { effects: Vec::new() }
	}

	pub fn is_empty(&self) -> bool {
		self.effects.is_empty()
	}

	/// Appends `kind` with its default values. Returns the new effect's id.
	pub fn add(&mut self, kind: EffectKind) -> u32 {
		let id = next_free_id(self.effects.iter().map(|effect| effect.id));
		self.effects.push(LayerEffect::new(id, kind));
		id
	}

	pub fn get(&self, id: u32) -> Option<&LayerEffect> {
		self.effects.iter().find(|effect| effect.id == id)
	}

	pub fn get_mut(&mut self, id: u32) -> Option<&mut LayerEffect> {
		self.effects.iter_mut().find(|effect| effect.id == id)
	}

	pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, LayerEffect> {
		self.effects.iter_mut()
	}

	/// Removes an effect. Returns `false` when it does not exist.
	pub fn remove(&mut self, id: u32) -> bool {
		let before = self.effects.len();
		self.effects.retain(|effect| effect.id != id);
		self.effects.len() != before
	}

	/// Removes every effect.
	pub fn clear(&mut self) {
		self.effects.clear();
	}

	/// Moves an effect one step up (earlier) or down the stack.
	pub fn move_by_one(&mut self, id: u32, up: bool) -> bool {
		let Some(index) = self.effects.iter().position(|effect| effect.id == id) else {
			return false;
		};
		let target = if up { index.checked_sub(1) } else { Some(index + 1) };
		match target {
			Some(target) if target < self.effects.len() => {
				self.effects.swap(index, target);
				true
			}
			_ => false,
		}
	}

	/// Enabled effects evaluated at `time`, in stack order.
	pub fn evaluate(&self, time: f32) -> Vec<EvaluatedEffect> {
		self.effects
			.iter()
			.filter(|effect| effect.enabled)
			.map(|effect| effect.evaluate(time))
			.collect()
	}

	/// Whether any effect is enabled (an all-disabled stack renders like an empty one).
	pub fn has_enabled(&self) -> bool {
		self.effects.iter().any(|effect| effect.enabled)
	}

	/// Moves every key by `delta` seconds.
	pub fn shift(&mut self, delta: f32) {
		for effect in &mut self.effects {
			effect.shift(delta);
		}
	}

	/// Times of every key (unsorted, may repeat).
	pub fn key_times(&self) -> impl Iterator<Item = f32> + '_ {
		self.effects.iter().flat_map(LayerEffect::key_times)
	}

	/// Easy Ease every key on `time` (all keys when `None`). Returns the count.
	pub fn easy_ease(&mut self, time: Option<f32>) -> usize {
		self.effects.iter_mut().map(|effect| effect.easy_ease(time)).sum()
	}
}

/// One past the largest id in `ids`, or the lowest unused id once that would overflow `u32`.
fn next_free_id(ids: impl Iterator<Item = u32> + Clone) -> u32 {
	match ids.clone().max() {
		None => 0,
		Some(max) => max.checked_add(1).unwrap_or_else(|| {
			let used: std::collections::HashSet<u32> = ids.collect();
			(0..u32::MAX).find(|id| !used.contains(id)).unwrap_or(u32::MAX)
		}),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn ids_stay_unique_and_stable_across_edits() {
		let mut stack = EffectStack::new();
		let blur = stack.add(EffectKind::GaussianBlur);
		let glow = stack.add(EffectKind::Glow);
		assert_ne!(blur, glow);
		assert!(stack.move_by_one(glow, true));
		assert_eq!(stack.iter().map(|effect| effect.id).collect::<Vec<_>>(), [glow, blur]);
		assert!(!stack.move_by_one(glow, true), "already on top");
		assert!(stack.remove(blur));
		assert!(!stack.remove(blur));
		assert_eq!(stack.get(glow).map(|effect| effect.kind), Some(EffectKind::Glow));
		let next = stack.add(EffectKind::Invert);
		assert_ne!(next, glow);
	}

	#[test]
	fn disabled_effects_are_not_evaluated() {
		let mut stack = EffectStack::new();
		let blur = stack.add(EffectKind::GaussianBlur);
		stack.add(EffectKind::Invert);
		stack.get_mut(blur).unwrap().enabled = false;
		assert!(stack.has_enabled());
		let evaluated = stack.evaluate(0.0);
		assert_eq!(
			evaluated.iter().map(|effect| effect.kind).collect::<Vec<_>>(),
			[EffectKind::Invert]
		);
	}

	#[test]
	fn serializes_as_the_plain_effect_list() {
		let mut stack = EffectStack::new();
		stack.add(EffectKind::Tint);
		let json = serde_json::to_string(&stack).unwrap();
		let list: Vec<LayerEffect> = serde_json::from_str(&json).unwrap();
		assert_eq!(list.as_slice(), &*stack);
		assert_eq!(serde_json::from_str::<EffectStack>("[]").unwrap(), EffectStack::new());
	}
}
