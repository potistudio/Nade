//! Fill rows: swatch, hex field, opacity and color wells.

use iced::widget::text::LineHeight;
use iced::widget::{Space, button, container, row, text_input};
use iced::{Alignment, Border, Color, Element, Length};
use nade_constants::style::{FONT_UI, LABEL_COLORS, MONOSPACE_FONT, SPACE_1};
use nade_constants::widgets;

use crate::InspectorMessage;
use crate::draggable_number::{KeyState, number_field};
use crate::state::InspectorUi;
use crate::view::{CONTROL_CONTENT_HEIGHT, LABEL_PAD, LABEL_WIDTH, LEADING_WIDTH, keyed, labelled};

/// Width of a color swatch in a row.
pub(crate) const SWATCH_WIDTH: f32 = 22.0;
/// Width of a compact opacity field.
pub(crate) const ALPHA_FIELD_WIDTH: f32 = 48.0;

pub(crate) fn to_hex(color: [f32; 4]) -> String {
	let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
	format!(
		"#{:02X}{:02X}{:02X}",
		channel(color[0]),
		channel(color[1]),
		channel(color[2])
	)
}

/// Fill color rows of a solid layer.
pub(crate) fn fill_rows<'a>(fill: [f32; 4], ui: &'a InspectorUi) -> Vec<Element<'a, InspectorMessage>> {
	color_rows("Fill", fill, ui, None, KeyState::Static)
}

/// Swatch, hex, opacity row and the color wells, labeled `label` and prefixed by the key
/// cluster of `keys` when the color is keyframeable; the opacity field is tinted by
/// `alpha_key_state`.
pub(crate) fn color_rows<'a>(
	label: &'a str,
	fill: [f32; 4],
	ui: &'a InspectorUi,
	keys: Option<Element<'a, InspectorMessage>>,
	alpha_key_state: KeyState,
) -> Vec<Element<'a, InspectorMessage>> {
	let hex = ui.hex_draft.clone().unwrap_or_else(|| to_hex(fill));
	let fill_row = row![
		color_swatch(fill),
		text_input("#FFFFFF", &hex)
			.on_input(InspectorMessage::HexEdited)
			.on_submit(InspectorMessage::HexSubmitted)
			.font(MONOSPACE_FONT)
			.size(FONT_UI)
			.line_height(LineHeight::Absolute(CONTROL_CONTENT_HEIGHT.into()))
			.padding([2, 6])
			.width(Length::Fill)
			.style(widgets::text_input),
		keyed_alpha_field(fill[3], alpha_key_state, |value| InspectorMessage::SetFillChannel {
			index: 3,
			value
		}),
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);

	let label_row = match keys {
		Some(keys) => keyed(keys, label, fill_row.into()),
		None => labelled(label, fill_row.into()),
	};
	vec![label_row, wells_row(fill, InspectorMessage::SetFillRgb)]
}

/// Solid swatch of a color (opacity is shown by the alpha field).
pub(crate) fn color_swatch<'a>(color: [f32; 4]) -> Element<'a, InspectorMessage> {
	container(Space::new())
		.width(SWATCH_WIDTH)
		.height(CONTROL_CONTENT_HEIGHT)
		.style(widgets::swatch(Color::from_rgba(
			color[0].clamp(0.0, 1.0),
			color[1].clamp(0.0, 1.0),
			color[2].clamp(0.0, 1.0),
			1.0,
		)))
		.into()
}

/// Compact `0…100 %` field of the alpha channel.
pub(crate) fn alpha_field<'a>(
	alpha: f32,
	on_change: impl Fn(f32) -> InspectorMessage + 'a,
) -> Element<'a, InspectorMessage> {
	keyed_alpha_field(alpha, KeyState::Static, on_change)
}

/// [`alpha_field`] tinted by the key state of a keyframeable color.
pub(crate) fn keyed_alpha_field<'a>(
	alpha: f32,
	key_state: KeyState,
	on_change: impl Fn(f32) -> InspectorMessage + 'a,
) -> Element<'a, InspectorMessage> {
	number_field(alpha, on_change)
		.default_value(1.0)
		.scale(100.0)
		.suffix("%")
		.step(0.005)
		.precision(0)
		.width(ALPHA_FIELD_WIDTH)
		.key_state(key_state)
		.into()
}

/// Apple-style color wells: white plus the label palette.
pub(crate) fn color_wells<'a>(
	color: [f32; 4],
	on_pick: impl Fn([f32; 3]) -> InspectorMessage + 'a,
) -> Element<'a, InspectorMessage> {
	row(std::iter::once(Color::WHITE).chain(LABEL_COLORS).map(|well| {
		let selected =
			(well.r - color[0]).abs() < 0.01 && (well.g - color[1]).abs() < 0.01 && (well.b - color[2]).abs() < 0.01;
		button(Space::new().width(14).height(14))
			.padding(0)
			.style(move |_theme, status| button::Style {
				background: Some(well.into()),
				border: Border {
					color: if selected {
						Color::WHITE
					} else if matches!(status, button::Status::Hovered) {
						Color::from_rgba(1.0, 1.0, 1.0, 0.6)
					} else {
						Color::from_rgba(0.0, 0.0, 0.0, 0.25)
					},
					width: if selected { 2.0 } else { 1.0 },
					radius: 7.0.into(),
				},
				..button::Style::default()
			})
			.on_press(on_pick([well.r, well.g, well.b]))
			.into()
	}))
	.spacing(SPACE_1)
	.wrap()
	.vertical_spacing(SPACE_1)
	.into()
}

/// Color wells on their own row, aligned with the control column of [`labelled`] rows.
pub(crate) fn wells_row<'a>(
	color: [f32; 4],
	on_pick: impl Fn([f32; 3]) -> InspectorMessage + 'a,
) -> Element<'a, InspectorMessage> {
	row![
		Space::new().width(LEADING_WIDTH + LABEL_WIDTH + LABEL_PAD + SPACE_1 * 2.0),
		color_wells(color, on_pick)
	]
	.into()
}

#[cfg(test)]
mod tests {
	use super::to_hex;

	#[test]
	fn formats_fill_as_hex() {
		assert_eq!(to_hex([1.0, 0.0, 0.5, 1.0]), "#FF0080");
		assert_eq!(to_hex([2.0, -1.0, 0.0, 1.0]), "#FF0000");
	}
}
