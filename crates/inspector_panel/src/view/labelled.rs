//! A label column followed by a control, aligned with the transform rows.

use iced::widget::{Space, container, row, text};
use iced::{Alignment, Element};
use nade_constants::style::{FONT_UI, SPACE_2, TEXT_SECONDARY_COLOR};
use nade_constants::widgets::ui_label;

use crate::InspectorMessage;
use crate::view::{LABEL_WIDTH, ROW_HEIGHT};

/// Width reserved left of the label for the `[‹][◆][›]` key cluster.
pub(crate) const LEADING_WIDTH: f32 = 42.0;

pub(crate) fn labelled<'a>(
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	row![
		Space::new().width(LEADING_WIDTH),
		ui_label(label, FONT_UI).color(TEXT_SECONDARY_COLOR).width(LABEL_WIDTH),
		content,
	]
	.spacing(SPACE_2)
	.align_y(Alignment::Center)
	.height(ROW_HEIGHT)
	.into()
}

/// [`labelled`] for controls taller than a row (multiline editors): the label stays centered
/// on the control's first row.
pub(crate) fn labelled_top<'a>(
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	row![
		Space::new().width(LEADING_WIDTH),
		container(ui_label(label, FONT_UI).color(TEXT_SECONDARY_COLOR))
			.width(LABEL_WIDTH)
			.height(ROW_HEIGHT)
			.align_y(Alignment::Center),
		content,
	]
	.spacing(SPACE_2)
	.align_y(Alignment::Start)
	.into()
}
