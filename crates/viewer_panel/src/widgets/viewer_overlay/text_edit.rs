//! Inline text editing on the canvas: what the overlay shows of the edited text layer (caret,
//! selection, IME composition, edit border) and the area box resize drag.

use iced::widget::canvas::{Frame, LineDash, Path, Stroke};
use iced::{Color, Point, Size};
use nade_constants::style::{ACCENT_BRIGHT_COLOR, ACCENT_COLOR};
use nade_core::{Affine, InstanceId};
use nade_typography::{Rect, WritingMode};

use crate::widgets::viewer_overlay::layer_box::LayerBox;
use crate::widgets::viewer_overlay::{HANDLE_SIZE, HANDLES, ViewerOverlay};
use crate::widgets::viewport::Viewport;

/// Opacity of the selection highlight.
const SELECTION_ALPHA: f32 = 0.35;
/// Caret width (screen px).
const CARET_WIDTH: f32 = 2.0;
/// Underline width of the IME composition, and of its focused clause (screen px).
const PREEDIT_UNDERLINE_WIDTH: f32 = 1.0;
const PREEDIT_FOCUS_WIDTH: f32 = 2.0;
/// Dash pattern of the inline edit border.
const EDIT_BORDER_DASH: LineDash<'static> = LineDash {
	segments: &[2.0, 3.0],
	offset: 0,
};
/// Smallest area box side a resize drag leaves (layer px).
pub(super) const MIN_AREA_SIDE: f32 = 1.0;

/// Geometry of the text layer being edited inline, in layer-local px (the space of
/// [`nade_typography::TextLayout`]; [`LayerBox::matrix`] maps it to comp space).
#[derive(Debug, Clone, PartialEq)]
pub struct InlineTextOverlay {
	pub instance: InstanceId,
	/// Caret line from [`nade_typography::TextLayout::caret_segment`].
	pub caret: ([f32; 2], [f32; 2]),
	/// Highlight rects of the selection ([`nade_typography::TextLayout::selection_rects`]).
	pub selection_rects: Vec<Rect>,
	/// Rects of the IME composition text shown at the caret (underlined).
	pub preedit_rects: Vec<Rect>,
	/// Rects of the clause the IME is converting inside the composition (thicker underline).
	pub preedit_focus_rects: Vec<Rect>,
	pub writing_mode: WritingMode,
	/// Area text: the handles resize the box instead of scaling the layer.
	pub is_area_text: bool,
	/// Whether the canvas asks for the platform IME at the caret. Off while another text field
	/// (e.g. in the Properties panel) is being typed in, so the two never fight over the IME.
	pub requests_ime: bool,
}

/// Screen-space quad of a layer-local rect.
fn quad(viewport: &Viewport, matrix: &Affine, rect: &Rect) -> Path {
	let corners = [
		[rect.min_x, rect.min_y],
		[rect.max_x, rect.min_y],
		[rect.max_x, rect.max_y],
		[rect.min_x, rect.max_y],
	]
	.map(|corner| viewport.comp_to_screen(matrix.apply(corner)));
	Path::new(|builder| {
		builder.move_to(corners[0]);
		for corner in &corners[1..] {
			builder.line_to(*corner);
		}
		builder.close();
	})
}

/// Line under a composition rect: along the bottom (horizontal) or the right side (vertical,
/// where Japanese sets emphasis lines).
fn underline(viewport: &Viewport, matrix: &Affine, rect: &Rect, mode: WritingMode) -> Path {
	let (a, b) = if mode.is_vertical() {
		([rect.max_x, rect.min_y], [rect.max_x, rect.max_y])
	} else {
		([rect.min_x, rect.max_y], [rect.max_x, rect.max_y])
	};
	Path::line(
		viewport.comp_to_screen(matrix.apply(a)),
		viewport.comp_to_screen(matrix.apply(b)),
	)
}

impl ViewerOverlay {
	/// The layer being edited inline, with its edit overlay.
	pub(super) fn edited_layer(&self) -> Option<(&LayerBox, &InlineTextOverlay)> {
		let edit = self.text_edit.as_ref()?;
		let layer = self.layers.iter().find(|layer| layer.id == edit.instance)?;
		Some((layer, edit))
	}

	/// Edit border, selection, composition underline and caret of the edited text layer
	/// (drawn instead of the transform gizmo).
	pub(super) fn draw_text_edit(&self, frame: &mut Frame, viewport: &Viewport, layer: &LayerBox) {
		let Some(edit) = self.text_edit.as_ref().filter(|edit| edit.instance == layer.id) else {
			return;
		};
		let matrix = &layer.matrix;

		if let Some(outline) = Self::layer_outline(viewport, layer) {
			frame.stroke(
				&outline,
				Stroke {
					line_dash: EDIT_BORDER_DASH,
					..Stroke::default()
						.with_color(Color {
							a: 0.8,
							..ACCENT_BRIGHT_COLOR
						})
						.with_width(1.0)
				},
			);
			if edit.is_area_text {
				for handle in HANDLES {
					let point = viewport.comp_to_screen(matrix.apply(layer.handle_local(handle)));
					let handle = Path::rectangle(
						Point::new(point.x - HANDLE_SIZE * 0.5, point.y - HANDLE_SIZE * 0.5),
						Size::new(HANDLE_SIZE, HANDLE_SIZE),
					);
					frame.fill(&handle, Color::WHITE);
					frame.stroke(&handle, Stroke::default().with_color(ACCENT_COLOR).with_width(1.0));
				}
			}
		}

		let highlight = Color {
			a: SELECTION_ALPHA,
			..ACCENT_COLOR
		};
		for rect in &edit.selection_rects {
			frame.fill(&quad(viewport, matrix, rect), highlight);
		}

		for (rects, width) in [
			(&edit.preedit_rects, PREEDIT_UNDERLINE_WIDTH),
			(&edit.preedit_focus_rects, PREEDIT_FOCUS_WIDTH),
		] {
			for rect in rects {
				frame.fill(
					&quad(viewport, matrix, rect),
					Color {
						a: 0.12,
						..ACCENT_BRIGHT_COLOR
					},
				);
				frame.stroke(
					&underline(viewport, matrix, rect, edit.writing_mode),
					Stroke::default().with_color(ACCENT_BRIGHT_COLOR).with_width(width),
				);
			}
		}

		let (a, b) = edit.caret;
		let caret = Path::line(
			viewport.comp_to_screen(matrix.apply(a)),
			viewport.comp_to_screen(matrix.apply(b)),
		);
		// 暗い縁取りで明るい背景でも見えるようにする
		frame.stroke(
			&caret,
			Stroke::default()
				.with_color(Color::from_rgba(0.0, 0.0, 0.0, 0.45))
				.with_width(CARET_WIDTH + 2.0),
		);
		frame.stroke(
			&caret,
			Stroke::default().with_color(Color::WHITE).with_width(CARET_WIDTH),
		);
	}

	/// New `(width, height, offset)` of an area box resized by dragging `handle` to `pointer`
	/// (both in the layer space at drag start).
	///
	/// The edge opposite the handle stays put (with `from_center`, the center does); `shift`
	/// is the layer-local displacement of the box center, which the caller turns into a
	/// position change because area boxes are laid out around the layer origin.
	pub(super) fn resized_area(
		handle: [f32; 2],
		pointer: [f32; 2],
		center: [f32; 2],
		half: [f32; 2],
		from_center: bool,
	) -> ([f32; 2], [f32; 2]) {
		let mut size = [half[0] * 2.0, half[1] * 2.0];
		let mut shift = [0.0, 0.0];
		for axis in 0..2 {
			let direction = handle[axis];
			if direction == 0.0 {
				continue;
			}
			if from_center {
				size[axis] = (2.0 * (pointer[axis] - center[axis]) * direction).max(MIN_AREA_SIDE);
			} else {
				let fixed = center[axis] - direction * half[axis];
				size[axis] = ((pointer[axis] - fixed) * direction).max(MIN_AREA_SIDE);
				shift[axis] = fixed + direction * size[axis] * 0.5 - center[axis];
			}
		}
		(size, shift)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The opposite edge stays fixed: the box grows by the drag and its center follows halfway.
	#[test]
	fn resizing_keeps_the_opposite_edge() {
		let (size, shift) = ViewerOverlay::resized_area([1.0, 0.0], [150.0, 0.0], [0.0, 0.0], [100.0, 50.0], false);
		assert_eq!(size, [250.0, 100.0]);
		assert_eq!(shift, [25.0, 0.0]);

		let (size, shift) =
			ViewerOverlay::resized_area([-1.0, -1.0], [-120.0, -70.0], [0.0, 0.0], [100.0, 50.0], false);
		assert_eq!(size, [220.0, 120.0]);
		assert_eq!(shift, [-10.0, -10.0]);
	}

	/// From the center both edges move; crossing over clamps to the minimum side.
	#[test]
	fn resizing_from_the_center_and_clamping() {
		let (size, shift) = ViewerOverlay::resized_area([1.0, 1.0], [150.0, 80.0], [0.0, 0.0], [100.0, 50.0], true);
		assert_eq!(size, [300.0, 160.0]);
		assert_eq!(shift, [0.0, 0.0]);

		let (size, _) = ViewerOverlay::resized_area([1.0, 0.0], [-500.0, 0.0], [0.0, 0.0], [100.0, 50.0], false);
		assert_eq!(size[0], MIN_AREA_SIDE);
	}
}
