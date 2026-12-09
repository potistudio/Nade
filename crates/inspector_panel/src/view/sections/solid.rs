//! Solid section: source asset, size and fill.
//!
//! Size and fill belong to the solid asset, so editing them changes every layer that plays it.

use iced::Element;
use iced::widget::{Space, column, row};
use iced::{Alignment, Length};
use nade_constants::style::{
	AXIS_X_COLOR, AXIS_Y_COLOR, FONT_UI, SPACE_1, SPACE_2, TEXT_MUTED_COLOR, TEXT_PRIMARY_COLOR,
};
use nade_constants::widgets::ui_label;

use crate::InspectorMessage;
use crate::draggable_number::number_field;
use crate::state::InspectorUi;
use crate::target::SolidAsset;
use crate::view::labelled;
use crate::view::sections::fill::fill_rows;

pub(crate) fn solid_rows<'a>(
	size: [f32; 2],
	color: [f32; 4],
	asset: Option<SolidAsset<'a>>,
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
	]
	.spacing(SPACE_1);

	let mut rows = column![].spacing(SPACE_1);
	if let Some(asset) = asset {
		rows = rows.push(labelled("Source", source_row(asset)));
	}
	rows = rows.push(labelled("Size", dimensions.into()));
	for fill_row in fill_rows(color, ui) {
		rows = rows.push(fill_row);
	}
	rows.into()
}

/// Name of the solid asset, followed by how many layers share it when it is more than this one.
fn source_row<'a>(asset: SolidAsset<'a>) -> Element<'a, InspectorMessage> {
	let shared =
		(asset.layers > 1).then(|| ui_label(format!("{} layers", asset.layers), FONT_UI).color(TEXT_MUTED_COLOR));
	row![
		ui_label(asset.name, FONT_UI)
			.color(TEXT_PRIMARY_COLOR)
			.wrapping(iced::widget::text::Wrapping::None),
		Space::new().width(Length::Fill),
	]
	.push(shared)
	.spacing(SPACE_2)
	.align_y(Alignment::Center)
	.into()
}
