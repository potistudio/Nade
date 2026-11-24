//! Viewer overlay: guides, selection gizmo and all pointer
//! input of the viewer (tools, pan, zoom). Drawn on top of the video shader.

mod drag;
mod draw;
mod hit_test;
mod layer_box;
mod program;
mod text_edit;

use crate::tool::Tool;
use crate::widgets::viewport::Viewport;
use iced::time::{Duration, Instant};
use iced::{Point, Size, Vector, keyboard};
use nade_core::{Affine, InstanceId};

pub use layer_box::LayerBox;
pub use text_edit::InlineTextOverlay;

const SCROLL_LINE_PX: f32 = 20.0;
const WHEEL_ZOOM_SPEED: f32 = 0.01;
const CLICK_ZOOM_FACTOR: f32 = 1.5;
/// Extra hit area around layer bounds (screen px).
const HIT_SLOP: f32 = 4.0;
const HANDLE_SIZE: f32 = 6.0;
/// Grab radius of a scale handle (screen px).
const HANDLE_HIT: f32 = 6.0;
/// Both sides a text-tool drag must reach for the box to become an area text (comp px).
const TEXT_AREA_MIN_SIDE: f32 = 16.0;
/// Drag distance that counts as a box even when one side is short (comp px).
const TEXT_AREA_DIAGONAL: f32 = 20.0;
/// Longest gap between the presses of a double click.
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(400);
/// Farthest the second press of a double click may land from the first (screen px).
const DOUBLE_CLICK_DISTANCE: f32 = 6.0;
/// Scale handles in units of the half size: corners, then edge midpoints.
const HANDLES: [[f32; 2]; 8] = [
	[-1.0, -1.0],
	[1.0, -1.0],
	[1.0, 1.0],
	[-1.0, 1.0],
	[0.0, -1.0],
	[1.0, 0.0],
	[0.0, 1.0],
	[-1.0, 0.0],
];

#[derive(Debug, Clone)]
pub struct ViewerOverlay {
	pub frame: Size,
	pub zoom: f32,
	pub offset: Vector,
	pub tool: Tool,
	/// Visible layers, back to front.
	pub layers: Vec<LayerBox>,
	pub selected: Option<InstanceId>,
	pub show_grid: bool,
	pub show_safe_areas: bool,
	/// Text layer being edited inline (caret, selection, IME composition).
	pub text_edit: Option<InlineTextOverlay>,
}

#[derive(Debug, Clone, Copy)]
enum Drag {
	Pan {
		last: Point,
	},
	Move {
		last: [f32; 2],
	},
	Rotate {
		center: Point,
		last_angle: f32,
	},
	/// Scale handle drag; everything is measured against the layer as it was
	/// when the drag started.
	Scale {
		handle: [f32; 2],
		local: [f32; 2],
		inverse: Affine,
		anchor: [f32; 2],
		scale: [f32; 2],
	},
	Anchor {
		last: [f32; 2],
	},
	/// Text tool press / drag: the rubber-band area box, in comp space.
	CreateTextArea {
		start: [f32; 2],
		current: [f32; 2],
	},
	/// Press / drag on the edited text: selects text (comp → layer space of the drag start).
	SelectText {
		inverse: Affine,
	},
	/// Area box handle drag while editing inline; measured against the box at drag start.
	ResizeArea {
		handle: [f32; 2],
		matrix: Affine,
		inverse: Affine,
		parent: Affine,
		center: [f32; 2],
		half: [f32; 2],
		/// Box center displacement already sent as position offsets (layer space at start).
		applied: [f32; 2],
	},
}

#[derive(Debug, Default)]
pub struct OverlayState {
	modifiers: keyboard::Modifiers,
	drag: Option<Drag>,
	/// 最後に通知したビューアのサイズ
	reported_size: Option<Size>,
	/// Time and position of the last left press (double-click detection).
	last_click: Option<(Instant, Point)>,
}

impl OverlayState {
	/// Records a left press and returns whether it completes a double click. A double click
	/// consumes both presses, so a third quick press starts over.
	fn register_click(&mut self, now: Instant, point: Point) -> bool {
		let double = self.last_click.is_some_and(|(time, last)| {
			now.saturating_duration_since(time) <= DOUBLE_CLICK_INTERVAL
				&& last.distance(point) <= DOUBLE_CLICK_DISTANCE
		});
		self.last_click = if double { None } else { Some((now, point)) };
		double
	}
}

impl ViewerOverlay {
	fn viewport(&self, size: Size) -> Viewport {
		Viewport::new(size, self.frame, self.zoom, self.offset)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_core::Transform;

	fn layer(rotation: f32) -> LayerBox {
		let transform = Transform {
			position: [100.0, 50.0, 0.0],
			rotation: [0.0, 0.0, rotation],
			..Transform::default()
		};
		LayerBox {
			id: InstanceId::new(0),
			matrix: transform.local_matrix(),
			parent: Affine::IDENTITY,
			size: [80.0, 20.0],
			bounds_offset: [0.0, 0.0],
			anchor: [0.0, 0.0],
			scale: [1.0, 1.0],
			is_text: false,
			is_area_text: false,
		}
	}

	#[test]
	fn double_clicks_need_time_and_distance() {
		let mut state = OverlayState::default();
		let start = Instant::now();
		assert!(!state.register_click(start, Point::new(10.0, 10.0)));
		assert!(state.register_click(start + Duration::from_millis(200), Point::new(13.0, 12.0)));
		// A double click consumes both presses.
		assert!(!state.register_click(start + Duration::from_millis(300), Point::new(13.0, 12.0)));
		// Too slow.
		assert!(!state.register_click(start + Duration::from_millis(900), Point::new(13.0, 12.0)));
		// Too far.
		assert!(!state.register_click(start + Duration::from_millis(1000), Point::new(30.0, 12.0)));
	}

	#[test]
	fn hit_testing_respects_rotation() {
		assert!(layer(0.0).contains([135.0, 50.0], 0.0));
		assert!(!layer(90.0).contains([135.0, 50.0], 0.0));
		assert!(layer(90.0).contains([100.0, 85.0], 0.0));
	}

	#[test]
	fn offset_bounds_move_hit_testing_and_handles() {
		// Left-aligned text: the box starts at the layer origin and runs right.
		let text = LayerBox {
			bounds_offset: [40.0, 0.0],
			..layer(0.0)
		};
		assert!(text.contains([175.0, 50.0], 0.0));
		assert!(!text.contains([95.0, 50.0], 0.0));
		assert_eq!(text.handle_local([-1.0, -1.0]), [0.0, -10.0]);
		assert_eq!(text.handle_local([1.0, 0.0]), [80.0, 0.0]);
		assert_eq!(text.corners()[0], [100.0, 40.0]);
		assert_eq!(text.corners()[2], [180.0, 60.0]);

		// Rotation pivots on the layer origin, not on the box center.
		let rotated = LayerBox {
			bounds_offset: [40.0, 0.0],
			..layer(90.0)
		};
		assert!(rotated.contains([100.0, 125.0], 0.0));
		assert!(!rotated.contains([100.0, 45.0], 0.5));
	}

	#[test]
	fn empty_layers_hit_near_anchor() {
		let empty = LayerBox {
			size: [0.0, 0.0],
			..layer(0.0)
		};
		assert!(empty.contains([103.0, 52.0], 4.0));
		assert!(!empty.contains([130.0, 50.0], 4.0));
	}

	#[test]
	fn moves_are_converted_into_parent_space() {
		let child = LayerBox {
			parent: Affine::rotate(90.0).then_apply(Affine::scale(2.0, 2.0)),
			..layer(0.0)
		};
		// 画面で右へ 10 → 親空間（90° 回転・2 倍）では下へ 5
		let [x, y] = ViewerOverlay::to_parent(&child, [10.0, 0.0]);
		assert!(x.abs() < 1e-4 && (y + 5.0).abs() < 1e-4, "({x}, {y})");
	}
}
