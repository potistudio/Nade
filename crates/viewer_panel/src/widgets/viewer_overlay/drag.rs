//! Tool presses and drags turned into viewer messages.

use crate::message::PreviewMessage;
use crate::tool::Tool;
use crate::widgets::viewer_overlay::layer_box::LayerBox;
use crate::widgets::viewer_overlay::{
	CLICK_ZOOM_FACTOR, Drag, HIT_SLOP, OverlayState, TEXT_AREA_DIAGONAL, TEXT_AREA_MIN_SIDE, ViewerOverlay,
};
use crate::widgets::viewport::Viewport;
use iced::time::Instant;
use iced::widget::canvas;
use iced::{Point, Vector};
use nade_core::InstanceId;

impl ViewerOverlay {
	/// Convert a comp-space delta into the layer's parent space.
	pub(super) fn to_parent(layer: &LayerBox, delta: [f32; 2]) -> [f32; 2] {
		layer
			.parent
			.inverse()
			.map_or(delta, |inverse| inverse.apply_vector(delta))
	}

	pub(super) fn view_changed(zoom: f32, offset: Vector) -> PreviewMessage {
		PreviewMessage::ViewChanged {
			zoom,
			offset: [offset.x, offset.y],
		}
	}

	/// Message placing text from a dragged box: an area text when the drag is big enough,
	/// otherwise a point text at the press position.
	pub(super) fn create_text_message(start: [f32; 2], current: [f32; 2]) -> PreviewMessage {
		let [width, height] = [(current[0] - start[0]).abs(), (current[1] - start[1]).abs()];
		if (width >= TEXT_AREA_MIN_SIDE && height >= TEXT_AREA_MIN_SIDE) || width.hypot(height) >= TEXT_AREA_DIAGONAL {
			PreviewMessage::CreateAreaText {
				position: [(start[0] + current[0]) * 0.5, (start[1] + current[1]) * 0.5],
				width,
				height,
			}
		} else {
			PreviewMessage::CreateText { position: start }
		}
	}

	pub(super) fn press_left(
		&self,
		state: &mut OverlayState,
		viewport: &Viewport,
		point: Point,
		now: Instant,
	) -> Option<canvas::Action<PreviewMessage>> {
		let comp = viewport.screen_to_comp(point);
		let double_click = state.register_click(now, point);
		if matches!(self.tool, Tool::Select | Tool::Text)
			&& let Some(action) = self.press_while_editing(state, viewport, point, comp)
		{
			return Some(action);
		}
		match self.tool {
			Tool::Hand => {
				state.drag = Some(Drag::Pan { last: point });
				Some(canvas::Action::capture())
			}
			Tool::Zoom => {
				let factor = if state.modifiers.alt() {
					1.0 / CLICK_ZOOM_FACTOR
				} else {
					CLICK_ZOOM_FACTOR
				};
				let (zoom, offset) = viewport.zoomed_at(factor, point);
				Some(canvas::Action::publish(Self::view_changed(zoom, offset)).and_capture())
			}
			Tool::Text => {
				// 既存のテキストをクリックしたら、その位置から編集を始める
				if let Some(layer) = self.hit_test(viewport, point).filter(|layer| layer.is_text) {
					return Some(Self::begin_text_edit(state, layer, comp));
				}
				state.drag = Some(Drag::CreateTextArea {
					start: comp,
					current: comp,
				});
				Some(canvas::Action::capture())
			}
			Tool::Select => {
				if let Some((layer, handle)) = self.hit_handle(viewport, point) {
					state.drag = Some(Drag::Scale {
						handle,
						local: layer.handle_local(handle),
						inverse: layer.matrix.inverse()?,
						anchor: layer.anchor,
						scale: layer.scale,
					});
					return Some(canvas::Action::capture());
				}
				let Some(hit) = self.hit_test(viewport, point) else {
					return Some(canvas::Action::publish(PreviewMessage::SelectLayer(None)).and_capture());
				};
				// テキストのダブルクリックでインライン編集へ
				if double_click && hit.is_text {
					return Some(Self::begin_text_edit(state, hit, comp));
				}
				state.drag = Some(Drag::Move { last: comp });
				Some(Self::select_then_capture(hit.id, self.selected))
			}
			Tool::Anchor => {
				let target = self.hit_test(viewport, point).or_else(|| self.selected_layer())?;
				state.drag = Some(Drag::Anchor { last: comp });
				Some(Self::select_then_capture(target.id, self.selected))
			}
			Tool::Rotate => {
				let target = self.hit_test(viewport, point).or_else(|| self.selected_layer())?;
				let center = viewport.comp_to_screen(target.anchor_point());
				state.drag = Some(Drag::Rotate {
					center,
					last_angle: (point.y - center.y).atan2(point.x - center.x).to_degrees(),
				});
				Some(Self::select_then_capture(target.id, self.selected))
			}
		}
	}

	/// Starts inline editing of `layer` with the caret at the press; a drag from there selects.
	fn begin_text_edit(state: &mut OverlayState, layer: &LayerBox, comp: [f32; 2]) -> canvas::Action<PreviewMessage> {
		let inverse = layer.matrix.inverse();
		state.drag = inverse.map(|inverse| Drag::SelectText { inverse });
		let local_pos = inverse.map_or([0.0, 0.0], |inverse| inverse.apply(comp));
		canvas::Action::publish(PreviewMessage::BeginTextEdit {
			id: layer.id,
			local_pos,
		})
		.and_capture()
	}

	/// A left press (selection or type tool) while a text layer is edited inline:
	///
	/// * on an area box handle: resize the box,
	/// * on the edited text: place the caret (Shift: extend the selection) and start selecting,
	/// * on another layer: the type tool edits it if it is text, the selection tool selects it
	///   (the shell ends editing when the selection changes),
	/// * on nothing: end editing.
	///
	/// `None` when nothing is edited.
	fn press_while_editing(
		&self,
		state: &mut OverlayState,
		viewport: &Viewport,
		point: Point,
		comp: [f32; 2],
	) -> Option<canvas::Action<PreviewMessage>> {
		let (layer, edit) = self.edited_layer()?;
		if edit.is_area_text
			&& let Some(handle) = Self::hit_handle_on(viewport, layer, point)
		{
			state.drag = Some(Drag::ResizeArea {
				handle,
				matrix: layer.matrix,
				inverse: layer.matrix.inverse()?,
				parent: layer.parent,
				center: layer.bounds_offset,
				half: layer.half(),
				applied: [0.0, 0.0],
			});
			return Some(canvas::Action::capture());
		}
		let slop = HIT_SLOP / viewport.display_scale().max(f32::EPSILON);
		if layer.contains(comp, slop) {
			let inverse = layer.matrix.inverse()?;
			state.drag = Some(Drag::SelectText { inverse });
			return Some(
				canvas::Action::publish(PreviewMessage::TextPointerDown {
					local_pos: inverse.apply(comp),
					extend_selection: state.modifiers.shift(),
				})
				.and_capture(),
			);
		}
		let other = self.hit_test(viewport, point).filter(|other| other.id != layer.id);
		Some(match (self.tool, other) {
			(Tool::Text, Some(other)) if other.is_text => Self::begin_text_edit(state, other, comp),
			(Tool::Select, Some(other)) => {
				state.drag = Some(Drag::Move { last: comp });
				Self::select_then_capture(other.id, self.selected)
			}
			_ => canvas::Action::publish(PreviewMessage::EndTextEdit).and_capture(),
		})
	}

	pub(super) fn select_then_capture(id: InstanceId, selected: Option<InstanceId>) -> canvas::Action<PreviewMessage> {
		if selected == Some(id) {
			canvas::Action::capture()
		} else {
			canvas::Action::publish(PreviewMessage::SelectLayer(Some(id))).and_capture()
		}
	}

	pub(super) fn drag_to(
		&self,
		state: &mut OverlayState,
		viewport: &Viewport,
		point: Point,
	) -> Option<PreviewMessage> {
		match state.drag? {
			Drag::CreateTextArea { start, .. } => {
				state.drag = Some(Drag::CreateTextArea {
					start,
					current: viewport.screen_to_comp(point),
				});
				// ラバーバンドの再描画は program が要求する
				None
			}
			Drag::SelectText { inverse } => Some(PreviewMessage::TextPointerDrag {
				local_pos: inverse.apply(viewport.screen_to_comp(point)),
			}),
			Drag::ResizeArea {
				handle,
				matrix,
				inverse,
				parent,
				center,
				half,
				applied,
			} => {
				let pointer = inverse.apply(viewport.screen_to_comp(point));
				// Alt: 中心を固定して両側へ広げる
				let (size, shift) = Self::resized_area(handle, pointer, center, half, state.modifiers.alt());
				let moved = matrix.apply_vector([shift[0] - applied[0], shift[1] - applied[1]]);
				state.drag = Some(Drag::ResizeArea {
					handle,
					matrix,
					inverse,
					parent,
					center,
					half,
					applied: shift,
				});
				Some(PreviewMessage::ResizeTextArea {
					width: size[0],
					height: size[1],
					offset: parent.inverse().map_or(moved, |inverse| inverse.apply_vector(moved)),
				})
			}
			Drag::Pan { last } => {
				state.drag = Some(Drag::Pan { last: point });
				Some(Self::view_changed(
					self.zoom,
					Vector::new(self.offset.x + point.x - last.x, self.offset.y + point.y - last.y),
				))
			}
			Drag::Move { last } => {
				let comp = viewport.screen_to_comp(point);
				state.drag = Some(Drag::Move { last: comp });
				let mut delta = [comp[0] - last[0], comp[1] - last[1]];
				// Shift: 主軸方向だけに拘束
				if state.modifiers.shift() {
					if delta[0].abs() > delta[1].abs() {
						delta[1] = 0.0;
					} else {
						delta[0] = 0.0;
					}
				}
				let layer = self.selected_layer()?;
				Some(PreviewMessage::MoveLayer {
					delta: Self::to_parent(layer, delta),
				})
			}
			Drag::Scale {
				handle,
				local,
				inverse,
				anchor,
				scale,
			} => {
				let pointer = inverse.apply(viewport.screen_to_comp(point));
				let from = [local[0] - anchor[0], local[1] - anchor[1]];
				let to = [pointer[0] - anchor[0], pointer[1] - anchor[1]];
				let ratio = |axis: usize| {
					if handle[axis] == 0.0 || from[axis].abs() < 1e-3 {
						1.0
					} else {
						to[axis] / from[axis]
					}
				};
				let mut factor = [ratio(0), ratio(1)];
				// Shift: 縦横比を保つ（角はアンカー→ハンドル方向へ射影）
				if state.modifiers.shift() {
					let uniform = if handle[0] != 0.0 && handle[1] != 0.0 {
						let length = from[0] * from[0] + from[1] * from[1];
						if length > 1e-6 {
							(to[0] * from[0] + to[1] * from[1]) / length
						} else {
							1.0
						}
					} else if handle[0] != 0.0 {
						factor[0]
					} else {
						factor[1]
					};
					factor = [uniform, uniform];
				}
				Some(PreviewMessage::ScaleLayer {
					scale: [scale[0] * factor[0], scale[1] * factor[1]],
				})
			}
			Drag::Anchor { last } => {
				let comp = viewport.screen_to_comp(point);
				state.drag = Some(Drag::Anchor { last: comp });
				let delta = [comp[0] - last[0], comp[1] - last[1]];
				let layer = self.selected_layer()?;
				let anchor = layer.matrix.inverse()?.apply_vector(delta);
				Some(PreviewMessage::MoveAnchor {
					anchor,
					position: Self::to_parent(layer, delta),
				})
			}
			Drag::Rotate { center, last_angle } => {
				let angle = (point.y - center.y).atan2(point.x - center.x).to_degrees();
				let mut delta = angle - last_angle;
				if delta > 180.0 {
					delta -= 360.0;
				} else if delta < -180.0 {
					delta += 360.0;
				}
				state.drag = Some(Drag::Rotate {
					center,
					last_angle: angle,
				});
				Some(PreviewMessage::RotateLayer { degrees: delta })
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::widgets::viewer_overlay::InlineTextOverlay;
	use iced::Size;
	use iced::keyboard::Modifiers;
	use iced::time::Duration;
	use nade_core::Affine;
	use nade_typography::WritingMode;

	const FRAME: Size = Size::new(1920.0, 1080.0);

	/// A 200 × 100 text box centered on comp `[x, 0]`.
	fn text_layer(id: usize, x: f32, is_area_text: bool) -> LayerBox {
		LayerBox {
			id: InstanceId::new(id),
			matrix: Affine::translate(x, 0.0),
			parent: Affine::IDENTITY,
			size: [200.0, 100.0],
			bounds_offset: [0.0, 0.0],
			anchor: [0.0, 0.0],
			scale: [1.0, 1.0],
			is_text: true,
			is_area_text,
		}
	}

	fn editing(layer: &LayerBox) -> InlineTextOverlay {
		InlineTextOverlay {
			instance: layer.id,
			caret: ([0.0, -10.0], [0.0, 10.0]),
			selection_rects: Vec::new(),
			preedit_rects: Vec::new(),
			preedit_focus_rects: Vec::new(),
			writing_mode: WritingMode::HorizontalTb,
			is_area_text: layer.is_area_text,
			requests_ime: true,
		}
	}

	fn overlay(tool: Tool, layers: Vec<LayerBox>, selected: Option<usize>, edited: Option<usize>) -> ViewerOverlay {
		let text_edit = edited.and_then(|id| layers.iter().find(|layer| layer.id == InstanceId::new(id)).map(editing));
		ViewerOverlay {
			frame: FRAME,
			zoom: 1.0,
			offset: Vector::ZERO,
			tool,
			layers,
			selected: selected.map(InstanceId::new),
			show_grid: false,
			show_safe_areas: false,
			text_edit,
		}
	}

	/// The viewport is the comp size, so comp `[x, y]` is at screen `[960 + x, 540 + y]`.
	fn viewport() -> Viewport {
		Viewport::new(FRAME, FRAME, 1.0, Vector::ZERO)
	}

	fn screen(comp: [f32; 2]) -> Point {
		Point::new(960.0 + comp[0], 540.0 + comp[1])
	}

	fn press(
		overlay: &ViewerOverlay,
		state: &mut OverlayState,
		comp: [f32; 2],
		now: Instant,
	) -> Option<PreviewMessage> {
		overlay
			.press_left(state, &viewport(), screen(comp), now)
			.and_then(|action| action.into_inner().0)
	}

	/// A double click on a text layer with the selection tool starts editing at the click.
	#[test]
	fn double_click_on_text_begins_editing() {
		let overlay = overlay(Tool::Select, vec![text_layer(1, 0.0, false)], None, None);
		let mut state = OverlayState::default();
		let start = Instant::now();

		let first = press(&overlay, &mut state, [10.0, 5.0], start);
		assert!(matches!(first, Some(PreviewMessage::SelectLayer(Some(_)))), "{first:?}");
		match press(&overlay, &mut state, [11.0, 5.0], start + Duration::from_millis(250)) {
			Some(PreviewMessage::BeginTextEdit { id, local_pos }) => {
				assert_eq!(id, InstanceId::new(1));
				assert_eq!(local_pos, [11.0, 5.0]);
			}
			other => panic!("expected BeginTextEdit, got {other:?}"),
		}
		assert!(matches!(state.drag, Some(Drag::SelectText { .. })));

		// Slow clicks only select.
		let mut state = OverlayState::default();
		press(&overlay, &mut state, [10.0, 5.0], start);
		let slow = press(&overlay, &mut state, [10.0, 5.0], start + Duration::from_millis(900));
		assert!(!matches!(slow, Some(PreviewMessage::BeginTextEdit { .. })), "{slow:?}");
	}

	/// Double clicks on non-text layers never start text editing.
	#[test]
	fn double_click_on_other_layers_does_not_edit() {
		let solid = LayerBox {
			is_text: false,
			..text_layer(1, 0.0, false)
		};
		let overlay = overlay(Tool::Select, vec![solid], Some(1), None);
		let mut state = OverlayState::default();
		let start = Instant::now();
		press(&overlay, &mut state, [0.0, 0.0], start);
		let second = press(&overlay, &mut state, [0.0, 0.0], start + Duration::from_millis(100));
		assert!(second.is_none(), "{second:?}");
		assert!(matches!(state.drag, Some(Drag::Move { .. })));
	}

	/// The type tool edits an existing text layer with one click, or places new text elsewhere.
	#[test]
	fn type_tool_click_on_text_begins_editing() {
		let overlay = overlay(Tool::Text, vec![text_layer(1, 0.0, false)], None, None);
		let mut state = OverlayState::default();
		let message = press(&overlay, &mut state, [-20.0, 0.0], Instant::now());
		assert!(
			matches!(
				message,
				Some(PreviewMessage::BeginTextEdit {
					local_pos: [-20.0, 0.0],
					..
				})
			),
			"{message:?}"
		);

		let mut state = OverlayState::default();
		assert!(press(&overlay, &mut state, [500.0, 300.0], Instant::now()).is_none());
		assert!(matches!(state.drag, Some(Drag::CreateTextArea { .. })));
	}

	/// While editing, presses on the text move the caret (Shift extends) and drags select.
	#[test]
	fn presses_on_the_edited_text_select() {
		let overlay = overlay(Tool::Select, vec![text_layer(1, 100.0, false)], Some(1), Some(1));
		let mut state = OverlayState {
			modifiers: Modifiers::SHIFT,
			..OverlayState::default()
		};
		let message = press(&overlay, &mut state, [130.0, 10.0], Instant::now());
		assert!(
			matches!(
				message,
				Some(PreviewMessage::TextPointerDown {
					local_pos: [30.0, 10.0],
					extend_selection: true
				})
			),
			"{message:?}"
		);
		let dragged = overlay.drag_to(&mut state, &viewport(), screen([150.0, 20.0]));
		assert!(
			matches!(
				dragged,
				Some(PreviewMessage::TextPointerDrag {
					local_pos: [50.0, 20.0]
				})
			),
			"{dragged:?}"
		);
	}

	/// Clicking empty space ends editing with either tool; the selection tool selects another
	/// layer it hits, the type tool edits another text layer.
	#[test]
	fn presses_outside_end_editing() {
		for tool in [Tool::Select, Tool::Text] {
			let overlay = overlay(tool, vec![text_layer(1, 0.0, false)], Some(1), Some(1));
			let mut state = OverlayState::default();
			let message = press(&overlay, &mut state, [600.0, 400.0], Instant::now());
			assert!(
				matches!(message, Some(PreviewMessage::EndTextEdit)),
				"{tool:?}: {message:?}"
			);
		}

		let layers = vec![text_layer(1, 0.0, false), text_layer(2, 400.0, false)];
		let select = overlay(Tool::Select, layers.clone(), Some(1), Some(1));
		let message = press(&select, &mut OverlayState::default(), [400.0, 0.0], Instant::now());
		assert!(
			matches!(message, Some(PreviewMessage::SelectLayer(Some(id))) if id == InstanceId::new(2)),
			"{message:?}"
		);
		let text = overlay(Tool::Text, layers, Some(1), Some(1));
		let message = press(&text, &mut OverlayState::default(), [400.0, 0.0], Instant::now());
		assert!(
			matches!(message, Some(PreviewMessage::BeginTextEdit { id, .. }) if id == InstanceId::new(2)),
			"{message:?}"
		);
	}

	/// While editing area text the handles resize the box, keeping the opposite edge in place.
	#[test]
	fn handles_resize_the_area_box_while_editing() {
		let overlay = overlay(Tool::Select, vec![text_layer(1, 0.0, true)], Some(1), Some(1));
		let mut state = OverlayState::default();
		// Right edge handle at comp [100, 0].
		assert!(press(&overlay, &mut state, [100.0, 0.0], Instant::now()).is_none());
		assert!(matches!(state.drag, Some(Drag::ResizeArea { .. })));

		match overlay.drag_to(&mut state, &viewport(), screen([150.0, 0.0])) {
			Some(PreviewMessage::ResizeTextArea { width, height, offset }) => {
				assert_eq!([width, height], [250.0, 100.0]);
				assert_eq!(offset, [25.0, 0.0]);
			}
			other => panic!("expected ResizeTextArea, got {other:?}"),
		}
		// The next move only sends the extra offset.
		match overlay.drag_to(&mut state, &viewport(), screen([160.0, 0.0])) {
			Some(PreviewMessage::ResizeTextArea { width, offset, .. }) => {
				assert_eq!(width, 260.0);
				assert_eq!(offset, [5.0, 0.0]);
			}
			other => panic!("expected ResizeTextArea, got {other:?}"),
		}

		// Not editing: the same handle scales the layer.
		let overlay = overlay_not_editing();
		let mut state = OverlayState::default();
		press(&overlay, &mut state, [100.0, 0.0], Instant::now());
		assert!(matches!(state.drag, Some(Drag::Scale { .. })));
	}

	fn overlay_not_editing() -> ViewerOverlay {
		overlay(Tool::Select, vec![text_layer(1, 0.0, true)], Some(1), None)
	}

	/// A click (or an accidental jitter) places point text at the press point.
	#[test]
	fn small_drags_stay_point_text() {
		for end in [[10.0, 20.0], [13.0, 22.0], [18.0, 20.0], [10.0, 21.0]] {
			match ViewerOverlay::create_text_message([10.0, 20.0], end) {
				PreviewMessage::CreateText { position } => assert_eq!(position, [10.0, 20.0]),
				other => panic!("expected CreateText for {end:?}, got {other:?}"),
			}
		}
	}

	/// A box reaching both minimum sides becomes an area text centered on the drag.
	#[test]
	fn boxes_become_area_text() {
		match ViewerOverlay::create_text_message([0.0, 0.0], [200.0, 100.0]) {
			PreviewMessage::CreateAreaText {
				position,
				width,
				height,
			} => {
				assert_eq!(position, [100.0, 50.0]);
				assert_eq!(width, 200.0);
				assert_eq!(height, 100.0);
			}
			other => panic!("expected CreateAreaText, got {other:?}"),
		}
	}

	/// A thin but long drag still counts, and reversed drags keep a positive size.
	#[test]
	fn diagonal_threshold_and_direction() {
		assert!(matches!(
			ViewerOverlay::create_text_message([0.0, 0.0], [15.0, 15.0]),
			PreviewMessage::CreateAreaText { .. }
		));
		assert!(matches!(
			ViewerOverlay::create_text_message([0.0, 0.0], [10.0, 10.0]),
			PreviewMessage::CreateText { .. }
		));
		match ViewerOverlay::create_text_message([100.0, 60.0], [0.0, 0.0]) {
			PreviewMessage::CreateAreaText {
				position,
				width,
				height,
			} => {
				assert_eq!(position, [50.0, 30.0]);
				assert_eq!(width, 100.0);
				assert_eq!(height, 60.0);
			}
			other => panic!("expected CreateAreaText, got {other:?}"),
		}
	}
}
