//! A label column followed by a control, aligned with the transform rows.

use iced::widget::{Space, container, row, text};
use iced::{Alignment, Element, Length, Padding};
use nade_constants::style::{FONT_UI, SPACE_1, SPACE_4, TEXT_SECONDARY_COLOR};
use nade_constants::widgets::ui_label;

use crate::InspectorMessage;
use crate::view::{LABEL_WIDTH, ROW_HEIGHT};

/// Gap between a property name and its control.
pub(crate) const LABEL_GAP: f32 = SPACE_4;
/// Right padding of a name column; with the row's own [`SPACE_1`] spacing it makes [`LABEL_GAP`].
pub(crate) const LABEL_PAD: f32 = LABEL_GAP - SPACE_1;

/// Right-aligned property name in a column of `width` followed by a [`LABEL_GAP`].
pub(crate) fn property_name<'a>(name: text::Text<'a>, width: f32) -> Element<'a, InspectorMessage> {
	container(name.width(Length::Fill).align_x(Alignment::End))
		.width(width + LABEL_PAD)
		.padding(Padding {
			right: LABEL_PAD,
			..Padding::ZERO
		})
		.into()
}

/// Width reserved left of the label for the `[‹][◆][›]` key cluster.
pub(crate) const LEADING_WIDTH: f32 = 42.0;

pub(crate) fn labelled<'a>(
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	keyed(Space::new().width(LEADING_WIDTH).into(), label, content)
}

/// A note under the control column, wrapping onto as many lines as it
/// needs (a [`labelled`] row is one line high).
pub(crate) fn note<'a>(text: String, color: iced::Color) -> Element<'a, InspectorMessage> {
	row![
		Space::new().width(LEADING_WIDTH),
		Space::new().width(LABEL_WIDTH + LABEL_PAD),
		ui_label(text, nade_constants::style::FONT_TINY + 1.0)
			.color(color)
			.width(Length::Fill),
	]
	.spacing(SPACE_1)
	.padding(Padding {
		top: SPACE_1,
		bottom: SPACE_1,
		..Padding::ZERO
	})
	.into()
}

/// [`labelled`] with a leading widget (the `[‹][◆][›]` key cluster) instead of an empty gap.
pub(crate) fn keyed<'a>(
	keys: Element<'a, InspectorMessage>,
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	row![
		keys,
		property_name(ui_label(label, FONT_UI).color(TEXT_SECONDARY_COLOR), LABEL_WIDTH),
		content,
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center)
	.height(ROW_HEIGHT)
	.into()
}
