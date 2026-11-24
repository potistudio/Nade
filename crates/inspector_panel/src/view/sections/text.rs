//! Text section: content editor, font picker, metrics, direction / alignment, OpenType
//! features, variable axes and fill.

use iced::keyboard;
use iced::widget::text::LineHeight;
use iced::widget::{Space, button, column, container, pick_list, row, slider, text_editor, text_input, tooltip};
use iced::{Alignment, Element, Font, Length, font};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{
	CONTROL_CONTENT_HEIGHT, FONT_TINY, FONT_UI, MONOSPACE_FONT, SPACE_1, SPACE_2, SPACE_3, TEXT_MUTED_COLOR,
	TEXT_SECONDARY_COLOR, WARNING_COLOR,
};
use nade_constants::widgets::{self, button_body_center, ui_label};
use nade_typography::{
	CharacterStyle, FontTag, LineHeightMode, MAX_FONT_WEIGHT, MIN_FONT_WEIGHT, TextAlign, TextDocument,
	VariableAxisInfo, WritingMode,
};

use crate::draggable_number::number_field;
use crate::fonts::WeightChoice;
use crate::state::InspectorUi;
use crate::view::sections::fill::fill_rows;
use crate::view::{ROW_HEIGHT, labelled, labelled_top};
use crate::{InspectorMessage, OpenTypeFeatureKind, TextEdit};

/// Content editor height: about four lines of UI text.
const EDITOR_HEIGHT: f32 = 72.0;
/// Axis names longer than this show their tag instead (the label column is narrow).
const AXIS_LABEL_CHARS: usize = 8;
/// Width of the numeric readout next to an axis slider.
const AXIS_FIELD_WIDTH: f32 = 52.0;
/// Width of square icon buttons.
const ICON_BUTTON_WIDTH: f32 = 24.0;

fn msg(edit: TextEdit) -> InspectorMessage {
	InspectorMessage::Text(edit)
}

/// The 20px control line height required by the design rules.
fn control_line_height() -> LineHeight {
	LineHeight::Absolute(CONTROL_CONTENT_HEIGHT.into())
}

pub(crate) fn text_rows<'a>(document: &'a TextDocument, ui: &'a InspectorUi) -> Element<'a, InspectorMessage> {
	let style = &document.default_style;
	let vertical = document.paragraph.writing_mode.is_vertical();

	let mut groups: Vec<Vec<Element<'a, InspectorMessage>>> = vec![
		vec![content_row(ui)],
		font_rows(style, ui),
		metric_rows(document),
		layout_rows(document),
		vec![feature_row(style, vertical)],
	];
	let axes = variable_axis_rows(style, ui);
	if !axes.is_empty() {
		groups.push(axes);
	}
	// Gradient fills show their first color until the appearance inspector lands.
	groups.push(fill_rows(document.appearance.fill.sample(0.0), ui));

	let mut rows = column![].spacing(SPACE_1 + 1.0);
	for (index, group) in groups.into_iter().enumerate() {
		if index > 0 {
			rows = rows.push(Space::new().height(SPACE_2));
		}
		for item in group {
			rows = rows.push(item);
		}
	}
	rows.into()
}

// ---------------------------------------------------------------------------
// Content
// ---------------------------------------------------------------------------

fn content_row(ui: &InspectorUi) -> Element<'_, InspectorMessage> {
	let editor = text_editor(&ui.text_editor)
		.placeholder("Text")
		.on_action(|action| msg(TextEdit::EditorAction(action)))
		.key_binding(editor_binding)
		.size(FONT_UI)
		.padding([SPACE_2, 7.0])
		.height(EDITOR_HEIGHT)
		.style(widgets::text_editor);
	labelled_top("Content", editor.into())
}

/// Default editor bindings, except that Command + letter shortcuts other than the editing
/// ones (select all / copy / cut / paste) stay uncaptured so app shortcuts (undo, save, …)
/// keep working and never type a letter.
fn editor_binding(key_press: text_editor::KeyPress) -> Option<text_editor::Binding<InspectorMessage>> {
	let is_app_shortcut = key_press.modifiers.command()
		&& matches!(key_press.key, keyboard::Key::Character(_))
		&& !matches!(
			key_press.key.to_latin(key_press.physical_key),
			Some('a' | 'c' | 'x' | 'v')
		);
	if is_app_shortcut {
		return None;
	}
	text_editor::Binding::from_key_press(key_press)
}

// ---------------------------------------------------------------------------
// Font family / style
// ---------------------------------------------------------------------------

fn font_rows<'a>(style: &'a CharacterStyle, ui: &'a InspectorUi) -> Vec<Element<'a, InspectorMessage>> {
	let spec = &style.font;
	let info = ui.font_info(spec);

	let families = ui.filtered_families();
	let family = pick_list(families, Some(spec.family.clone()), |family| {
		msg(TextEdit::SetFontFamily(family))
	})
	.placeholder("No matching font")
	.text_size(FONT_UI)
	.text_line_height(control_line_height())
	.padding([SPACE_1, 8.0])
	.width(Length::Fill)
	.style(widgets::pick_list)
	.menu_style(widgets::menu);

	let mut family_row = row![family].spacing(SPACE_2).align_y(Alignment::Center);
	if info.is_missing {
		family_row = family_row.push(missing_badge());
	}

	let search = text_input("Filter fonts…", &ui.font_search)
		.on_input(|search| msg(TextEdit::SetFontSearch(search)))
		.size(FONT_UI)
		.line_height(control_line_height())
		.padding([SPACE_1, 8.0])
		.width(Length::Fill)
		.style(widgets::search_input);
	let count = ui_label(format!("{}", families.len()), FONT_TINY).color(TEXT_MUTED_COLOR);
	let search_row = row![search, count].spacing(SPACE_2).align_y(Alignment::Center);

	let weights: Vec<WeightChoice> = info.weights.iter().copied().map(WeightChoice).collect();
	let weight = pick_list(weights, Some(WeightChoice(spec.clamped_weight())), |choice| {
		msg(TextEdit::SetFontWeight(choice.0))
	})
	.text_size(FONT_UI)
	.text_line_height(control_line_height())
	.padding([SPACE_1, 8.0])
	.width(Length::Fill)
	.style(widgets::pick_list)
	.menu_style(widgets::menu);
	let italic_label = ui_label("I", FONT_UI + 1.0).font(Font {
		style: font::Style::Italic,
		weight: font::Weight::Semibold,
		..Font::DEFAULT
	});
	let italic = widgets::tip(
		button(button_body_center(italic_label))
			.padding(0)
			.width(ICON_BUTTON_WIDTH + 4.0)
			.height(ROW_HEIGHT)
			.style(widgets::button_toggle(spec.italic))
			.on_press(msg(TextEdit::ToggleItalic)),
		"Italic",
		tooltip::Position::Top,
	);

	vec![
		labelled("Font", family_row.into()),
		labelled("", search_row.into()),
		labelled(
			"Style",
			row![weight, italic].spacing(SPACE_2).align_y(Alignment::Center).into(),
		),
	]
}

fn missing_badge<'a>() -> Element<'a, InspectorMessage> {
	widgets::tip(
		container(ui_label("Missing", FONT_TINY).color(WARNING_COLOR))
			.padding([0.0, SPACE_3])
			.height(CONTROL_CONTENT_HEIGHT)
			.align_y(Alignment::Center)
			.style(widgets::chip_tinted(WARNING_COLOR)),
		"Font not installed: drawn with a fallback",
		tooltip::Position::Top,
	)
}

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------

fn metric_rows<'a>(document: &TextDocument) -> Vec<Element<'a, InspectorMessage>> {
	let style = &document.default_style;
	let font_size = style.font_size;

	let size = row![
		number_field(font_size, |value| msg(TextEdit::SetFontSize(value)))
			.default_value(nade_typography::DEFAULT_FONT_SIZE)
			.suffix(" px")
			.step(0.5)
			.precision(0),
		// Tracking in 1/1000 em.
		number_field(style.tracking, |value| msg(TextEdit::SetTracking(value)))
			.prefix("⇔", TEXT_MUTED_COLOR)
			.default_value(0.0)
			.step(1.0)
			.precision(0),
	]
	.spacing(SPACE_2);

	let line_height = document.paragraph.line_height;
	let is_auto = matches!(line_height, LineHeightMode::Auto(_));
	// モード切り替えでは見た目の行送りを保つ
	let pixels = line_height.resolve(font_size);
	let as_auto = LineHeightMode::Auto(pixels / font_size.max(1.0));
	let as_fixed = LineHeightMode::Fixed(pixels);
	let value = match line_height {
		LineHeightMode::Auto(multiplier) => number_field(multiplier, |value| {
			msg(TextEdit::SetLineHeightMode(LineHeightMode::Auto(value)))
		})
		.default_value(LineHeightMode::default().value())
		.suffix("×")
		.step(0.01)
		.precision(2),
		LineHeightMode::Fixed(pixels) => number_field(pixels, |value| {
			msg(TextEdit::SetLineHeightMode(LineHeightMode::Fixed(value)))
		})
		.default_value(LineHeightMode::default().resolve(font_size))
		.suffix(" px")
		.step(0.5)
		.precision(1),
	};
	let leading = row![
		segment(
			"Auto",
			is_auto,
			msg(TextEdit::SetLineHeightMode(as_auto)),
			"Multiple of the font size"
		),
		segment("Fixed", !is_auto, msg(TextEdit::SetLineHeightMode(as_fixed)), "Pixels"),
		value,
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);

	vec![labelled("Size", size.into()), labelled("Leading", leading.into())]
}

// ---------------------------------------------------------------------------
// Direction / alignment
// ---------------------------------------------------------------------------

fn layout_rows<'a>(document: &TextDocument) -> Vec<Element<'a, InspectorMessage>> {
	let mode = document.paragraph.writing_mode;
	let direction = row![
		fill_segment(
			"H",
			mode == WritingMode::HorizontalTb,
			msg(TextEdit::SetWritingMode(WritingMode::HorizontalTb)),
			"Horizontal",
		),
		fill_segment(
			"V",
			mode == WritingMode::VerticalRl,
			msg(TextEdit::SetWritingMode(WritingMode::VerticalRl)),
			"Vertical (right to left)",
		),
	]
	.spacing(SPACE_1);

	let align = document.paragraph.alignment;
	let align_row = row(
		[TextAlign::Start, TextAlign::Center, TextAlign::End, TextAlign::Justify]
			.into_iter()
			.map(|choice| {
				let (label, tip) = align_label(choice, mode.is_vertical());
				fill_segment(label, align == choice, msg(TextEdit::SetTextAlign(choice)), tip)
			}),
	)
	.spacing(SPACE_1);

	vec![
		labelled("Direction", direction.into()),
		labelled("Align", align_row.into()),
	]
}

/// Short label and tooltip of an alignment, named for the writing direction.
fn align_label(align: TextAlign, vertical: bool) -> (&'static str, &'static str) {
	match (align, vertical) {
		(TextAlign::Start, false) => ("Left", "Align Left"),
		(TextAlign::Center, false) => ("Center", "Align Center"),
		(TextAlign::End, false) => ("Right", "Align Right"),
		(TextAlign::Start, true) => ("Top", "Align Top"),
		(TextAlign::Center, true) => ("Middle", "Align Middle"),
		(TextAlign::End, true) => ("Bottom", "Align Bottom"),
		(TextAlign::Justify, _) => ("Justify", "Justify (last line aligned to start)"),
	}
}

// ---------------------------------------------------------------------------
// OpenType features
// ---------------------------------------------------------------------------

fn feature_row<'a>(style: &CharacterStyle, vertical: bool) -> Element<'a, InspectorMessage> {
	let chips = row(OpenTypeFeatureKind::ALL.into_iter().map(|kind| {
		let label = ui_label(kind.tag(vertical), FONT_UI).font(MONOSPACE_FONT);
		widgets::tip(
			button(button_body_center(label))
				.padding(0)
				.width(Length::Fill)
				.height(ROW_HEIGHT)
				.style(widgets::button_toggle(kind.is_enabled(&style.features)))
				.on_press(msg(TextEdit::ToggleFeature(kind))),
			kind.label(),
			tooltip::Position::Top,
		)
	}))
	.spacing(SPACE_1);
	labelled("Features", chips.into())
}

// ---------------------------------------------------------------------------
// Variable font axes
// ---------------------------------------------------------------------------

fn variable_axis_rows<'a>(style: &CharacterStyle, ui: &InspectorUi) -> Vec<Element<'a, InspectorMessage>> {
	let info = ui.font_info(&style.font);
	if info.axes.is_empty() {
		return Vec::new();
	}

	let caption = row![
		ui_label(
			format!(
				"{} axis{}",
				info.axes.len(),
				if info.axes.len() == 1 { "" } else { "es" }
			),
			FONT_UI,
		)
		.color(TEXT_MUTED_COLOR)
		.width(Length::Fill),
		icon_button(Icon::Reset, "Reset Axes", msg(TextEdit::ResetVariationAxes)),
	]
	.align_y(Alignment::Center);

	let mut rows = vec![labelled("Variable", caption.into())];
	rows.extend(info.axes.iter().map(|axis| axis_row(axis, style)));
	rows
}

fn axis_row<'a>(axis: &VariableAxisInfo, style: &CharacterStyle) -> Element<'a, InspectorMessage> {
	let tag = axis.tag;
	let value = axis_value(axis, style);
	let wide = axis.max_value - axis.min_value > 50.0;
	let (step, precision) = if wide { (1.0, 0) } else { (0.1, 1) };

	let rail = slider(axis.min_value..=axis.max_value, value, move |value| {
		msg(TextEdit::SetVariationAxis { tag, value })
	})
	.step(step)
	.height(CONTROL_CONTENT_HEIGHT)
	.width(Length::Fill)
	.style(widgets::slider);
	let field = number_field(value, move |value| msg(TextEdit::SetVariationAxis { tag, value }))
		.default_value(axis.default_value)
		.step(step)
		.precision(precision)
		.width(AXIS_FIELD_WIDTH);
	let reset = icon_button(
		Icon::Reset,
		"Reset Axis",
		msg(TextEdit::SetVariationAxis {
			tag,
			value: axis.default_value,
		}),
	);

	let label = if axis.name.chars().count() > AXIS_LABEL_CHARS {
		axis.tag.as_str().trim().to_string()
	} else {
		axis.name.clone()
	};
	labelled(
		label,
		row![rail, field, reset]
			.spacing(SPACE_2)
			.align_y(Alignment::Center)
			.into(),
	)
}

/// Current coordinate of `axis`: the explicit variation, `wght` from the weight, else the
/// font default.
fn axis_value(axis: &VariableAxisInfo, style: &CharacterStyle) -> f32 {
	let value = style.font.variation(axis.tag).unwrap_or_else(|| {
		if axis.tag == FontTag::WEIGHT {
			f32::from(style.font.weight.clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT))
		} else {
			axis.default_value
		}
	});
	value.clamp(axis.min_value, axis.max_value)
}

// ---------------------------------------------------------------------------
// Buttons
// ---------------------------------------------------------------------------

/// Shrink-width toggle segment.
fn segment<'a>(
	label: &'a str,
	active: bool,
	on_press: InspectorMessage,
	tip: &'a str,
) -> Element<'a, InspectorMessage> {
	toggle_button(label, active, on_press, tip, Length::Shrink)
}

/// Toggle segment sharing the row width evenly.
fn fill_segment<'a>(
	label: &'a str,
	active: bool,
	on_press: InspectorMessage,
	tip: &'a str,
) -> Element<'a, InspectorMessage> {
	toggle_button(label, active, on_press, tip, Length::Fill)
}

fn toggle_button<'a>(
	label: &'a str,
	active: bool,
	on_press: InspectorMessage,
	tip: &'a str,
	width: Length,
) -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(ui_label(label, FONT_UI)))
			.padding([0.0, SPACE_3])
			.width(width)
			.height(ROW_HEIGHT)
			.style(widgets::button_toggle(active))
			.on_press(on_press),
		tip,
		tooltip::Position::Top,
	)
}

fn icon_button<'a>(glyph: Icon, tip: &'a str, on_press: InspectorMessage) -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(icon(glyph, 12.0, TEXT_SECONDARY_COLOR)))
			.padding(0)
			.width(ICON_BUTTON_WIDTH)
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press(on_press),
		tip,
		tooltip::Position::Left,
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn axis(tag: FontTag) -> VariableAxisInfo {
		VariableAxisInfo {
			tag,
			name: "Axis".to_string(),
			min_value: 100.0,
			default_value: 400.0,
			max_value: 900.0,
			hidden: false,
		}
	}

	#[test]
	fn axis_value_prefers_variation_then_weight_then_default() {
		let mut style = CharacterStyle::default();
		style.font.weight = 700;
		assert_eq!(axis_value(&axis(FontTag::WEIGHT), &style), 700.0);
		assert_eq!(axis_value(&axis(FontTag::WIDTH), &style), 400.0);

		style.font.set_variation(FontTag::WIDTH, 2000.0);
		assert_eq!(axis_value(&axis(FontTag::WIDTH), &style), 900.0);
	}

	#[test]
	fn alignment_labels_follow_the_writing_mode() {
		assert_eq!(align_label(TextAlign::Start, false).0, "Left");
		assert_eq!(align_label(TextAlign::End, true).0, "Bottom");
	}
}
