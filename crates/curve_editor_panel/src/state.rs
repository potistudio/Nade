//! View, selection and drag state, and the screen / curve mapping.

use crate::HIT_RADIUS;
use crate::helpers::distance;
use crate::message::{CurveCanvasEvent, CurveEditorMessage, CurveEditorUpdate};
use iced::{Point, Size, Vector, mouse};
use nade_core::{AnimationCurve, HandleSide, Transform};
use nade_domain::{TransformAnimation, TransformProperty};

#[derive(Debug, Clone)]
pub(crate) enum DragState {
	Key(u64),
	Handle(u64, HandleSide),
	Playhead,
	Pan(Point),
}

/// View and selection state. Animation data remains in the domain model.
#[derive(Debug, Clone)]
pub struct CurveEditorState {
	pub selected_property: TransformProperty,
	pub selected_key: Option<u64>,
	pub(crate) x_scale: f32,
	pub(crate) y_scale: f32,
	offset: Vector,
	viewport: Size,
	drag: Option<DragState>,
}

impl Default for CurveEditorState {
	fn default() -> Self {
		Self {
			selected_property: TransformProperty::PositionX,
			selected_key: None,
			x_scale: 100.0,
			y_scale: 1.0,
			offset: Vector::new(20.0, 0.0),
			viewport: Size::new(800.0, 360.0),
			drag: None,
		}
	}
}

impl CurveEditorState {
	pub fn apply_message(
		&mut self,
		animation: &mut TransformAnimation,
		base: &Transform,
		message: CurveEditorMessage,
		current_time: f32,
	) -> CurveEditorUpdate {
		let mut update = CurveEditorUpdate::default();
		match message {
			CurveEditorMessage::SelectProperty(property) => {
				self.selected_property = property;
				self.selected_key = None;
			}
			CurveEditorMessage::AddKey => {
				let curve = animation.curve_mut(self.selected_property);
				let value = curve.evaluate(self.selected_property.value(base), current_time);
				self.selected_key = Some(curve.add_key(current_time, value));
				update.curve_changed = true;
			}
			CurveEditorMessage::DeleteSelected => {
				if let Some(id) = self.selected_key.take() {
					update.curve_changed = animation.curve_mut(self.selected_property).remove_key(id);
				}
			}
			CurveEditorMessage::SetInterpolation(interpolation) => {
				if let Some(id) = self.selected_key {
					update.curve_changed = animation
						.curve_mut(self.selected_property)
						.set_interpolation(id, interpolation);
				}
			}
			CurveEditorMessage::FrameAll => self.frame_all(animation),
			CurveEditorMessage::CanvasEvent(event) => {
				update = self.apply_canvas_event(animation, event, current_time);
			}
		}
		update
	}

	fn apply_canvas_event(
		&mut self,
		animation: &mut TransformAnimation,
		event: CurveCanvasEvent,
		current_time: f32,
	) -> CurveEditorUpdate {
		let mut update = CurveEditorUpdate::default();
		match event {
			CurveCanvasEvent::MousePressed {
				position,
				button,
				bounds,
			} => {
				self.viewport = bounds;
				match button {
					mouse::Button::Middle => self.drag = Some(DragState::Pan(position)),
					mouse::Button::Left => {
						let curve = animation.curve(self.selected_property);
						if let Some((id, side)) = self.hit_handle(curve, position) {
							self.selected_key = Some(id);
							self.drag = Some(DragState::Handle(id, side));
						} else if let Some(id) = self.hit_key(curve, position) {
							self.selected_key = Some(id);
							self.drag = Some(DragState::Key(id));
						} else if (self.time_to_x(current_time) - position.x).abs() <= HIT_RADIUS {
							self.drag = Some(DragState::Playhead);
						} else {
							self.selected_key = None;
							let time = self.x_to_time(position.x).max(0.0);
							self.drag = Some(DragState::Playhead);
							update.playhead_time = Some(time);
						}
					}
					_ => {}
				}
			}
			CurveCanvasEvent::MouseReleased(button) => {
				let ends_drag = matches!(
					(button, &self.drag),
					(
						mouse::Button::Left,
						Some(DragState::Key(_) | DragState::Handle(_, _) | DragState::Playhead)
					) | (mouse::Button::Middle, Some(DragState::Pan(_)))
				);
				if ends_drag {
					self.drag = None;
				}
			}
			CurveCanvasEvent::MouseMoved { position, bounds } => {
				self.viewport = bounds;
				match self.drag.clone() {
					Some(DragState::Key(id)) => {
						let [time, value] = self.screen_to_curve(position);
						update.curve_changed =
							animation
								.curve_mut(self.selected_property)
								.set_key(id, time.max(0.0), value);
					}
					Some(DragState::Handle(id, side)) => {
						let [time, value] = self.screen_to_curve(position);
						update.curve_changed = animation
							.curve_mut(self.selected_property)
							.set_handle(id, side, time, value);
					}
					Some(DragState::Playhead) => {
						update.playhead_time = Some(self.x_to_time(position.x).max(0.0));
					}
					Some(DragState::Pan(previous)) => {
						self.offset.x += position.x - previous.x;
						self.offset.y += position.y - previous.y;
						self.drag = Some(DragState::Pan(position));
					}
					None => {}
				}
			}
			CurveCanvasEvent::MouseWheelScrolled {
				position,
				delta,
				bounds,
			} => {
				self.viewport = bounds;
				let amount = match delta {
					mouse::ScrollDelta::Lines { y, .. } => y,
					mouse::ScrollDelta::Pixels { y, .. } => y / 30.0,
				};
				self.zoom_at(position, amount);
			}
			CurveCanvasEvent::DeletePressed => {
				if let Some(id) = self.selected_key.take() {
					update.curve_changed = animation.curve_mut(self.selected_property).remove_key(id);
				}
			}
		}
		update
	}

	fn frame_all(&mut self, animation: &TransformAnimation) {
		let mut bounds: Option<([f32; 2], [f32; 2])> = None;
		for property in TransformProperty::ALL {
			if let Some((min, max)) = animation.curve(property).bounds() {
				bounds = Some(match bounds {
					Some((all_min, all_max)) => (
						[all_min[0].min(min[0]), all_min[1].min(min[1])],
						[all_max[0].max(max[0]), all_max[1].max(max[1])],
					),
					None => (min, max),
				});
			}
		}
		let Some((min, max)) = bounds else {
			return;
		};
		let width = (self.viewport.width - 40.0).max(100.0);
		let height = (self.viewport.height - 40.0).max(100.0);
		self.x_scale = (width / (max[0] - min[0]).max(1.0)).clamp(10.0, 1000.0);
		self.y_scale = (height / (max[1] - min[1]).max(1.0)).clamp(0.01, 1000.0);
		self.offset.x = 20.0 - min[0] * self.x_scale;
		self.offset.y = (min[1] + max[1]) * 0.5 * self.y_scale;
	}

	fn zoom_at(&mut self, cursor: Point, amount: f32) {
		let before = self.screen_to_curve(cursor);
		let factor = (1.0 + amount * 0.12).clamp(0.25, 4.0);
		self.x_scale = (self.x_scale * factor).clamp(5.0, 5000.0);
		self.y_scale = (self.y_scale * factor).clamp(0.005, 5000.0);
		let after = self.curve_to_screen(before[0], before[1]);
		self.offset.x += cursor.x - after.x;
		self.offset.y += cursor.y - after.y;
	}

	pub(crate) fn time_to_x(&self, time: f32) -> f32 {
		time * self.x_scale + self.offset.x
	}

	pub(crate) fn x_to_time(&self, x: f32) -> f32 {
		(x - self.offset.x) / self.x_scale
	}

	pub(crate) fn curve_to_screen(&self, time: f32, value: f32) -> Point {
		Point::new(
			self.time_to_x(time),
			self.viewport.height * 0.5 + self.offset.y - value * self.y_scale,
		)
	}

	pub(crate) fn screen_to_curve(&self, point: Point) -> [f32; 2] {
		[
			self.x_to_time(point.x),
			(self.viewport.height * 0.5 + self.offset.y - point.y) / self.y_scale,
		]
	}

	fn hit_key(&self, curve: &AnimationCurve, point: Point) -> Option<u64> {
		curve
			.keys()
			.iter()
			.find(|key| distance(self.curve_to_screen(key.time, key.value), point) <= HIT_RADIUS)
			.map(|key| key.id)
	}

	fn hit_handle(&self, curve: &AnimationCurve, point: Point) -> Option<(u64, HandleSide)> {
		let id = self.selected_key?;
		let key = curve.key(id)?;
		[HandleSide::Left, HandleSide::Right].into_iter().find_map(|side| {
			let handle = key.handle_position(side);
			(distance(self.curve_to_screen(handle[0], handle[1]), point) <= HIT_RADIUS).then_some((id, side))
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_core::Interpolation;

	/// Canvas size matching the default viewport.
	const VIEW: Size = Size {
		width: 800.0,
		height: 360.0,
	};

	fn message(
		state: &mut CurveEditorState,
		animation: &mut TransformAnimation,
		message: CurveEditorMessage,
		current_time: f32,
	) -> CurveEditorUpdate {
		state.apply_message(animation, &Transform::default(), message, current_time)
	}

	fn canvas(
		state: &mut CurveEditorState,
		animation: &mut TransformAnimation,
		event: CurveCanvasEvent,
		current_time: f32,
	) -> CurveEditorUpdate {
		message(state, animation, CurveEditorMessage::CanvasEvent(event), current_time)
	}

	fn press(
		state: &mut CurveEditorState,
		animation: &mut TransformAnimation,
		position: Point,
		button: mouse::Button,
	) -> CurveEditorUpdate {
		canvas(
			state,
			animation,
			CurveCanvasEvent::MousePressed {
				position,
				button,
				bounds: VIEW,
			},
			0.0,
		)
	}

	fn move_to(state: &mut CurveEditorState, animation: &mut TransformAnimation, position: Point) -> CurveEditorUpdate {
		canvas(
			state,
			animation,
			CurveCanvasEvent::MouseMoved { position, bounds: VIEW },
			0.0,
		)
	}

	fn release(state: &mut CurveEditorState, animation: &mut TransformAnimation, button: mouse::Button) {
		canvas(state, animation, CurveCanvasEvent::MouseReleased(button), 0.0);
	}

	fn wheel(state: &mut CurveEditorState, position: Point, delta: mouse::ScrollDelta) {
		canvas(
			state,
			&mut TransformAnimation::default(),
			CurveCanvasEvent::MouseWheelScrolled {
				position,
				delta,
				bounds: VIEW,
			},
			0.0,
		);
	}

	/// Animation whose Position X curve has the given `(time, value)` keys, with their ids.
	fn position_x_keys(keys: &[(f32, f32)]) -> (TransformAnimation, Vec<u64>) {
		let mut animation = TransformAnimation::default();
		let curve = animation.curve_mut(TransformProperty::PositionX);
		let ids = keys.iter().map(|&(time, value)| curve.add_key(time, value)).collect();
		(animation, ids)
	}

	fn key(animation: &TransformAnimation, id: u64) -> nade_core::Keyframe {
		*animation
			.curve(TransformProperty::PositionX)
			.key(id)
			.expect("key exists")
	}

	fn assert_close(actual: f32, expected: f32) {
		assert!((actual - expected).abs() < 1e-3, "expected {expected}, got {actual}");
	}

	/// Switching channels drops the key selection of the previous channel.
	#[test]
	fn select_property_switches_channel_and_clears_the_selected_key() {
		let mut state = CurveEditorState::default();
		let mut animation = TransformAnimation::default();
		state.selected_key = Some(3);

		let update = message(
			&mut state,
			&mut animation,
			CurveEditorMessage::SelectProperty(TransformProperty::Opacity),
			0.0,
		);
		assert_eq!(state.selected_property, TransformProperty::Opacity);
		assert_eq!(state.selected_key, None);
		assert!(!update.curve_changed);
	}

	/// Add Key keys the selected channel at the playhead with the base value
	/// when the curve is empty, and selects the new key.
	#[test]
	fn add_key_uses_the_base_value_on_an_empty_curve() {
		let mut state = CurveEditorState::default();
		let mut animation = TransformAnimation::default();
		let base = Transform {
			position: [50.0, 0.0, 0.0],
			..Transform::default()
		};

		let update = state.apply_message(&mut animation, &base, CurveEditorMessage::AddKey, 1.5);
		assert!(update.curve_changed);
		let keys = animation.curve(TransformProperty::PositionX).keys();
		assert_eq!(keys.len(), 1);
		assert_eq!((keys[0].time, keys[0].value), (1.5, 50.0));
		assert_eq!(state.selected_key, Some(keys[0].id));
		assert!(animation.curve(TransformProperty::Opacity).is_empty());
	}

	/// On an animated channel, Add Key bakes the curve's current value.
	#[test]
	fn add_key_bakes_the_evaluated_curve_value() {
		let mut state = CurveEditorState::default();
		let (mut animation, ids) = position_x_keys(&[(0.0, 10.0), (2.0, 20.0)]);
		animation
			.curve_mut(TransformProperty::PositionX)
			.set_interpolation(ids[0], Interpolation::Linear);

		message(&mut state, &mut animation, CurveEditorMessage::AddKey, 1.0);
		let id = state.selected_key.expect("new key is selected");
		assert!(!ids.contains(&id));
		let added = key(&animation, id);
		assert_eq!(added.time, 1.0);
		assert_close(added.value, 15.0);
		assert_eq!(animation.curve(TransformProperty::PositionX).keys().len(), 3);
	}

	/// Delete removes only the selected key and clears the selection; without a
	/// selection it changes nothing. The canvas Delete key behaves the same.
	#[test]
	fn delete_removes_the_selected_key_only() {
		let mut state = CurveEditorState::default();
		let (mut animation, ids) = position_x_keys(&[(1.0, 50.0), (2.0, 60.0), (3.0, 70.0)]);

		state.selected_key = Some(ids[1]);
		let update = message(&mut state, &mut animation, CurveEditorMessage::DeleteSelected, 0.0);
		assert!(update.curve_changed);
		assert_eq!(state.selected_key, None);
		let remaining: Vec<u64> = animation
			.curve(TransformProperty::PositionX)
			.keys()
			.iter()
			.map(|key| key.id)
			.collect();
		assert_eq!(remaining, vec![ids[0], ids[2]]);

		let update = message(&mut state, &mut animation, CurveEditorMessage::DeleteSelected, 0.0);
		assert!(!update.curve_changed);
		assert_eq!(animation.curve(TransformProperty::PositionX).keys().len(), 2);

		state.selected_key = Some(ids[0]);
		let update = canvas(&mut state, &mut animation, CurveCanvasEvent::DeletePressed, 0.0);
		assert!(update.curve_changed);
		assert_eq!(state.selected_key, None);
		assert_eq!(animation.curve(TransformProperty::PositionX).keys().len(), 1);

		let update = canvas(&mut state, &mut animation, CurveCanvasEvent::DeletePressed, 0.0);
		assert!(!update.curve_changed);
	}

	/// Interpolation changes apply to the selected key and need a selection.
	#[test]
	fn set_interpolation_applies_to_the_selected_key() {
		let mut state = CurveEditorState::default();
		let (mut animation, ids) = position_x_keys(&[(1.0, 50.0), (2.0, 60.0)]);

		let update = message(
			&mut state,
			&mut animation,
			CurveEditorMessage::SetInterpolation(Interpolation::Hold),
			0.0,
		);
		assert!(!update.curve_changed);
		assert_eq!(key(&animation, ids[0]).interpolation, Interpolation::Bezier);

		state.selected_key = Some(ids[1]);
		let update = message(
			&mut state,
			&mut animation,
			CurveEditorMessage::SetInterpolation(Interpolation::Hold),
			0.0,
		);
		assert!(update.curve_changed);
		assert_eq!(key(&animation, ids[1]).interpolation, Interpolation::Hold);
		assert_eq!(key(&animation, ids[0]).interpolation, Interpolation::Bezier);
		assert_eq!(state.selected_key, Some(ids[1]));
	}

	/// Pressing on a key selects it; dragging moves it in time and value (never
	/// before zero); releasing the left button ends the drag.
	#[test]
	fn key_drag_selects_moves_and_ends_on_release() {
		let mut state = CurveEditorState::default();
		let (mut animation, ids) = position_x_keys(&[(1.0, 50.0)]);

		let on_key = state.curve_to_screen(1.0, 50.0);
		let pressed = press(
			&mut state,
			&mut animation,
			Point::new(on_key.x + 1.0, on_key.y + 1.0),
			mouse::Button::Left,
		);
		assert_eq!(state.selected_key, Some(ids[0]));
		assert_eq!(pressed.playhead_time, None);
		assert!(!pressed.curve_changed);

		let target = state.curve_to_screen(2.0, 80.0);
		let moved = move_to(&mut state, &mut animation, target);
		assert!(moved.curve_changed);
		assert_eq!(moved.playhead_time, None);
		let dragged = key(&animation, ids[0]);
		assert_close(dragged.time, 2.0);
		assert_close(dragged.value, 80.0);

		move_to(&mut state, &mut animation, Point::new(0.0, target.y));
		assert_eq!(key(&animation, ids[0]).time, 0.0);

		// Releasing another button does not end a left-button drag.
		release(&mut state, &mut animation, mouse::Button::Middle);
		assert!(move_to(&mut state, &mut animation, target).curve_changed);

		release(&mut state, &mut animation, mouse::Button::Left);
		let elsewhere = state.curve_to_screen(4.0, 10.0);
		let after = move_to(&mut state, &mut animation, elsewhere);
		assert!(!after.curve_changed);
		assert_close(key(&animation, ids[0]).time, 2.0);
		assert_eq!(state.selected_key, Some(ids[0]));
	}

	/// The Bezier handles of the selected key can be grabbed and dragged.
	#[test]
	fn handle_drag_moves_the_selected_keys_handle() {
		let mut state = CurveEditorState::default();
		let (mut animation, ids) = position_x_keys(&[(1.0, 50.0), (2.0, 50.0)]);

		let on_key = state.curve_to_screen(1.0, 50.0);
		press(&mut state, &mut animation, on_key, mouse::Button::Left);
		release(&mut state, &mut animation, mouse::Button::Left);
		assert_eq!(state.selected_key, Some(ids[0]));

		let [handle_time, handle_value] = key(&animation, ids[0]).handle_position(HandleSide::Right);
		let on_handle = state.curve_to_screen(handle_time, handle_value);
		let pressed = press(&mut state, &mut animation, on_handle, mouse::Button::Left);
		assert_eq!(pressed.playhead_time, None);
		assert_eq!(state.selected_key, Some(ids[0]));

		let target = state.curve_to_screen(1.5, 70.0);
		let moved = move_to(&mut state, &mut animation, target);
		assert!(moved.curve_changed);
		let handled = key(&animation, ids[0]);
		assert_close(handled.right_handle[0], 0.5);
		assert_close(handled.right_handle[1], 20.0);
		assert_eq!((handled.time, handled.value), (1.0, 50.0));
	}

	/// Handles of an unselected key are not hit; the press seeks the playhead instead.
	#[test]
	fn handles_of_unselected_keys_are_not_grabbable() {
		let mut state = CurveEditorState::default();
		let (mut animation, ids) = position_x_keys(&[(1.0, 50.0), (2.0, 50.0)]);
		let before = key(&animation, ids[0]);

		let [handle_time, handle_value] = before.handle_position(HandleSide::Right);
		let on_handle = state.curve_to_screen(handle_time, handle_value);
		let pressed = press(&mut state, &mut animation, on_handle, mouse::Button::Left);
		assert_eq!(state.selected_key, None);
		assert_close(pressed.playhead_time.expect("seeks"), handle_time);

		let target = state.curve_to_screen(1.5, 70.0);
		let moved = move_to(&mut state, &mut animation, target);
		assert!(!moved.curve_changed);
		assert_eq!(key(&animation, ids[0]), before);
	}

	/// Clicking empty canvas clears the key selection, seeks the playhead (not
	/// before zero) and keeps scrubbing while the button is held.
	#[test]
	fn empty_click_deselects_and_scrubs_the_playhead() {
		let mut state = CurveEditorState::default();
		let (mut animation, ids) = position_x_keys(&[(1.0, 50.0)]);
		state.selected_key = Some(ids[0]);

		let pressed = press(&mut state, &mut animation, Point::new(320.0, 10.0), mouse::Button::Left);
		assert_eq!(state.selected_key, None);
		assert_close(pressed.playhead_time.expect("seeks"), 3.0);
		assert!(!pressed.curve_changed);

		let moved = move_to(&mut state, &mut animation, Point::new(420.0, 10.0));
		assert_close(moved.playhead_time.expect("scrubs"), 4.0);
		let moved = move_to(&mut state, &mut animation, Point::new(0.0, 10.0));
		assert_eq!(moved.playhead_time, Some(0.0));

		release(&mut state, &mut animation, mouse::Button::Left);
		assert_eq!(
			move_to(&mut state, &mut animation, Point::new(320.0, 10.0)).playhead_time,
			None
		);

		let pressed = press(&mut state, &mut animation, Point::new(5.0, 10.0), mouse::Button::Left);
		assert_eq!(pressed.playhead_time, Some(0.0));
	}

	/// Pressing on the playhead grabs it without seeking; dragging then scrubs.
	#[test]
	fn pressing_the_playhead_grabs_it_without_seeking() {
		let mut state = CurveEditorState::default();
		let mut animation = TransformAnimation::default();
		let current_time = 2.0;
		let playhead_x = state.time_to_x(current_time);

		let pressed = canvas(
			&mut state,
			&mut animation,
			CurveCanvasEvent::MousePressed {
				position: Point::new(playhead_x + HIT_RADIUS - 1.0, 10.0),
				button: mouse::Button::Left,
				bounds: VIEW,
			},
			current_time,
		);
		assert_eq!(pressed.playhead_time, None);

		let moved = move_to(&mut state, &mut animation, Point::new(playhead_x + 100.0, 10.0));
		assert_close(moved.playhead_time.expect("scrubs"), 3.0);
	}

	/// Middle-drag pans the view incrementally until the middle button is released.
	#[test]
	fn middle_drag_pans_the_view() {
		let mut state = CurveEditorState::default();
		let mut animation = TransformAnimation::default();
		let origin = state.curve_to_screen(0.0, 0.0);

		let pressed = press(
			&mut state,
			&mut animation,
			Point::new(100.0, 100.0),
			mouse::Button::Middle,
		);
		assert_eq!(pressed.playhead_time, None);
		move_to(&mut state, &mut animation, Point::new(150.0, 80.0));
		assert_eq!(
			state.curve_to_screen(0.0, 0.0),
			Point::new(origin.x + 50.0, origin.y - 20.0)
		);
		move_to(&mut state, &mut animation, Point::new(160.0, 80.0));
		assert_eq!(
			state.curve_to_screen(0.0, 0.0),
			Point::new(origin.x + 60.0, origin.y - 20.0)
		);

		// Releasing the left button does not end a middle-button pan.
		release(&mut state, &mut animation, mouse::Button::Left);
		move_to(&mut state, &mut animation, Point::new(170.0, 80.0));
		assert_eq!(
			state.curve_to_screen(0.0, 0.0),
			Point::new(origin.x + 70.0, origin.y - 20.0)
		);

		release(&mut state, &mut animation, mouse::Button::Middle);
		let after = move_to(&mut state, &mut animation, Point::new(300.0, 300.0));
		assert_eq!(after.playhead_time, None);
		assert_eq!(
			state.curve_to_screen(0.0, 0.0),
			Point::new(origin.x + 70.0, origin.y - 20.0)
		);
	}

	/// Wheel zoom scales both axes and keeps the curve point under the cursor in place.
	#[test]
	fn wheel_zoom_keeps_the_point_under_the_cursor() {
		let cursor = Point::new(300.0, 100.0);
		for amount in [1.0, -1.0, 3.0] {
			let mut state = CurveEditorState::default();
			let before = state.screen_to_curve(cursor);
			let (x_scale, y_scale) = (state.x_scale, state.y_scale);

			wheel(&mut state, cursor, mouse::ScrollDelta::Lines { x: 0.0, y: amount });
			if amount > 0.0 {
				assert!(state.x_scale > x_scale && state.y_scale > y_scale);
			} else {
				assert!(state.x_scale < x_scale && state.y_scale < y_scale);
			}
			let after = state.screen_to_curve(cursor);
			assert_close(after[0], before[0]);
			assert_close(after[1], before[1]);
		}
	}

	/// Pixel deltas zoom 30 times slower than line deltas, and one event's
	/// zoom factor is capped.
	#[test]
	fn wheel_zoom_normalises_pixels_and_caps_the_factor() {
		let cursor = Point::new(300.0, 100.0);
		let mut lines = CurveEditorState::default();
		let mut pixels = CurveEditorState::default();
		wheel(&mut lines, cursor, mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 });
		wheel(&mut pixels, cursor, mouse::ScrollDelta::Pixels { x: 0.0, y: 30.0 });
		assert_close(lines.x_scale, pixels.x_scale);
		assert_close(lines.y_scale, pixels.y_scale);

		let mut capped = CurveEditorState::default();
		let x_scale = capped.x_scale;
		wheel(&mut capped, cursor, mouse::ScrollDelta::Lines { x: 0.0, y: 100.0 });
		assert_close(capped.x_scale, x_scale * 4.0);
	}

	/// Frame All fits the keys of every channel into the viewport with a 20 px margin.
	#[test]
	fn frame_all_fits_keys_of_every_channel() {
		let mut state = CurveEditorState::default();
		let (mut animation, _) = position_x_keys(&[(1.0, 0.0), (3.0, 100.0)]);
		animation.curve_mut(TransformProperty::Opacity).add_key(5.0, 1.0);

		let update = message(&mut state, &mut animation, CurveEditorMessage::FrameAll, 0.0);
		assert!(!update.curve_changed);

		let top_left = state.curve_to_screen(1.0, 100.0);
		let bottom_right = state.curve_to_screen(5.0, 0.0);
		assert_close(top_left.x, 20.0);
		assert_close(top_left.y, 20.0);
		assert_close(bottom_right.x, VIEW.width - 20.0);
		assert_close(bottom_right.y, VIEW.height - 20.0);
	}

	/// A single key is framed at the left margin and the vertical centre.
	#[test]
	fn frame_all_with_a_single_key_stays_finite() {
		let mut state = CurveEditorState::default();
		let (mut animation, _) = position_x_keys(&[(2.0, 5.0)]);

		message(&mut state, &mut animation, CurveEditorMessage::FrameAll, 0.0);
		assert!(state.x_scale.is_finite() && state.y_scale.is_finite());
		let point = state.curve_to_screen(2.0, 5.0);
		assert_close(point.x, 20.0);
		assert_close(point.y, VIEW.height * 0.5);
	}

	/// Frame All on an animation without keys leaves the view untouched.
	#[test]
	fn frame_all_without_keys_keeps_the_view() {
		let mut state = CurveEditorState::default();
		let mut animation = TransformAnimation::default();
		let before = (state.x_scale, state.y_scale, state.offset);

		message(&mut state, &mut animation, CurveEditorMessage::FrameAll, 0.0);
		assert_eq!((state.x_scale, state.y_scale, state.offset), before);
	}

	/// Screen and curve coordinates convert back and forth after pan and zoom.
	#[test]
	fn screen_and_curve_coordinates_round_trip() {
		let mut state = CurveEditorState::default();
		let mut animation = TransformAnimation::default();
		press(
			&mut state,
			&mut animation,
			Point::new(100.0, 100.0),
			mouse::Button::Middle,
		);
		move_to(&mut state, &mut animation, Point::new(137.0, 61.0));
		release(&mut state, &mut animation, mouse::Button::Middle);
		wheel(
			&mut state,
			Point::new(250.0, 90.0),
			mouse::ScrollDelta::Lines { x: 0.0, y: 2.0 },
		);

		for (time, value) in [(0.0, 0.0), (1.25, -40.0), (7.5, 300.0)] {
			let [back_time, back_value] = state.screen_to_curve(state.curve_to_screen(time, value));
			assert_close(back_time, time);
			assert_close(back_value, value);
		}
		assert_close(state.x_to_time(state.time_to_x(3.3)), 3.3);
	}
}
