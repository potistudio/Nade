//! アプリケーション状態の補助型と、ドラッグ中のキー移動。

use nade_core::AssetId;
use nade_domain::{Instance, InstanceKey};
use nade_timeline_panel::{TimelineInteraction, TimelineModel, TimelineTrack};

/// タイムラインパネル状態
pub(super) struct TimelinePanelState {
	pub(super) state: TimelineInteraction,
	pub(super) model: TimelineModel,
}

impl Default for TimelinePanelState {
	fn default() -> Self {
		let mut model = TimelineModel::new();
		model.add_track(TimelineTrack::new("Video 1"));

		Self {
			state: TimelineInteraction::new(),
			model,
		}
	}
}

/// Pointer travel before a pressed asset row turns into a drag.
pub(super) const ASSET_DRAG_THRESHOLD: f32 = 4.0;

/// Wait after a dropped file for the rest of the same drop (each file arrives
/// as its own event), so a dropped image sequence imports as one asset.
pub(super) const DROP_SETTLE: std::time::Duration = std::time::Duration::from_millis(80);

/// A media asset row being pressed, and dragged once it moved far enough.
#[derive(Debug, Clone, Copy)]
pub(super) struct AssetDrag {
	pub(super) asset: AssetId,
	/// Pass row of a multi-layer OpenEXR asset; `None` places the default.
	pub(super) pass: Option<usize>,
	pub(super) origin: iced::Point,
	pub(super) position: iced::Point,
	pub(super) active: bool,
}

/// Track a dropped asset goes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TrackPlacement {
	pub(super) track: usize,
	/// Open a new track at `track` first (the slot there is taken).
	pub(super) insert: bool,
}

/// Where a dragged asset would land on the timeline right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct AssetDrop {
	pub(super) start: f32,
	pub(super) duration: f32,
	pub(super) placement: TrackPlacement,
}

/// Keys being dragged on the timeline, pinned when the drag starts.
pub(super) struct KeyDragSession {
	pub(super) clip_id: usize,
	pub(super) origin: f32,
	/// Every key (transform, effect, text property, source text and animator) that sat on
	/// `origin` when the drag started.
	pub(super) keys: Vec<InstanceKey>,
}

/// Moves every pinned key of a drag to `time`. Keys keep their value and are clamped between
/// their neighbours, so the pinned handles keep following the pointer for the whole drag.
pub(super) fn move_pinned_keys(layer: &mut Instance, keys: &[InstanceKey], time: f32) {
	for key in keys {
		layer.move_key(*key, time);
	}
}

#[cfg(test)]
mod tests {
	use super::move_pinned_keys;
	use nade_core::{InstanceId, NodeId};
	use nade_domain::{Instance, InstanceContent, InstanceKey, TransformProperty};
	use nade_typography::{TextAnimatorPreset, TextDocument};

	/// A timeline key drag pins every key at the origin, so text property, source text and
	/// animator keys move with the transform keys.
	#[test]
	fn timeline_key_drag_moves_text_keys() {
		let mut layer = Instance::new(InstanceId::new(0), NodeId::new(0), "Title", 0.0, 5.0);
		let mut document = TextDocument::new("Hi");
		document.animation.font_size.add_key(1.0, 24.0);
		document.animation.font_size.add_key(3.0, 48.0);
		document.source_text.add_key(1.0, "Hello", Vec::new());
		let mut animator = TextAnimatorPreset::FadeUp.build(0);
		animator.shift_times(1.0);
		document.add_animator(animator);
		layer.set_content(InstanceContent::from_text_document(document));
		layer.toggle_key_at(TransformProperty::Opacity, 1.0);

		let pinned = layer.keys_at(1.0);
		let text_keys = pinned.iter().filter(|key| matches!(key, InstanceKey::Text(_))).count();
		assert_eq!(text_keys, 3, "font size, source text and animator key");
		assert!(pinned.iter().any(|key| matches!(
			key,
			InstanceKey::Transform {
				property: TransformProperty::Opacity,
				..
			}
		)));

		// Like the timeline drag: the pinned handles follow the pointer.
		for time in [1.5, 1.25] {
			move_pinned_keys(&mut layer, &pinned, time);
		}

		let mut times: Vec<f32> = layer.key_times().collect();
		times.sort_by(f32::total_cmp);
		times.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
		assert_eq!(times, vec![1.25, 2.0, 3.0]);

		let document = layer.content().as_text_document().expect("text layer");
		assert_eq!(document.source_text.keys[0].time, 1.25);
		assert_eq!(document.source_text.keys[0].text, "Hello");
		assert_eq!(document.animation.font_size.keys()[0].time, 1.25);
		assert_eq!(document.animators[0].selector.offset_curve.keys()[0].time, 1.25);
		assert_eq!(layer.animation.curve(TransformProperty::Opacity).keys()[0].time, 1.25);
		// Moving keys never changes their values.
		assert_eq!(document.animation.font_size.keys()[0].value, 24.0);
	}
}
