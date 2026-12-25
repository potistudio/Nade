//! Footage section: source file facts and how the asset's footage is read
//! (its input color).

use iced::widget::{button, column, pick_list, tooltip};
use iced::{Element, Length};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{
	FONT_TINY, FONT_UI, SPACE_1, TEXT_MUTED_COLOR, TEXT_PRIMARY_COLOR, TEXT_SECONDARY_COLOR, WARNING_COLOR,
};
use nade_constants::widgets::{self, button_body_center, mono_label, ui_label};
use nade_core::color::{InputColor, InputColorSpace, ViewTransform};
use nade_domain::{Instance, MediaKind, MediaSource};

use crate::InspectorMessage;
use crate::draggable_number::number_field;
use crate::target::PassChoice;
use crate::view::{ROW_HEIGHT, labelled};

pub(crate) fn fit_button<'a>() -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(icon(Icon::Fit, 12.0, TEXT_SECONDARY_COLOR)))
			.padding(0)
			.width(24)
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press(InspectorMessage::FitToComposition),
		"Fit to Composition",
		tooltip::Position::Left,
	)
}

/// An entry of the footage "View" picker: a view transform, or none.
#[derive(Debug, Clone, Copy, PartialEq)]
struct InputViewChoice(Option<ViewTransform>);

impl std::fmt::Display for InputViewChoice {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self.0 {
			Some(transform) => f.write_str(transform.label()),
			None => f.write_str("None"),
		}
	}
}

pub(crate) fn footage_rows<'a>(
	source: &'a MediaSource,
	instance: &Instance,
	fps: f32,
	passes: &'a [String],
	color: InputColor,
	view_unavailable: Option<String>,
) -> Element<'a, InspectorMessage> {
	let fact = |label: &'a str, value: String| -> Element<'a, InspectorMessage> {
		labelled(label, mono_label(value, FONT_UI).color(TEXT_PRIMARY_COLOR).into())
	};
	let file = match &source.sequence {
		Some(sequence) => sequence.pattern_name(),
		None => source
			.path
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default(),
	};

	let mut rows = column![labelled(
		"File",
		ui_label(file, FONT_UI)
			.color(TEXT_PRIMARY_COLOR)
			.wrapping(iced::widget::text::Wrapping::None)
			.into()
	)]
	.spacing(SPACE_1);
	if !passes.is_empty() {
		// マルチレイヤー EXR のどのパスを映すか、置いたあとでも選び直せる
		let shown = source
			.exr_layer
			.as_ref()
			.or_else(|| nade_core::default_exr_pass(passes))
			.cloned()
			.map(PassChoice);
		let choices: Vec<PassChoice> = passes.iter().cloned().map(PassChoice).collect();
		let picker = pick_list(choices, shown, |choice: PassChoice| {
			InspectorMessage::SetExrLayer(choice.0)
		})
		.text_size(FONT_UI)
		.padding([2, 8])
		.width(Length::Fill)
		.style(widgets::pick_list)
		.menu_style(widgets::menu);
		rows = rows.push(labelled("Layer", picker.into()));
	} else if let Some(layer) = &source.exr_layer {
		rows = rows.push(fact("Layer", nade_core::exr_pass_label(layer)));
	}
	if source.kind != MediaKind::Audio {
		rows = rows.push(fact("Size", format!("{} × {}", source.info.width, source.info.height)));
		rows = rows.push(input_color_rows(source, color, view_unavailable));
	}
	if let Some(rate) = source
		.info
		.fps
		.filter(|_| matches!(source.kind, MediaKind::Video | MediaKind::ImageSequence))
	{
		rows = rows.push(fact("Rate", format!("{rate:.2} fps")));
	}
	if let Some(sequence) = &source.sequence {
		rows = rows.push(fact("Frames", sequence.frame_count().to_string()));
		let missing = sequence.missing_count();
		if missing > 0 {
			// 欠けたフレームは直前のフレームを表示している
			rows = rows.push(labelled(
				"Missing",
				mono_label(format!("{missing} (holding previous)"), FONT_UI)
					.color(WARNING_COLOR)
					.into(),
			));
		}
	}
	if let Some(duration) = source.info.duration.filter(|_| source.kind != MediaKind::Image) {
		rows = rows.push(fact("Length", nade_core::timecode::format(duration, fps)));
		rows = rows.push(fact("In", nade_core::timecode::format(instance.source_offset, fps)));
	}
	if source.has_audio() {
		rows = rows.push(fact("Audio", "Yes".to_string()));
	}
	rows.into()
}

/// Color space and input view of the layer's asset (every layer made from
/// it follows them).
fn input_color_rows<'a>(
	source: &'a MediaSource,
	color: InputColor,
	view_unavailable: Option<String>,
) -> Element<'a, InspectorMessage> {
	let note = |text: String, tint| -> Element<'a, InspectorMessage> {
		labelled(
			"",
			ui_label(text, FONT_TINY + 1.0).color(tint).width(Length::Fill).into(),
		)
	};
	let mut rows = column![labelled(
		"Color",
		picker(pick_list(
			InputColorSpace::ALL,
			Some(color.space),
			InspectorMessage::SetFootageColorSpace
		))
		.into(),
	)]
	.spacing(SPACE_1);
	if source.exr_layer.as_deref().is_some_and(nade_core::is_data_pass) {
		// データのパスは設定によらず色として扱わない
		rows = rows.push(note(
			"Data pass: read as Non-Color, without the view".to_string(),
			TEXT_MUTED_COLOR,
		));
	}
	let views: Vec<InputViewChoice> = std::iter::once(InputViewChoice(None))
		.chain(
			ViewTransform::ALL
				.into_iter()
				.map(|transform| InputViewChoice(Some(transform))),
		)
		.collect();
	rows = rows.push(labelled(
		"View",
		picker(pick_list(
			views,
			Some(InputViewChoice(color.view.map(|view| view.transform))),
			|choice: InputViewChoice| InspectorMessage::SetFootageView(choice.0),
		))
		.into(),
	));
	if let Some(view) = color.view {
		if let Some(reason) = view_unavailable {
			rows = rows.push(note(format!("{reason}. Coming in without it."), WARNING_COLOR));
		}
		let looks = view.transform.looks();
		if looks.len() > 1 {
			rows = rows.push(labelled(
				"Look",
				picker(pick_list(
					looks,
					Some(view.effective_look()),
					InspectorMessage::SetFootageLook,
				))
				.into(),
			));
		}
		rows = rows.push(labelled(
			"Exposure",
			number_field(view.exposure, InspectorMessage::SetFootageExposure)
				.default_value(0.0)
				.step(0.01)
				.precision(2)
				.into(),
		));
	}
	rows.into()
}

/// A footage pick list, styled as the inspector's.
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
