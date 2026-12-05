//! A label column followed by a control, aligned with the transform rows.

use iced::widget::{Space, row, text};
use iced::{Alignment, Element};
use nade_constants::style::{FONT_UI, SPACE_1, TEXT_SECONDARY_COLOR};
use nade_constants::widgets::ui_label;

use crate::InspectorMessage;
use crate::view::{LABEL_WIDTH, ROW_HEIGHT};

/// Width reserved left of the label for the `[‹][◆][›]` key cluster.
pub(crate) const LEADING_WIDTH: f32 = 42.0;

pub(crate) fn labelled<'a>(
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	keyed(Space::new().width(LEADING_WIDTH).into(), label, content)
}

/// [`labelled`] with a leading widget (the `[‹][◆][›]` key cluster) instead of an empty gap.
pub(crate) fn keyed<'a>(
	keys: Element<'a, InspectorMessage>,
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	row![
		keys,
		ui_label(label, FONT_UI)
			.color(TEXT_SECONDARY_COLOR)
			.width(LABEL_WIDTH)
			.align_x(Alignment::End),
		content,
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center)
	.height(ROW_HEIGHT)
	.into()
}
