//! Composition settings: facts, size, duration, background, view (tone
//! mapping) and nesting.

use iced::widget::{Space, button, column, container, pick_list, row, scrollable, tooltip};
use iced::{Alignment, Border, Color, Element, Length};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{
	AXIS_X_COLOR, AXIS_Y_COLOR, FONT_TINY, FONT_TITLE, FONT_UI, LABEL_COLORS, SPACE_1, SPACE_2, SPACE_3, SPACE_4,
	SPACE_5, TEXT_MUTED_COLOR, TEXT_PRIMARY_COLOR, TEXT_SECONDARY_COLOR, WARNING_COLOR,
};
use nade_constants::widgets::{self, button_body_center, mono_label, ui_label};
use nade_core::CompositionSummary;
use nade_core::color::{ColorView, ViewTransform};

use crate::InspectorMessage;
use crate::draggable_number::number_field;
use crate::target::CompositionChoice;
use crate::view::header::badge;
use crate::view::{ROW_HEIGHT, property_name};

/// Largest composition side the size fields accept, in pixels.
const MAX_COMPOSITION_SIDE: f32 = 16384.0;

pub(crate) fn composition_view<'a>(
	summary: CompositionSummary<'a>,
	layers: usize,
	background: [f32; 4],
	color_view: ColorView,
	view_unavailable: Option<String>,
	nest_targets: Vec<CompositionChoice>,
) -> Element<'a, InspectorMessage> {
	let header = row![
		badge(Icon::Comp, nade_constants::style::ACCENT_COLOR),
		column![
			ui_label(summary.name, FONT_TITLE + 1.0).color(TEXT_PRIMARY_COLOR),
			ui_label("Composition", FONT_TINY + 1.0).color(TEXT_MUTED_COLOR),
		]
		.spacing(SPACE_2 + 1.0),
	]
	.spacing(SPACE_4 + 2.0)
	.align_y(Alignment::Center);

	let fact = |label: &'a str, value: String| -> Element<'a, InspectorMessage> {
		row![
			ui_label(label, FONT_UI).color(TEXT_SECONDARY_COLOR).width(Length::Fill),
			mono_label(value, FONT_UI).color(TEXT_PRIMARY_COLOR),
		]
		.align_y(Alignment::Center)
		.height(ROW_HEIGHT)
		.into()
	};

	let facts = container(
		column![
			fact("Frame Rate", format!("{:.2} fps", summary.fps)),
			fact("Layers", layers.to_string()),
		]
		.spacing(SPACE_1),
	)
	.padding([SPACE_3, SPACE_4 + 2.0])
	.style(widgets::card);

	let (width, height) = (summary.width, summary.height);
	// 1 px 未満や巨大な値は丸めて送る（コンポ側でも 1 px 以上に揃える）
	let pixels = |value: f32| value.round().clamp(1.0, MAX_COMPOSITION_SIDE) as u32;
	let size = row![
		number_field(width as f32, move |value| InspectorMessage::SetCompositionSize {
			width: pixels(value),
			height,
		})
		.prefix("W", AXIS_X_COLOR)
		.suffix(" px")
		.step(1.0)
		.precision(0),
		number_field(height as f32, move |value| InspectorMessage::SetCompositionSize {
			width,
			height: pixels(value),
		})
		.prefix("H", AXIS_Y_COLOR)
		.suffix(" px")
		.step(1.0)
		.precision(0),
	]
	.spacing(SPACE_1);

	let duration = row![
		number_field(summary.duration, InspectorMessage::SetCompositionDuration)
			.default_value(10.0)
			.suffix(" s")
			.step(0.05)
			.precision(2),
		mono_label(nade_core::timecode::format(summary.duration, summary.fps), FONT_UI).color(TEXT_MUTED_COLOR),
		widgets::tip(
			button(button_body_center(icon(Icon::Fit, 12.0, TEXT_SECONDARY_COLOR)))
				.padding(0)
				.width(24)
				.height(ROW_HEIGHT)
				.style(widgets::button_ghost)
				.on_press(InspectorMessage::FitCompositionToLayers),
			"Fit Duration to Layers",
			tooltip::Position::Left,
		),
	]
	.spacing(SPACE_2)
	.align_y(Alignment::Center);

	let swatches = [
		Color::BLACK,
		Color::from_rgb(0.18, 0.18, 0.18),
		Color::from_rgb(0.5, 0.5, 0.5),
		Color::WHITE,
	];
	let backgrounds = row(swatches.into_iter().chain(LABEL_COLORS).map(|well| {
		let selected = (well.r - background[0]).abs() < 0.01
			&& (well.g - background[1]).abs() < 0.01
			&& (well.b - background[2]).abs() < 0.01;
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
						Color::from_rgba(1.0, 1.0, 1.0, 0.18)
					},
					width: if selected { 2.0 } else { 1.0 },
					radius: 7.0.into(),
				},
				..button::Style::default()
			})
			.on_press(InspectorMessage::SetCompositionBackground([well.r, well.g, well.b]))
			.into()
	}))
	.spacing(SPACE_2)
	.wrap()
	.vertical_spacing(SPACE_2);

	let setting_label = |label: &'a str| property_name(ui_label(label, FONT_UI).color(TEXT_SECONDARY_COLOR), 76.0);
	let setting = |label: &'a str, control: Element<'a, InspectorMessage>| -> Element<'a, InspectorMessage> {
		row![setting_label(label), control]
			.spacing(SPACE_1)
			.align_y(Alignment::Center)
			.height(ROW_HEIGHT)
			.into()
	};
	let mut view = column![setting(
		"View",
		picker(pick_list(
			ViewTransform::ALL,
			Some(color_view.transform),
			InspectorMessage::SetCompositionView
		))
		.into(),
	)]
	.spacing(SPACE_1);
	if let Some(reason) = view_unavailable {
		view = view.push(
			row![
				Space::new().width(76.0 + SPACE_1),
				ui_label(format!("{reason}. Showing Standard."), FONT_TINY + 1.0)
					.color(WARNING_COLOR)
					.width(Length::Fill),
			]
			.align_y(Alignment::Center),
		);
	}
	let looks = color_view.transform.looks();
	if looks.len() > 1 {
		view = view.push(setting(
			"Look",
			picker(pick_list(
				looks,
				Some(color_view.effective_look()),
				InspectorMessage::SetCompositionLook,
			))
			.into(),
		));
	}
	view = view.push(setting(
		"Exposure",
		number_field(color_view.exposure, InspectorMessage::SetCompositionExposure)
			.default_value(0.0)
			.step(0.01)
			.precision(2)
			.into(),
	));
	let view = container(view).padding([SPACE_3, SPACE_4 + 2.0]).style(widgets::card);

	let settings = container(
		column![
			row![setting_label("Size"), size]
				.spacing(SPACE_1)
				.align_y(Alignment::Center)
				.height(ROW_HEIGHT),
			row![setting_label("Duration"), duration]
				.spacing(SPACE_1)
				.align_y(Alignment::Center)
				.height(ROW_HEIGHT),
			row![setting_label("Background"), backgrounds]
				.spacing(SPACE_1)
				.align_y(Alignment::Center),
			row![
				setting_label("Add to"),
				pick_list(nest_targets, None::<CompositionChoice>, |choice: CompositionChoice| {
					InspectorMessage::NestInto(choice.id)
				})
				.placeholder("Nest in composition…")
				.text_size(FONT_UI)
				.padding([2, 8])
				.width(Length::Fill)
				.style(widgets::pick_list)
				.menu_style(widgets::menu),
			]
			.spacing(SPACE_1)
			.align_y(Alignment::Center)
			.height(ROW_HEIGHT),
		]
		.spacing(SPACE_1),
	)
	.padding([SPACE_3, SPACE_4 + 2.0])
	.style(widgets::card);

	scrollable(
		column![header, facts, settings, view]
			.spacing(SPACE_5)
			.padding([SPACE_5, SPACE_4 + 2.0]),
	)
	.style(widgets::scrollable)
	.into()
}

/// A setting's pick list, styled as the inspector's.
fn picker<'a, T, L, V>(
	list: iced::widget::PickList<'a, T, L, V, InspectorMessage>,
) -> iced::widget::PickList<'a, T, L, V, InspectorMessage>
where
	T: ToString + PartialEq + Clone,
	L: std::borrow::Borrow<[T]> + 'a,
	V: std::borrow::Borrow<T> + 'a,
{
	list.text_size(FONT_UI)
		.padding([2, 8])
		.width(Length::Fill)
		.style(widgets::pick_list)
		.menu_style(widgets::menu)
}
