//! Text section: content editor, font picker, metrics, direction / alignment, OpenType
//! features, variable axes and appearance (fill, strokes, background box, decorations).

use iced::keyboard;
use iced::widget::text::LineHeight;
use iced::widget::{Space, button, column, container, pick_list, row, slider, text_editor, text_input, tooltip};
use iced::{Alignment, Element, Font, Length, font};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{
	ACCENT_BRIGHT_COLOR, CONTROL_CONTENT_HEIGHT, FONT_TINY, FONT_UI, MONOSPACE_FONT, SPACE_1, SPACE_2, SPACE_3,
	SPACE_4, TEXT_MUTED_COLOR, TEXT_PRIMARY_COLOR_INVERTED, TEXT_SECONDARY_COLOR, WARNING_COLOR,
};
use nade_constants::widgets::{self, button_body_center, ui_label};
use nade_typography::{
	BlockAlign, BoxMode, CharacterStyle, FontTag, LineBreakMode, LineHeightMode, OverflowMode, TextAlign, TextDocument,
	TextOrientation, TextPropertyChannel, TextStylePreset, TextTransform, VariableAxisInfo, WritingMode,
};
use std::fmt;
use std::ops::Range;

use crate::draggable_number::{KeyState, number_field};
use crate::fonts::{WeightChoice, axis_value};
use crate::state::InspectorUi;
use crate::target::LayerTarget;
use crate::view::sections::key_cluster::{RowKeys, key_cluster};
use crate::view::sections::text_animators::animator_rows;
use crate::view::sections::text_appearance::appearance_groups;
use crate::view::{LABEL_WIDTH, ROW_HEIGHT, keyed, labelled};
use crate::{InspectorMessage, OpenTypeFeatureKind, TextEdit, TextPropertyKeyGroup};

/// Content editor height: about four lines of UI text.
const EDITOR_HEIGHT: f32 = 72.0;
/// Axis names longer than this show their tag instead (the label column is narrow).
const AXIS_LABEL_CHARS: usize = 8;
/// Width of the numeric readout next to an axis slider.
const AXIS_FIELD_WIDTH: f32 = 52.0;
/// Width of square icon buttons.
const ICON_BUTTON_WIDTH: f32 = 24.0;
/// Point text that turns into an area box is about this many em wide …
const AREA_WIDTH_EM: f32 = 10.0;
/// … and this many lines tall.
const AREA_HEIGHT_LINES: f32 = 2.0;
/// Automatic tate-chu-yoko run lengths: `0` disables it, `2` is the usual choice.
const TCY_AUTO_CHOICES: [(u8, &str, &str); 5] = [
	(0, "0", "No automatic tate-chu-yoko"),
	(1, "1", "Set single ASCII digits upright"),
	(2, "2", "Set runs of up to 2 ASCII digits upright"),
	(3, "3", "Set runs of up to 3 ASCII digits upright"),
	(4, "4", "Set runs of up to 4 ASCII digits upright"),
];

fn msg(edit: TextEdit) -> InspectorMessage {
	InspectorMessage::Text(edit)
}

/// The 20px control line height required by the design rules.
fn control_line_height() -> LineHeight {
	LineHeight::Absolute(CONTROL_CONTENT_HEIGHT.into())
}

pub(crate) fn text_rows<'a>(
	layer: &LayerTarget<'a>,
	document: &'a TextDocument,
	ui: &'a InspectorUi,
) -> Element<'a, InspectorMessage> {
	let time = layer.time;
	let selection = layer.text_selection.clone();
	let vertical = document.paragraph.writing_mode.is_vertical();
	// 選択範囲があれば、その先頭文字の実際のスタイルを表示・編集する
	let selection = selection.filter(|range| range.start < range.end && range.end <= document.text.len());
	let evaluated = selection.as_ref().map(|_| document.evaluate(time));
	let selected_style = selection
		.as_ref()
		.zip(evaluated.as_ref())
		.map(|(range, evaluated)| evaluated.style_at(range.start));
	let style = selected_style.as_ref().unwrap_or(&document.default_style);
	let selected_fill = selection
		.as_ref()
		.zip(evaluated.as_ref())
		.map(|(range, evaluated)| evaluated.fill_color_at(range.start, 0.0));

	// 選択範囲の編集中はスタイルが範囲のものになるので、キーフレームは出さない
	let keyframed = selection.is_none();

	let mut preset_group = preset_rows(ui);
	preset_group.push(content_row(document, time, ui));
	let mut groups: Vec<Vec<Element<'a, InspectorMessage>>> = vec![preset_group];
	if let Some(range) = &selection {
		groups[0].push(selection_row(document, range.clone()));
	}
	groups.extend([
		font_rows(document, style, time, keyframed, ui),
		metric_rows(document, style, time, keyframed),
		layout_rows(document, style),
		character_rows(style),
		vec![feature_row(style, vertical)],
	]);
	let axes = variable_axis_rows(document, style, time, keyframed, ui);
	if !axes.is_empty() {
		groups.push(axes);
	}
	// Synthetic styling is not a font feature, so it follows every font-backed control and
	// gets its own captioned group.
	groups.push(synthetic_rows(style));
	groups.extend(appearance_groups(
		document,
		&style.decoration,
		selected_fill,
		ui,
		time,
		keyframed,
	));
	groups.push(vec![animator_rows(document, layer.instance.id(), time, ui)]);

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
// Text style presets
// ---------------------------------------------------------------------------

/// A row of the preset picker: the preset and whether it comes from the user library (only
/// those can be deleted).
#[derive(Debug, Clone)]
struct PresetChoice {
	preset: TextStylePreset,
	user: bool,
}

impl PresetChoice {
	fn builtin(preset: &TextStylePreset) -> Self {
		Self {
			preset: preset.clone(),
			user: false,
		}
	}

	fn user(preset: &TextStylePreset) -> Self {
		Self {
			preset: preset.clone(),
			user: true,
		}
	}
}

impl PartialEq for PresetChoice {
	fn eq(&self, other: &Self) -> bool {
		self.user == other.user && self.preset.name == other.preset.name
	}
}

impl fmt::Display for PresetChoice {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(&self.preset.name)
	}
}

/// The preset row at the top of the section: picker, save toggle and (for a user preset)
/// delete, plus the inline save bar while it is open.
fn preset_rows<'a>(ui: &'a InspectorUi) -> Vec<Element<'a, InspectorMessage>> {
	let builtins = ui.builtin_presets();
	let users = ui.user_presets();
	let options: Vec<PresetChoice> = builtins
		.iter()
		.map(PresetChoice::builtin)
		.chain(users.iter().map(PresetChoice::user))
		.collect();
	// Built-in presets are applied but never selected: only user presets can be deleted.
	let selected = ui
		.selected_user_preset
		.as_ref()
		.and_then(|name| users.iter().find(|preset| &preset.name == name).map(PresetChoice::user));

	let picker = pick_list(options, selected.clone(), |choice: PresetChoice| {
		msg(TextEdit::ApplyPreset(Box::new(choice.preset)))
	})
	.placeholder("Choose a preset")
	.text_size(FONT_UI)
	.text_line_height(control_line_height())
	.padding([SPACE_1, 8.0])
	.width(Length::Fill)
	.style(widgets::pick_list)
	.menu_style(widgets::menu);

	let mut controls = row![
		picker,
		preset_button(
			Icon::Save,
			"Save the current look as a preset",
			ui.preset_save_open,
			msg(TextEdit::TogglePresetSave),
		),
	]
	.spacing(SPACE_2)
	.align_y(Alignment::Center);
	if let Some(choice) = selected {
		controls = controls.push(preset_button(
			Icon::Trash,
			"Delete this user preset",
			false,
			msg(TextEdit::DeleteUserPreset(choice.preset.name)),
		));
	}

	let mut rows = vec![labelled("Preset", controls.into())];
	if ui.preset_save_open {
		rows.push(save_bar(ui));
	}
	rows
}

/// Inline save bar: a name field and the confirm button (disabled while the name is empty).
fn save_bar<'a>(ui: &'a InspectorUi) -> Element<'a, InspectorMessage> {
	let name = ui.preset_name_draft.trim().to_string();
	let save = (!name.is_empty()).then(|| msg(TextEdit::SaveUserPreset(name)));
	let input = text_input("Preset name…", &ui.preset_name_draft)
		.on_input(|draft| msg(TextEdit::SetPresetNameDraft(draft)))
		.on_submit_maybe(save.clone())
		.size(FONT_UI)
		.line_height(control_line_height())
		.padding([SPACE_1, 8.0])
		.width(Length::Fill)
		.style(widgets::text_input);
	let confirm = widgets::tip(
		button(button_body_center(icon(Icon::Check, 12.0, TEXT_PRIMARY_COLOR_INVERTED)))
			.padding(0)
			.width(CONTROL_CONTENT_HEIGHT)
			.height(ROW_HEIGHT)
			.style(widgets::button_accent)
			.on_press_maybe(save),
		"Save preset",
		tooltip::Position::Left,
	);
	labelled(
		"Save as",
		row![input, confirm].spacing(SPACE_2).align_y(Alignment::Center).into(),
	)
}

/// Compact square icon button of the preset row (20 × row height).
fn preset_button<'a>(
	glyph: Icon,
	tip: &'a str,
	active: bool,
	on_press: InspectorMessage,
) -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(icon(glyph, 12.0, TEXT_SECONDARY_COLOR)))
			.padding(0)
			.width(CONTROL_CONTENT_HEIGHT)
			.height(ROW_HEIGHT)
			.style(widgets::button_toggle(active))
			.on_press(on_press),
		tip,
		tooltip::Position::Left,
	)
}

// ---------------------------------------------------------------------------
// Content
// ---------------------------------------------------------------------------

fn content_row<'a>(document: &'a TextDocument, time: f32, ui: &'a InspectorUi) -> Element<'a, InspectorMessage> {
	let editor = text_editor(&ui.text_editor)
		.placeholder("Text")
		.on_action(|action| msg(TextEdit::EditorAction(action)))
		.key_binding(editor_binding)
		.size(FONT_UI)
		.padding([SPACE_2, 7.0])
		.height(EDITOR_HEIGHT)
		.style(widgets::text_editor);
	let track = &document.source_text;
	let keys = RowKeys {
		animated: !track.is_empty(),
		on_key: track.has_key_at(time),
		previous: track.previous_key_time(time).is_some(),
		next: track.next_key_time(time).is_some(),
	};
	let cluster = key_cluster(keys, msg(TextEdit::ToggleSourceTextKey), |forward| {
		msg(TextEdit::JumpToSourceTextKey { forward })
	});
	row![
		cluster,
		container(ui_label("Content", FONT_UI).color(TEXT_SECONDARY_COLOR))
			.width(LABEL_WIDTH)
			.height(ROW_HEIGHT)
			.align_y(Alignment::Center),
		editor,
	]
	.spacing(SPACE_2)
	.align_y(Alignment::Start)
	.into()
}

// ---------------------------------------------------------------------------
// Keyframes
// ---------------------------------------------------------------------------

/// Whether `channel` is animated and has a key on the playhead.
pub(crate) fn property_key_state(document: &TextDocument, channel: TextPropertyChannel, time: f32) -> KeyState {
	if !document.animation.is_animated(channel) {
		return KeyState::Static;
	}
	if document.has_property_key_at(channel, time) {
		KeyState::OnKey
	} else {
		KeyState::Animated
	}
}

/// Key state of a row keying several channels (a color): on a key when any channel is,
/// animated when any channel is.
pub(crate) fn group_key_state(document: &TextDocument, group: TextPropertyKeyGroup, time: f32) -> KeyState {
	group
		.channels()
		.into_iter()
		.map(|channel| property_key_state(document, channel, time))
		.fold(KeyState::Static, |state, channel| match (state, channel) {
			(KeyState::OnKey, _) | (_, KeyState::OnKey) => KeyState::OnKey,
			(KeyState::Animated, _) | (_, KeyState::Animated) => KeyState::Animated,
			_ => KeyState::Static,
		})
}

/// Value and key state a character metric row shows: the channel evaluated at `time` for the
/// layer's default style (`keyframed`), or the selected text's own `span_value` (static: span
/// styles are never keyed).
fn style_readout(
	document: &TextDocument,
	channel: TextPropertyChannel,
	span_value: f32,
	time: f32,
	keyframed: bool,
) -> (f32, KeyState) {
	if !keyframed {
		return (span_value, KeyState::Static);
	}
	(
		document.property_at(channel, time).unwrap_or(span_value),
		property_key_state(document, channel, time),
	)
}

/// Value and key state of a variable axis row. Only an animated axis reads its curve; an unset
/// static axis shows its real coordinate ([`axis_value`]: the weight for `wght`, else the font
/// default), never the `0.0` an unset channel evaluates to.
fn axis_readout(
	document: &TextDocument,
	axis: &VariableAxisInfo,
	style: &CharacterStyle,
	time: f32,
	keyframed: bool,
) -> (f32, KeyState) {
	let fallback = axis_value(axis, style);
	let channel = TextPropertyChannel::Variation(axis.tag);
	if !keyframed {
		return (fallback, KeyState::Static);
	}
	if !document.animation.is_animated(channel) {
		return (fallback, KeyState::Static);
	}
	let value = document.property_at(channel, time).unwrap_or(fallback);
	(
		value.clamp(axis.min_value, axis.max_value),
		property_key_state(document, channel, time),
	)
}

/// `[‹][◆][›]` of a layer property row (every channel of `group`).
pub(crate) fn property_key_cluster<'a>(
	document: &TextDocument,
	group: TextPropertyKeyGroup,
	time: f32,
) -> Element<'a, InspectorMessage> {
	let channels = group.channels();
	let has_adjacent = |forward: bool| {
		channels.iter().any(|channel| {
			document.animation.curve(*channel).is_some_and(|curve| {
				if forward {
					curve.next_key_time(time).is_some()
				} else {
					curve.previous_key_time(time).is_some()
				}
			})
		})
	};
	let keys = RowKeys {
		animated: channels.iter().any(|channel| document.animation.is_animated(*channel)),
		on_key: channels
			.iter()
			.any(|channel| document.has_property_key_at(*channel, time)),
		previous: has_adjacent(false),
		next: has_adjacent(true),
	};
	key_cluster(keys, msg(TextEdit::TogglePropertyKey(group)), move |forward| {
		msg(TextEdit::JumpToPropertyKey { group, forward })
	})
}

/// Whether `group`'s key cluster is shown. Character groups (size, tracking, axes, fill) only
/// key the layer's default style, so they hide it while text is selected (`keyframed` false:
/// the row then shows the selection's static span style); layer-level groups (leading,
/// strokes) never change with the selection and always show it.
pub(crate) fn shows_key_cluster(group: TextPropertyKeyGroup, keyframed: bool) -> bool {
	keyframed
		|| matches!(
			group,
			TextPropertyKeyGroup::LineHeight
				| TextPropertyKeyGroup::StrokeWidth(_)
				| TextPropertyKeyGroup::StrokeColor(_)
		)
}

/// A labelled row with `group`'s key cluster in front (or an empty gap while text is selected,
/// see [`shows_key_cluster`]).
fn property_row<'a>(
	document: &TextDocument,
	group: TextPropertyKeyGroup,
	time: f32,
	keyframed: bool,
	label: impl iced::widget::text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	if shows_key_cluster(group, keyframed) {
		keyed(property_key_cluster(document, group, time), label, content)
	} else {
		labelled(label, content)
	}
}

/// Default editor bindings, except that Command + letter shortcuts other than the editing
/// ones (select all / copy / cut / paste) stay uncaptured so app shortcuts (undo, save, …)
/// keep working and never type a letter.
fn editor_binding(key_press: text_editor::KeyPress) -> Option<text_editor::Binding<InspectorMessage>> {
	let is_app_shortcut = key_press.modifiers.command()
		&& matches!(key_press.key, keyboard::Key::Character(_))
		&& !matches!(
			key_press
				.key
				.to_latin(key_press.physical_key)
				.map(|latin| latin.to_ascii_lowercase()),
			Some('a' | 'c' | 'x' | 'v')
		);
	if is_app_shortcut {
		return None;
	}
	text_editor::Binding::from_key_press(key_press)
}

/// Chip with the selected character count and the button that clears the selection's span
/// styles (shown while text is selected inline in the viewer).
fn selection_row<'a>(document: &TextDocument, range: Range<usize>) -> Element<'a, InspectorMessage> {
	let count = document.text.get(range).map_or(0, |selected| selected.chars().count());
	let chip = container(
		ui_label(
			format!("Selection ({count} char{})", if count == 1 { "" } else { "s" }),
			FONT_TINY,
		)
		.color(ACCENT_BRIGHT_COLOR),
	)
	.padding([0.0, SPACE_3])
	.height(CONTROL_CONTENT_HEIGHT)
	.align_y(Alignment::Center)
	.style(widgets::chip_tinted(ACCENT_BRIGHT_COLOR));
	let clear = widgets::tip(
		button(button_body_center(ui_label("Clear Span", FONT_UI)))
			.padding([0.0, SPACE_3])
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press(msg(TextEdit::ClearSelectionStyle)),
		"Reset the selected text to the layer's style",
		tooltip::Position::Top,
	);
	labelled(
		"Editing",
		row![chip, Space::new().width(Length::Fill), clear]
			.spacing(SPACE_2)
			.align_y(Alignment::Center)
			.into(),
	)
}

// ---------------------------------------------------------------------------
// Font family / weight / italic
// ---------------------------------------------------------------------------

fn font_rows<'a>(
	document: &TextDocument,
	style: &CharacterStyle,
	time: f32,
	keyframed: bool,
	ui: &'a InspectorUi,
) -> Vec<Element<'a, InspectorMessage>> {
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

	let mut family_row = row![family, italic].spacing(SPACE_2).align_y(Alignment::Center);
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

	// Weight is one concept: static faces pick a named weight, variable faces drag `wght`.
	// Either way the key cluster keys the same axis, and the Variable group never repeats it.
	let weight_row = match &info.weight_axis {
		Some(axis) => {
			let (value, key_state) = axis_readout(document, axis, style, time, keyframed);
			let wide = axis.max_value - axis.min_value > 50.0;
			let (step, precision) = if wide { (1.0, 0) } else { (0.1, 1) };
			let rail = slider(axis.min_value..=axis.max_value, value, |value| {
				msg(TextEdit::SetVariationAxis {
					tag: FontTag::WEIGHT,
					value,
				})
			})
			.step(step)
			.height(CONTROL_CONTENT_HEIGHT)
			.width(Length::Fill)
			.style(widgets::slider);
			let field = number_field(value, |value| {
				msg(TextEdit::SetVariationAxis {
					tag: FontTag::WEIGHT,
					value,
				})
			})
			.default_value(axis.default_value)
			.step(step)
			.precision(precision)
			.width(AXIS_FIELD_WIDTH)
			.key_state(key_state);
			property_row(
				document,
				TextPropertyKeyGroup::Variation(FontTag::WEIGHT),
				time,
				keyframed,
				"Weight",
				row![rail, field].spacing(SPACE_2).align_y(Alignment::Center).into(),
			)
		}
		None => {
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
			labelled("Weight", weight.into())
		}
	};

	vec![
		labelled("Font", family_row.into()),
		labelled("", search_row.into()),
		weight_row,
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

fn metric_rows<'a>(
	document: &TextDocument,
	style: &CharacterStyle,
	time: f32,
	keyframed: bool,
) -> Vec<Element<'a, InspectorMessage>> {
	// アニメーションしている値は現在時刻の評価値を見せる（選択範囲の編集中はその範囲の値）
	let (font_size, size_keys) = style_readout(
		document,
		TextPropertyChannel::FontSize,
		style.font_size,
		time,
		keyframed,
	);
	let (tracking, track_keys) =
		style_readout(document, TextPropertyChannel::Tracking, style.tracking, time, keyframed);

	let size = number_field(font_size, |value| msg(TextEdit::SetFontSize(value)))
		.default_value(nade_typography::DEFAULT_FONT_SIZE)
		.suffix(" px")
		.step(0.5)
		.precision(0)
		.key_state(size_keys)
		.into();
	// Tracking in 1/1000 em.
	let track = number_field(tracking, |value| msg(TextEdit::SetTracking(value)))
		.prefix("⇔", TEXT_MUTED_COLOR)
		.default_value(0.0)
		.step(1.0)
		.precision(0)
		.key_state(track_keys)
		.into();

	let mode = document.paragraph.line_height;
	let is_auto = matches!(mode, LineHeightMode::Auto(_));
	let line_height = mode.with_value(
		document
			.property_at(TextPropertyChannel::LineHeight, time)
			.unwrap_or_else(|| mode.value()),
	);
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
	}
	.key_state(property_key_state(document, TextPropertyChannel::LineHeight, time));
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

	vec![
		property_row(document, TextPropertyKeyGroup::FontSize, time, keyframed, "Size", size),
		property_row(
			document,
			TextPropertyKeyGroup::Tracking,
			time,
			keyframed,
			"Track",
			track,
		),
		property_row(
			document,
			TextPropertyKeyGroup::LineHeight,
			time,
			keyframed,
			"Lead",
			leading.into(),
		),
	]
}

// ---------------------------------------------------------------------------
// Direction / alignment
// ---------------------------------------------------------------------------

fn layout_rows<'a>(document: &TextDocument, style: &CharacterStyle) -> Vec<Element<'a, InspectorMessage>> {
	let paragraph = &document.paragraph;
	let mode = paragraph.writing_mode;
	let vertical = mode.is_vertical();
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

	let align = paragraph.alignment;
	let align_row = row(
		[TextAlign::Start, TextAlign::Center, TextAlign::End, TextAlign::Justify]
			.into_iter()
			.map(|choice| {
				let (label, tip) = align_label(choice, vertical);
				fill_segment(label, align == choice, msg(TextEdit::SetTextAlign(choice)), tip)
			}),
	)
	.spacing(SPACE_1);

	let is_area = matches!(paragraph.box_mode, BoxMode::Area { .. });
	let box_row = row![
		fill_segment(
			"Point",
			!is_area,
			msg(TextEdit::SetBoxMode(BoxMode::Point)),
			"Point text: grows freely, breaks only at newlines",
		),
		fill_segment(
			"Area",
			is_area,
			msg(TextEdit::SetBoxMode(default_area(document))),
			"Area text: wraps inside a box",
		),
	]
	.spacing(SPACE_1);

	let mut rows = vec![
		labelled("Direction", direction.into()),
		labelled("Align", align_row.into()),
		labelled("Box", box_row.into()),
	];

	if let BoxMode::Area {
		width,
		height,
		overflow,
	} = paragraph.box_mode
	{
		let size = row![
			number_field(width, move |value| {
				msg(TextEdit::SetAreaSize { width: value, height })
			})
			.prefix("W", TEXT_MUTED_COLOR)
			.default_value(default_area_size(document)[0])
			.suffix(" px")
			.step(1.0)
			.precision(0),
			number_field(height, move |value| {
				msg(TextEdit::SetAreaSize { width, height: value })
			})
			.prefix("H", TEXT_MUTED_COLOR)
			.default_value(default_area_size(document)[1])
			.suffix(" px")
			.step(1.0)
			.precision(0),
		]
		.spacing(SPACE_2);
		rows.push(labelled("Size", size.into()));

		let overflow_row = row![
			fill_segment(
				"Visible",
				overflow == OverflowMode::Visible,
				msg(TextEdit::SetOverflowMode(OverflowMode::Visible)),
				"Draw past the box",
			),
			fill_segment(
				"Clip",
				overflow == OverflowMode::Clip,
				msg(TextEdit::SetOverflowMode(OverflowMode::Clip)),
				"Hide anything outside the box",
			),
			fill_segment(
				"Shrink",
				overflow == OverflowMode::ShrinkToFit,
				msg(TextEdit::SetOverflowMode(OverflowMode::ShrinkToFit)),
				"Shrink the text until it fits",
			),
		]
		.spacing(SPACE_1);
		rows.push(labelled("Overflow", overflow_row.into()));

		let wrap = row![
			fill_segment(
				"Normal",
				paragraph.line_break == LineBreakMode::Normal,
				msg(TextEdit::SetLineBreakMode(LineBreakMode::Normal)),
				"UAX #14 opportunities with Japanese kinsoku rules",
			),
			fill_segment(
				"Anywhere",
				paragraph.line_break == LineBreakMode::Anywhere,
				msg(TextEdit::SetLineBreakMode(LineBreakMode::Anywhere)),
				"Break between any two characters",
			),
		]
		.spacing(SPACE_1);
		rows.push(labelled("Wrap", wrap.into()));
	}

	let block = paragraph.block_alignment;
	let anchor = row([
		BlockAlign::Start,
		BlockAlign::Center,
		BlockAlign::End,
		BlockAlign::FirstBaseline,
	]
	.into_iter()
	.map(|choice| {
		let (label, tip) = block_label(choice, vertical);
		fill_segment(label, block == choice, msg(TextEdit::SetBlockAlign(choice)), tip)
	}))
	.spacing(SPACE_1);
	rows.push(labelled("Anchor", anchor.into()));

	let paragraph_spacing = number_field(paragraph.paragraph_spacing, |value| {
		msg(TextEdit::SetParagraphSpacing(value))
	})
	.default_value(0.0)
	.suffix(" px")
	.step(0.5)
	.precision(1);
	rows.push(labelled("Para Gap", paragraph_spacing.into()));

	if vertical {
		rows.extend(vertical_rows(document, style));
	}
	rows
}

/// Rows that only apply to vertical writing: glyph orientation and tate-chu-yoko.
fn vertical_rows<'a>(document: &TextDocument, style: &CharacterStyle) -> Vec<Element<'a, InspectorMessage>> {
	let orientation = style.text_orientation;
	let orient = row![
		fill_segment(
			"Mixed",
			orientation == TextOrientation::Mixed,
			msg(TextEdit::SetTextOrientation(TextOrientation::Mixed)),
			"CJK upright, Latin sideways (UAX #50)",
		),
		fill_segment(
			"Upright",
			orientation == TextOrientation::Upright,
			msg(TextEdit::SetTextOrientation(TextOrientation::Upright)),
			"Every glyph upright",
		),
		fill_segment(
			"Side",
			orientation == TextOrientation::Sideways,
			msg(TextEdit::SetTextOrientation(TextOrientation::Sideways)),
			"Every glyph rotated 90° clockwise",
		),
	]
	.spacing(SPACE_1);

	let digits = document.paragraph.auto_tate_chu_yoko_digits;
	let mut tcy = row![].spacing(SPACE_1).align_y(Alignment::Center);
	for (value, label, tip) in TCY_AUTO_CHOICES {
		tcy = tcy.push(fill_segment(
			label,
			digits == value,
			msg(TextEdit::SetAutoTateChuYokoDigits(value)),
			tip,
		));
	}
	tcy = tcy.push(toggle_button(
		"TCY",
		style.tate_chu_yoko,
		msg(TextEdit::ToggleTateChuYoko),
		"Set the whole layer horizontally (縦中横)",
		Length::Shrink,
	));

	vec![labelled("Orient", orient.into()), labelled("TCY", tcy.into())]
}

/// Short label and tooltip of a block alignment, named for the writing direction.
fn block_label(align: BlockAlign, vertical: bool) -> (&'static str, &'static str) {
	match (align, vertical) {
		(BlockAlign::Start, false) => ("Top", "Anchor at the top of the block"),
		(BlockAlign::Center, _) => ("Center", "Center the block on the anchor"),
		(BlockAlign::End, false) => ("Bottom", "Anchor at the bottom of the block"),
		(BlockAlign::Start, true) => ("Right", "Anchor at the right of the block"),
		(BlockAlign::End, true) => ("Left", "Anchor at the left of the block"),
		(BlockAlign::FirstBaseline, _) => ("Base", "First baseline sits on the anchor"),
	}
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
// Character transforms
// ---------------------------------------------------------------------------

fn character_rows<'a>(style: &CharacterStyle) -> Vec<Element<'a, InspectorMessage>> {
	let scale = row![
		number_field(style.horizontal_scale, |value| {
			msg(TextEdit::SetHorizontalScale(value))
		})
		.prefix("W", TEXT_MUTED_COLOR)
		.default_value(1.0)
		.suffix("%")
		.step(0.01)
		.precision(0)
		.scale(100.0),
		number_field(style.vertical_scale, |value| { msg(TextEdit::SetVerticalScale(value)) })
			.prefix("H", TEXT_MUTED_COLOR)
			.default_value(1.0)
			.suffix("%")
			.step(0.01)
			.precision(0)
			.scale(100.0),
	]
	.spacing(SPACE_2);

	let baseline = number_field(style.baseline_shift, |value| msg(TextEdit::SetBaselineShift(value)))
		.default_value(0.0)
		.suffix(" px")
		.step(0.5)
		.precision(1);

	let transform = style.text_transform;
	let case = pick_list(
		[
			TextTransform::None,
			TextTransform::Uppercase,
			TextTransform::Lowercase,
			TextTransform::SmallCaps,
		]
		.map(TransformChoice),
		Some(TransformChoice(transform)),
		|choice| msg(TextEdit::SetTextTransform(choice.0)),
	)
	.text_size(FONT_UI)
	.text_line_height(control_line_height())
	.padding([SPACE_1, 8.0])
	.width(Length::Fill)
	.style(widgets::pick_list)
	.menu_style(widgets::menu);

	vec![
		labelled("Scale", scale.into()),
		labelled("Baseline", baseline.into()),
		labelled("Case", case.into()),
	]
}

/// Synthetic bold / slant: Nade expands or shears the outlines after shaping. Separated from
/// the font rows and captioned so it never reads as a font-provided style or feature.
fn synthetic_rows<'a>(style: &CharacterStyle) -> Vec<Element<'a, InspectorMessage>> {
	let bold_active = style.faux_bold > 0.0;
	let faux_bold = if bold_active {
		0.0
	} else {
		(style.font_size * 0.04).max(0.5)
	};
	let bold_label = ui_label("B", FONT_UI + 1.0).font(Font {
		weight: font::Weight::Bold,
		..Font::DEFAULT
	});
	let bold = widgets::tip(
		button(button_body_center(bold_label))
			.padding(0)
			.width(ICON_BUTTON_WIDTH + 4.0)
			.height(ROW_HEIGHT)
			.style(widgets::button_toggle(bold_active))
			.on_press(msg(TextEdit::SetFauxBold(faux_bold))),
		"Faux Bold",
		tooltip::Position::Top,
	);
	let slant = number_field(style.faux_italic, |value| msg(TextEdit::SetFauxItalic(value)))
		.prefix("I", TEXT_MUTED_COLOR)
		.default_value(0.0)
		.suffix("°")
		.step(0.5)
		.precision(1);
	let faux = row![bold, slant].spacing(SPACE_2).align_y(Alignment::Center);
	let caption = ui_label("not part of the font", FONT_TINY)
		.color(TEXT_MUTED_COLOR)
		.width(Length::Fill);

	vec![
		Space::new().height(SPACE_4).into(),
		labelled("Synthetic", caption.into()),
		labelled("Faux", faux.into()),
	]
}

/// A [`TextTransform`] in the picker, labelled with the effect it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransformChoice(TextTransform);

impl fmt::Display for TransformChoice {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(match self.0 {
			TextTransform::None => "As typed",
			TextTransform::Uppercase => "UPPERCASE",
			TextTransform::Lowercase => "lowercase",
			TextTransform::SmallCaps => "Small Caps",
		})
	}
}

/// Area box a point text turns into: about ten em wide and two lines tall.
fn default_area(document: &TextDocument) -> BoxMode {
	let [width, height] = default_area_size(document);
	BoxMode::Area {
		width,
		height,
		overflow: OverflowMode::Visible,
	}
}

fn default_area_size(document: &TextDocument) -> [f32; 2] {
	let style = &document.default_style;
	let font_size = style.font_size.max(1.0);
	let line_height = document.paragraph.line_height.resolve(font_size).max(1.0);
	[
		(font_size * AREA_WIDTH_EM).round().max(1.0),
		(line_height * AREA_HEIGHT_LINES).round().max(1.0),
	]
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

fn variable_axis_rows<'a>(
	document: &TextDocument,
	style: &CharacterStyle,
	time: f32,
	keyframed: bool,
	ui: &InspectorUi,
) -> Vec<Element<'a, InspectorMessage>> {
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
	rows.extend(
		info.axes
			.iter()
			.map(|axis| axis_row(document, axis, style, time, keyframed)),
	);
	rows
}

fn axis_row<'a>(
	document: &TextDocument,
	axis: &VariableAxisInfo,
	style: &CharacterStyle,
	time: f32,
	keyframed: bool,
) -> Element<'a, InspectorMessage> {
	let tag = axis.tag;
	let (value, key_state) = axis_readout(document, axis, style, time, keyframed);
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
		.width(AXIS_FIELD_WIDTH)
		.key_state(key_state);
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
	property_row(
		document,
		TextPropertyKeyGroup::Variation(tag),
		time,
		keyframed,
		label,
		row![rail, field, reset]
			.spacing(SPACE_2)
			.align_y(Alignment::Center)
			.into(),
	)
}

// ---------------------------------------------------------------------------
// Buttons (shared with the appearance rows)
// ---------------------------------------------------------------------------

/// Shrink-width toggle segment.
pub(crate) fn segment<'a>(
	label: &'a str,
	active: bool,
	on_press: InspectorMessage,
	tip: &'a str,
) -> Element<'a, InspectorMessage> {
	toggle_button(label, active, on_press, tip, Length::Shrink)
}

/// Toggle segment sharing the row width evenly.
pub(crate) fn fill_segment<'a>(
	label: &'a str,
	active: bool,
	on_press: InspectorMessage,
	tip: &'a str,
) -> Element<'a, InspectorMessage> {
	toggle_button(label, active, on_press, tip, Length::Fill)
}

pub(crate) fn toggle_button<'a>(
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

pub(crate) fn icon_button<'a>(glyph: Icon, tip: &'a str, on_press: InspectorMessage) -> Element<'a, InspectorMessage> {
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
	use nade_typography::FontTag;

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
	fn property_key_state_follows_the_channels() {
		let mut document = TextDocument::default();
		let channel = TextPropertyChannel::FontSize;
		assert_eq!(property_key_state(&document, channel, 1.0), KeyState::Static);
		document.toggle_property_key(channel, 1.0);
		assert_eq!(property_key_state(&document, channel, 1.0), KeyState::OnKey);
		assert_eq!(property_key_state(&document, channel, 0.5), KeyState::Animated);
		// A channel without curves is static even when a neighbour is animated.
		assert_eq!(
			property_key_state(&document, TextPropertyChannel::Tracking, 1.0),
			KeyState::Static
		);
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
	fn unset_static_axes_show_their_real_coordinate() {
		let mut document = TextDocument::default();
		document.default_style.font.weight = 700;
		let style = document.default_style.clone();
		let weight = axis(FontTag::WEIGHT);
		let width = axis(FontTag::WIDTH);
		assert_eq!(
			axis_readout(&document, &weight, &style, 0.0, true),
			(700.0, KeyState::Static)
		);
		assert_eq!(
			axis_readout(&document, &width, &style, 0.0, true),
			(400.0, KeyState::Static)
		);

		// Only an animated axis reads its curve.
		let channel = TextPropertyChannel::Variation(FontTag::WIDTH);
		document.animation.curve_mut(channel).unwrap().add_key(1.0, 600.0);
		assert_eq!(
			axis_readout(&document, &width, &style, 1.0, true),
			(600.0, KeyState::OnKey)
		);
		assert_eq!(
			axis_readout(&document, &width, &style, 2.0, true),
			(600.0, KeyState::Animated)
		);
	}

	#[test]
	fn span_selection_shows_the_span_style_as_static() {
		let mut document = TextDocument::new("Hello");
		document.toggle_property_key(TextPropertyChannel::FontSize, 0.0);
		document.toggle_property_key(TextPropertyChannel::Tracking, 0.0);
		let mut span = document.default_style.clone();
		span.font_size = 96.0;
		span.tracking = 250.0;
		span.font.set_variation(FontTag::WIDTH, 750.0);

		let size = style_readout(&document, TextPropertyChannel::FontSize, span.font_size, 0.0, false);
		assert_eq!(size, (96.0, KeyState::Static));
		let track = style_readout(&document, TextPropertyChannel::Tracking, span.tracking, 0.0, false);
		assert_eq!(track, (250.0, KeyState::Static));
		assert_eq!(
			axis_readout(&document, &axis(FontTag::WIDTH), &span, 0.0, false),
			(750.0, KeyState::Static)
		);

		// Without a selection the layer default (and its keys) show.
		let size = style_readout(&document, TextPropertyChannel::FontSize, span.font_size, 0.0, true);
		assert_eq!(size, (document.default_style.font_size, KeyState::OnKey));
	}

	/// Layer-level rows (leading, strokes) keep their key cluster while text is selected;
	/// character rows (size, tracking, axes, fill) show the selection's static style instead.
	#[test]
	fn layer_level_rows_keep_their_keys_during_span_selection() {
		for group in [
			TextPropertyKeyGroup::LineHeight,
			TextPropertyKeyGroup::StrokeWidth(3),
			TextPropertyKeyGroup::StrokeColor(3),
		] {
			assert!(shows_key_cluster(group, false), "{group:?}");
			assert!(shows_key_cluster(group, true), "{group:?}");
		}
		for group in [
			TextPropertyKeyGroup::FontSize,
			TextPropertyKeyGroup::Tracking,
			TextPropertyKeyGroup::FillColor,
			TextPropertyKeyGroup::Variation(FontTag::WIDTH),
		] {
			assert!(!shows_key_cluster(group, false), "{group:?}");
			assert!(shows_key_cluster(group, true), "{group:?}");
		}
	}

	/// The solid fill's opacity field follows the fill color keys like the stroke alpha does.
	#[test]
	fn fill_alpha_key_state_follows_the_fill_color_keys() {
		let mut document = TextDocument::new("Hello");
		let group = TextPropertyKeyGroup::FillColor;
		assert_eq!(group_key_state(&document, group, 1.0), KeyState::Static);
		document.toggle_property_key(TextPropertyChannel::FILL_COLOR[3], 1.0);
		assert_eq!(group_key_state(&document, group, 1.0), KeyState::OnKey);
		assert_eq!(group_key_state(&document, group, 2.0), KeyState::Animated);
	}

	#[test]
	fn alignment_labels_follow_the_writing_mode() {
		assert_eq!(align_label(TextAlign::Start, false).0, "Left");
		assert_eq!(align_label(TextAlign::End, true).0, "Bottom");
		assert_eq!(block_label(BlockAlign::Start, true).0, "Right");
		assert_eq!(block_label(BlockAlign::FirstBaseline, false).0, "Base");
	}

	#[test]
	fn default_area_follows_the_font_metrics() {
		let mut document = TextDocument::default();
		document.default_style.font_size = 50.0;
		document.paragraph.line_height = LineHeightMode::Fixed(60.0);

		assert_eq!(default_area_size(&document), [500.0, 120.0]);
		assert_eq!(
			default_area(&document),
			BoxMode::Area {
				width: 500.0,
				height: 120.0,
				overflow: OverflowMode::Visible,
			}
		);
	}

	#[test]
	fn transform_choices_name_their_effect() {
		assert_eq!(TransformChoice(TextTransform::None).to_string(), "As typed");
		assert_eq!(TransformChoice(TextTransform::Uppercase).to_string(), "UPPERCASE");
		assert_eq!(TransformChoice(TextTransform::SmallCaps).to_string(), "Small Caps");
	}
}
