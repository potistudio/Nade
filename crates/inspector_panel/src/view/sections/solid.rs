//! Solid section: size and fill.

use iced::Element;
use iced::widget::{button, column, row, tooltip};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{AXIS_X_COLOR, AXIS_Y_COLOR, SPACE_1, TEXT_SECONDARY_COLOR};
use nade_constants::widgets::{self, button_body_center};

use crate::InspectorMessage;
use crate::draggable_number::number_field;
use crate::state::InspectorUi;
use crate::view::sections::fill::fill_rows;
use crate::view::{ROW_HEIGHT, labelled};

/// `size` is the drawn size: the composition size while `matches_composition` is on. Typing a
/// size gives the solid a fixed size.
pub(crate) fn solid_rows<'a>(
	size: [f32; 2],
	matches_composition: bool,
	color: [f32; 4],
	ui: &'a InspectorUi,
) -> Element<'a, InspectorMessage> {
	let [width, height] = size;
	let dimensions = row![
		number_field(width, move |width| InspectorMessage::SetSolidSize {
			width: width.max(1.0),
			height,
		})
		.prefix("W", AXIS_X_COLOR)
		.suffix(" px")
		.step(1.0)
		.precision(0),
		number_field(height, move |height| InspectorMessage::SetSolidSize {
			width,
			height: height.max(1.0),
		})
		.prefix("H", AXIS_Y_COLOR)
		.suffix(" px")
		.step(1.0)
		.precision(0),
		match_composition_button(matches_composition),
	]
	.spacing(SPACE_1);

	let mut rows = column![labelled("Size", dimensions.into())].spacing(SPACE_1);
	for fill_row in fill_rows(color, ui) {
		rows = rows.push(fill_row);
	}
	rows.into()
}

/// Toggles whether the solid follows its composition size.
fn match_composition_button<'a>(active: bool) -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(icon(Icon::Comp, 12.0, TEXT_SECONDARY_COLOR)))
			.padding(0)
			.width(24)
			.height(ROW_HEIGHT)
			.style(widgets::button_toggle(active))
			.on_press(InspectorMessage::SetSolidMatchesComposition(!active)),
		if active {
			"Matches Composition Size"
		} else {
			"Match Composition Size"
		},
		tooltip::Position::Left,
	)
}
