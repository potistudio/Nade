//! Animators section: the animator stack of a text layer, its range selector, anchor grouping
//! and the keyframeable properties each animator drives.
//!
//! Every row is one [`ROW_HEIGHT`] line tall and starts with the `[‹][◆][›]` cluster of the
//! channels it edits (nothing for the selector's unit / shape, which cannot be keyed), so the
//! whole stack reads like the effect controls.

use iced::widget::text::{self, LineHeight, Wrapping};
use iced::widget::{Space, button, column, container, pick_list, row, tooltip};
use iced::{Alignment, Element, Length};
use nade_constants::icons::{Icon, icon, icon_transformed};
use nade_constants::style::{
	ACCENT_BRIGHT_COLOR, AXIS_X_COLOR, AXIS_Y_COLOR, FONT_TINY, FONT_UI, SPACE_1, SPACE_2, SPACE_3, TEXT_MUTED_COLOR,
	TEXT_PRIMARY_COLOR, TEXT_SECONDARY_COLOR,
};
use nade_constants::widgets::{self, button_body_center, ui_label};
use nade_core::InstanceId;
use nade_typography::{
	AnchorGrouping, AnimatorChannel, BLACK, RangeShape, RangeUnit, TextAnimator, TextAnimatorPreset, TextDocument,
	WHITE,
};
use std::fmt;

use crate::draggable_number::{KeyState, NumberField, number_field};
use crate::state::InspectorUi;
use crate::view::sections::effect_block::small_button;
use crate::view::sections::fill::{color_swatch, keyed_alpha_field};
use crate::view::sections::key_cluster::{RowKeys, key_cluster, no_keys};
use crate::view::sections::text::{fill_segment, toggle_button};
use crate::view::{CONTROL_CONTENT_HEIGHT, LABEL_PAD, ROW_HEIGHT, labelled, property_name};
use crate::{
	AnimatorColorTarget, AnimatorKeyGroup, AnimatorOptionalProp, InspectorMessage, TextAnimatorEdit, TextEdit,
};

/// Width of the label column inside an animator card.
const ANIMATOR_LABEL_WIDTH: f32 = 70.0;
/// Unit (1.0 = 100 %) step of the percentage fields (scale, opacity).
const PERCENT_STEP: f32 = 0.005;

/// The inspector control line height (4 px tighter than the app default).
fn control_line_height() -> LineHeight {
	LineHeight::Absolute(CONTROL_CONTENT_HEIGHT.into())
}

fn msg(edit: TextEdit) -> InspectorMessage {
	InspectorMessage::Text(edit)
}

fn animator_message(id: u32, edit: TextAnimatorEdit) -> InspectorMessage {
	msg(TextEdit::Animator { id, edit })
}

/// "Add animator" / "Add Preset…" followed by every animator card.
pub(crate) fn animator_rows<'a>(
	document: &'a TextDocument,
	layer: InstanceId,
	time: f32,
	ui: &'a InspectorUi,
) -> Element<'a, InspectorMessage> {
	let add = widgets::tip(
		button(button_body_center(
			row![
				icon(Icon::Plus, 9.0, TEXT_SECONDARY_COLOR),
				ui_label("Add", FONT_UI).color(TEXT_SECONDARY_COLOR),
			]
			.spacing(SPACE_1)
			.align_y(Alignment::Center),
		))
		.padding([0.0, SPACE_3])
		.height(ROW_HEIGHT)
		.style(widgets::button_ghost)
		.on_press(msg(TextEdit::AddAnimator)),
		"Add a blank animator",
		tooltip::Position::Left,
	);
	let presets: Vec<PresetChoice> = TextAnimatorPreset::ALL.into_iter().map(PresetChoice).collect();
	let pick = pick_list(presets, None::<PresetChoice>, |choice: PresetChoice| {
		msg(TextEdit::AddAnimatorPreset(choice.0))
	})
	.placeholder("Add Preset…")
	.text_size(FONT_UI)
	.text_line_height(control_line_height())
	.padding([2, 8])
	.width(Length::Fill)
	.style(widgets::pick_list)
	.menu_style(widgets::menu);

	let mut rows = column![labelled(
		"Animators",
		row![add, pick].spacing(SPACE_1).align_y(Alignment::Center).into()
	)]
	.spacing(SPACE_1);

	let count = document.animators.len();
	for (index, animator) in document.animators.iter().enumerate() {
		rows = rows.push(animator_block(animator, index, count, layer, time, ui));
	}
	if count == 0 {
		rows = rows.push(
			container(
				ui_label("Animate characters with a range selector, like After Effects.", FONT_UI)
					.color(TEXT_MUTED_COLOR),
			)
			.padding([SPACE_1, SPACE_2]),
		);
	}
	rows.into()
}

/// One animator: header (switch, fold, name, order, remove) and, unfolded, its controls.
fn animator_block<'a>(
	animator: &TextAnimator,
	index: usize,
	count: usize,
	layer: InstanceId,
	time: f32,
	ui: &'a InspectorUi,
) -> Element<'a, InspectorMessage> {
	let id = animator.id;
	let open = ui.is_animator_open(layer, id);
	let enabled = animator.enabled;
	let name_color = if enabled { TEXT_PRIMARY_COLOR } else { TEXT_MUTED_COLOR };

	let fold = button(widgets::button_body(
		row![
			icon_transformed(
				Icon::ChevronRight,
				9.0,
				TEXT_SECONDARY_COLOR,
				if open { std::f32::consts::FRAC_PI_2 } else { 0.0 },
				1.0,
			),
			ui_label(animator.name.clone(), FONT_UI)
				.color(name_color)
				.wrapping(Wrapping::None),
		]
		.spacing(SPACE_2 + 1.0)
		.align_y(Alignment::Center),
	))
	.padding([0.0, SPACE_1])
	.width(Length::Fill)
	.height(ROW_HEIGHT)
	.style(widgets::button_ghost)
	.on_press(animator_message(id, TextAnimatorEdit::ToggleExpanded));

	let switch = widgets::tip(
		button(button_body_center(icon(
			Icon::Sparkle,
			11.0,
			if enabled { ACCENT_BRIGHT_COLOR } else { TEXT_MUTED_COLOR },
		)))
		.padding(0)
		.width(20)
		.height(ROW_HEIGHT)
		.style(widgets::button_toggle(enabled))
		.on_press(animator_message(id, TextAnimatorEdit::ToggleEnabled)),
		if enabled {
			"Turn Animator Off"
		} else {
			"Turn Animator On"
		},
		tooltip::Position::Left,
	);

	let arrow = |up: bool, available: bool| {
		let color = if available {
			TEXT_SECONDARY_COLOR
		} else {
			iced::Color {
				a: 0.3,
				..TEXT_MUTED_COLOR
			}
		};
		small_button(
			icon_transformed(
				Icon::ChevronRight,
				9.0,
				color,
				if up {
					-std::f32::consts::FRAC_PI_2
				} else {
					std::f32::consts::FRAC_PI_2
				},
				1.0,
			),
			if up { "Move Up" } else { "Move Down" },
			available.then_some(animator_message(id, TextAnimatorEdit::Move { up })),
		)
	};

	let header = row![
		switch,
		fold,
		arrow(true, index > 0),
		arrow(false, index + 1 < count),
		small_button(
			icon(Icon::Close, 10.0, TEXT_SECONDARY_COLOR),
			"Remove Animator",
			Some(animator_message(id, TextAnimatorEdit::Remove)),
		),
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);

	let mut content = column![header].spacing(SPACE_1);
	if open {
		content = content.push(caption("Range Selector"));
		for item in selector_rows(animator, time) {
			content = content.push(item);
		}
		content = content.push(caption("Anchor Grouping"));
		for item in anchor_rows(animator) {
			content = content.push(item);
		}
		content = content.push(caption("Properties"));
		for item in property_rows(animator, time) {
			content = content.push(item);
		}
	}
	container(content)
		.padding([SPACE_1, SPACE_1])
		.width(Length::Fill)
		.style(widgets::well)
		.into()
}

/// Muted caption of a group inside the card.
fn caption<'a>(label: &'a str) -> Element<'a, InspectorMessage> {
	container(ui_label(label, FONT_TINY).color(TEXT_MUTED_COLOR))
		.padding([SPACE_1, SPACE_1])
		.width(Length::Fill)
		.into()
}

// ---------------------------------------------------------------------------
// Range selector
// ---------------------------------------------------------------------------

fn selector_rows<'a>(animator: &TextAnimator, time: f32) -> Vec<Element<'a, InspectorMessage>> {
	let id = animator.id;
	let units: Vec<UnitChoice> = [
		RangeUnit::Characters,
		RangeUnit::CharactersExcludingSpaces,
		RangeUnit::Words,
		RangeUnit::Lines,
	]
	.into_iter()
	.map(UnitChoice)
	.collect();
	let unit = pick_list(
		units,
		Some(UnitChoice(animator.selector.unit)),
		move |choice: UnitChoice| animator_message(id, TextAnimatorEdit::SetUnit(choice.0)),
	)
	.text_size(FONT_UI)
	.text_line_height(control_line_height())
	.padding([2, 8])
	.width(Length::Fill)
	.style(widgets::pick_list)
	.menu_style(widgets::menu);

	let shapes: Vec<ShapeChoice> = [
		RangeShape::Square,
		RangeShape::RampUp,
		RangeShape::RampDown,
		RangeShape::Triangle,
		RangeShape::Round,
		RangeShape::Smooth,
	]
	.into_iter()
	.map(ShapeChoice)
	.collect();
	let shape = pick_list(
		shapes,
		Some(ShapeChoice(animator.selector.shape)),
		move |choice: ShapeChoice| animator_message(id, TextAnimatorEdit::SetShape(choice.0)),
	)
	.text_size(FONT_UI)
	.text_line_height(control_line_height())
	.padding([2, 8])
	.width(Length::Fill)
	.style(widgets::pick_list)
	.menu_style(widgets::menu);

	let mut rows = vec![plain_row("Unit", unit.into()), plain_row("Shape", shape.into())];
	for (group, label) in [
		(AnimatorKeyGroup::SelectorStart, "Start %"),
		(AnimatorKeyGroup::SelectorEnd, "End %"),
		(AnimatorKeyGroup::SelectorOffset, "Offset %"),
		(AnimatorKeyGroup::SelectorAmount, "Amount %"),
		(AnimatorKeyGroup::SelectorEaseHigh, "Ease Hi %"),
		(AnimatorKeyGroup::SelectorEaseLow, "Ease Lo %"),
	] {
		let field = channel_field(animator, group.channels()[0], time)
			.suffix("%")
			.step(1.0)
			.precision(0);
		rows.push(channel_row(animator, group, time, label, field.into()));
	}

	let randomize = animator.selector.randomize_order;
	let toggle = toggle_button(
		"Random",
		randomize,
		animator_message(id, TextAnimatorEdit::ToggleRandomize),
		"Shuffle the order the units are selected in",
		Length::Fixed(ANIMATOR_LABEL_WIDTH),
	);
	let toggle = container(toggle).width(ANIMATOR_LABEL_WIDTH + LABEL_PAD);
	let seed = number_field(animator.selector.random_seed as f32, move |seed| {
		animator_message(id, TextAnimatorEdit::SetRandomSeed(seed.max(0.0).round() as u32))
	})
	.prefix("S", TEXT_MUTED_COLOR)
	.step(1.0)
	.precision(0);
	rows.push(
		row![no_keys(), toggle, seed]
			.spacing(SPACE_1)
			.align_y(Alignment::Center)
			.height(ROW_HEIGHT)
			.into(),
	);
	rows
}

// ---------------------------------------------------------------------------
// Anchor grouping
// ---------------------------------------------------------------------------

fn anchor_rows<'a>(animator: &TextAnimator) -> Vec<Element<'a, InspectorMessage>> {
	let id = animator.id;
	let grouping = animator.anchor_grouping;
	let anchor = row([
		(
			AnchorGrouping::Character,
			"Char",
			"Turn each character around its own anchor",
		),
		(AnchorGrouping::Word, "Word", "Turn each word around its middle"),
		(AnchorGrouping::Line, "Line", "Turn each line around its middle"),
		(AnchorGrouping::All, "All", "Turn the whole text around one anchor"),
	]
	.into_iter()
	.map(|(choice, label, tip)| {
		fill_segment(
			label,
			grouping == choice,
			animator_message(id, TextAnimatorEdit::SetAnchorGrouping(choice)),
			tip,
		)
	}))
	.spacing(SPACE_1);

	let alignment = animator.grouping_alignment;
	let align = row![
		number_field(alignment[0], move |x| animator_message(
			id,
			TextAnimatorEdit::SetGroupingAlignment { x, y: alignment[1] }
		))
		.prefix("X", AXIS_X_COLOR)
		.default_value(0.0)
		.suffix("%")
		.step(0.5)
		.precision(1),
		number_field(alignment[1], move |y| animator_message(
			id,
			TextAnimatorEdit::SetGroupingAlignment { x: alignment[0], y }
		))
		.prefix("Y", AXIS_Y_COLOR)
		.default_value(0.0)
		.suffix("%")
		.step(0.5)
		.precision(1),
	]
	.spacing(SPACE_1);

	vec![plain_row("Anchor", anchor.into()), plain_row("Align", align.into())]
}

// ---------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------

fn property_rows<'a>(animator: &TextAnimator, time: f32) -> Vec<Element<'a, InspectorMessage>> {
	let mut rows = Vec::new();

	let position = row![
		channel_field(animator, AnimatorChannel::PositionX, time)
			.prefix("X", AXIS_X_COLOR)
			.step(0.5)
			.precision(1),
		channel_field(animator, AnimatorChannel::PositionY, time)
			.prefix("Y", AXIS_Y_COLOR)
			.step(0.5)
			.precision(1),
	]
	.spacing(SPACE_1);
	rows.push(channel_row(
		animator,
		AnimatorKeyGroup::Position,
		time,
		"Pos",
		position.into(),
	));

	let scale = row![
		channel_field(animator, AnimatorChannel::ScaleX, time)
			.prefix("X", AXIS_X_COLOR)
			.scale(100.0)
			.suffix("%")
			.step(PERCENT_STEP)
			.precision(1),
		channel_field(animator, AnimatorChannel::ScaleY, time)
			.prefix("Y", AXIS_Y_COLOR)
			.scale(100.0)
			.suffix("%")
			.step(PERCENT_STEP)
			.precision(1),
	]
	.spacing(SPACE_1);
	rows.push(channel_row(
		animator,
		AnimatorKeyGroup::Scale,
		time,
		"Scale %",
		scale.into(),
	));

	let rotation = channel_field(animator, AnimatorChannel::Rotation, time)
		.suffix("°")
		.step(0.5)
		.precision(1);
	rows.push(channel_row(
		animator,
		AnimatorKeyGroup::Rotation,
		time,
		"Rot °",
		row![rotation, Space::new().width(Length::Fill)].into(),
	));

	let skew = row![
		channel_field(animator, AnimatorChannel::Skew, time)
			.prefix("S", AXIS_X_COLOR)
			.suffix("°")
			.step(0.5)
			.precision(1),
		channel_field(animator, AnimatorChannel::SkewAxis, time)
			.prefix("A", AXIS_Y_COLOR)
			.suffix("°")
			.step(0.5)
			.precision(1),
	]
	.spacing(SPACE_1);
	rows.push(channel_row(
		animator,
		AnimatorKeyGroup::Skew,
		time,
		"Skew °",
		skew.into(),
	));

	let tracking = channel_field(animator, AnimatorChannel::Tracking, time)
		.suffix(" tk")
		.step(1.0)
		.precision(0);
	rows.push(channel_row(
		animator,
		AnimatorKeyGroup::Tracking,
		time,
		"Track",
		tracking.into(),
	));

	for prop in AnimatorOptionalProp::ALL {
		rows.push(optional_row(animator, prop, time));
	}
	rows
}

/// One optional property: its switch doubles as the row label, its controls only show while it
/// is on.
fn optional_row<'a>(animator: &TextAnimator, prop: AnimatorOptionalProp, time: f32) -> Element<'a, InspectorMessage> {
	let id = animator.id;
	let enabled = optional_enabled(animator, prop);
	let switch = widgets::tip(
		button(button_body_center(ui_label(prop.label(), FONT_UI)))
			.padding([0.0, SPACE_3])
			.width(Length::Fixed(ANIMATOR_LABEL_WIDTH))
			.height(ROW_HEIGHT)
			.style(widgets::button_toggle(enabled))
			.on_press(animator_message(id, TextAnimatorEdit::ToggleOptionalProperty(prop))),
		if enabled {
			"Switch this property off"
		} else {
			"Switch this property on"
		},
		tooltip::Position::Left,
	);
	let switch: Element<'a, InspectorMessage> = container(switch).width(ANIMATOR_LABEL_WIDTH + LABEL_PAD).into();
	if !enabled {
		return row![no_keys(), switch, Space::new().width(Length::Fill)]
			.spacing(SPACE_1)
			.align_y(Alignment::Center)
			.height(ROW_HEIGHT)
			.into();
	}
	match prop {
		AnimatorOptionalProp::Opacity => {
			let field = channel_field(animator, AnimatorChannel::Opacity, time)
				.scale(100.0)
				// `default_value` / `step` are model units (1.0 = 100 %); `scale` only displays.
				.default_value(1.0)
				.suffix("%")
				.step(PERCENT_STEP)
				.precision(0);
			widget_row(animator, AnimatorKeyGroup::Opacity, time, switch, field.into())
		}
		AnimatorOptionalProp::StrokeWidth => {
			let field = channel_field(animator, AnimatorChannel::StrokeWidth, time)
				.default_value(0.0)
				.suffix(" px")
				.step(0.25)
				.precision(1);
			widget_row(animator, AnimatorKeyGroup::StrokeWidth, time, switch, field.into())
		}
		AnimatorOptionalProp::FillColor => color_row(animator, AnimatorColorTarget::Fill, time, switch),
		AnimatorOptionalProp::StrokeColor => color_row(animator, AnimatorColorTarget::Stroke, time, switch),
	}
}

/// Optional color row: swatch, editable R / G / B (sharing the row) and the alpha `%`.
fn color_row<'a>(
	animator: &TextAnimator,
	target: AnimatorColorTarget,
	time: f32,
	switch: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	let id = animator.id;
	let color = animator_color(animator, target, time);
	let group = match target {
		AnimatorColorTarget::Fill => AnimatorKeyGroup::FillColor,
		AnimatorColorTarget::Stroke => AnimatorKeyGroup::StrokeColor,
	};
	let channels = group.channels();
	let component = |index: usize, label: &'static str| {
		number_field(color[index], move |value| {
			let mut rgb = [color[0], color[1], color[2]];
			rgb[index] = value;
			animator_message(id, TextAnimatorEdit::SetColorRgb { target, rgb })
		})
		.prefix(label, TEXT_MUTED_COLOR)
		.default_value(1.0)
		.scale(255.0)
		.step(0.004)
		.precision(0)
		.width(Length::Fill)
		.key_state(channel_key_state(animator, channels[index], time))
	};
	let alpha_channel = channels[3];
	let alpha = keyed_alpha_field(
		color[3],
		channel_key_state(animator, alpha_channel, time),
		move |value| {
			animator_message(
				id,
				TextAnimatorEdit::SetChannel {
					channel: alpha_channel,
					value: value.clamp(0.0, 1.0),
				},
			)
		},
	);
	let content = row![
		color_swatch(color),
		component(0, "R"),
		component(1, "G"),
		component(2, "B"),
		alpha,
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center);
	widget_row(animator, group, time, switch, content.into())
}

// ---------------------------------------------------------------------------
// Row builders
// ---------------------------------------------------------------------------

/// Row without keys: `[gap][label][content]`.
fn plain_row<'a>(
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	row![
		no_keys(),
		property_name(
			ui_label(label, FONT_UI).color(TEXT_SECONDARY_COLOR),
			ANIMATOR_LABEL_WIDTH
		),
		content,
	]
	.spacing(SPACE_1)
	.align_y(Alignment::Center)
	.height(ROW_HEIGHT)
	.into()
}

/// Row with the key cluster of `group` in front of a text label.
fn channel_row<'a>(
	animator: &TextAnimator,
	group: AnimatorKeyGroup,
	time: f32,
	label: impl text::IntoFragment<'a>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	let label = property_name(
		ui_label(label, FONT_UI)
			.color(TEXT_SECONDARY_COLOR)
			.wrapping(Wrapping::None),
		ANIMATOR_LABEL_WIDTH,
	);
	keyed_row(animator, group, time, label, content)
}

/// [`channel_row`] with a widget (a switch) filling the label column.
fn widget_row<'a>(
	animator: &TextAnimator,
	group: AnimatorKeyGroup,
	time: f32,
	label: Element<'a, InspectorMessage>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	keyed_row(animator, group, time, label, content)
}

fn keyed_row<'a>(
	animator: &TextAnimator,
	group: AnimatorKeyGroup,
	time: f32,
	label: Element<'a, InspectorMessage>,
	content: Element<'a, InspectorMessage>,
) -> Element<'a, InspectorMessage> {
	row![channel_key_cluster(animator, group, time), label, content]
		.spacing(SPACE_1)
		.align_y(Alignment::Center)
		.height(ROW_HEIGHT)
		.into()
}

/// `[‹][◆][›]` of a channel row (every channel of `group`).
fn channel_key_cluster<'a>(
	animator: &TextAnimator,
	group: AnimatorKeyGroup,
	time: f32,
) -> Element<'a, InspectorMessage> {
	let id = animator.id;
	let channels = group.channels();
	let has_adjacent = |forward: bool| {
		channels.iter().any(|channel| {
			animator.curve(*channel).is_some_and(|curve| {
				if forward {
					curve.next_key_time(time).is_some()
				} else {
					curve.previous_key_time(time).is_some()
				}
			})
		})
	};
	let keys = RowKeys {
		animated: channels.iter().any(|channel| animator.is_animated(*channel)),
		on_key: channels.iter().any(|channel| animator.has_key_at(*channel, time)),
		previous: has_adjacent(false),
		next: has_adjacent(true),
	};
	key_cluster(
		keys,
		animator_message(id, TextAnimatorEdit::ToggleChannelGroupKey(group)),
		move |forward| animator_message(id, TextAnimatorEdit::JumpToChannelGroupKey { group, forward }),
	)
}

fn channel_field<'a>(
	animator: &TextAnimator,
	channel: AnimatorChannel,
	time: f32,
) -> NumberField<'a, InspectorMessage> {
	let id = animator.id;
	number_field(animator.value_at(channel, time).unwrap_or(0.0), move |value| {
		animator_message(id, TextAnimatorEdit::SetChannel { channel, value })
	})
	.default_value(default_value(channel))
	.key_state(channel_key_state(animator, channel, time))
}

/// Value a channel resets to on Command-click.
fn default_value(channel: AnimatorChannel) -> f32 {
	TextAnimator::default().base_value(channel).unwrap_or(0.0)
}

fn channel_key_state(animator: &TextAnimator, channel: AnimatorChannel, time: f32) -> KeyState {
	if !animator.is_animated(channel) {
		return KeyState::Static;
	}
	if animator.has_key_at(channel, time) {
		KeyState::OnKey
	} else {
		KeyState::Animated
	}
}

fn optional_enabled(animator: &TextAnimator, prop: AnimatorOptionalProp) -> bool {
	let properties = &animator.properties;
	match prop {
		AnimatorOptionalProp::Opacity => properties.opacity.is_some(),
		AnimatorOptionalProp::FillColor => properties.fill_color.is_some(),
		AnimatorOptionalProp::StrokeColor => properties.stroke_color.is_some(),
		AnimatorOptionalProp::StrokeWidth => properties.stroke_width.is_some(),
	}
}

fn animator_color(animator: &TextAnimator, target: AnimatorColorTarget, time: f32) -> [f32; 4] {
	let (channels, base) = match target {
		AnimatorColorTarget::Fill => (
			AnimatorKeyGroup::FillColor.channels(),
			animator.properties.fill_color.unwrap_or(WHITE),
		),
		AnimatorColorTarget::Stroke => (
			AnimatorKeyGroup::StrokeColor.channels(),
			animator.properties.stroke_color.unwrap_or(BLACK),
		),
	};
	std::array::from_fn(|index| animator.value_at(channels[index], time).unwrap_or(base[index]))
}

// ---------------------------------------------------------------------------
// Pick list entries
// ---------------------------------------------------------------------------

/// A [`TextAnimatorPreset`] in the "Add Preset…" picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PresetChoice(TextAnimatorPreset);

impl fmt::Display for PresetChoice {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(self.0.label())
	}
}

/// A [`RangeUnit`] in the Unit picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UnitChoice(RangeUnit);

impl fmt::Display for UnitChoice {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(match self.0 {
			RangeUnit::Characters => "Characters",
			RangeUnit::CharactersExcludingSpaces => "Characters (no spaces)",
			RangeUnit::Words => "Words",
			RangeUnit::Lines => "Lines",
		})
	}
}

/// A [`RangeShape`] in the Shape picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShapeChoice(RangeShape);

impl fmt::Display for ShapeChoice {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(match self.0 {
			RangeShape::Square => "Square",
			RangeShape::RampUp => "Ramp Up",
			RangeShape::RampDown => "Ramp Down",
			RangeShape::Triangle => "Triangle",
			RangeShape::Round => "Round",
			RangeShape::Smooth => "Smooth",
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_typography::TextAnimator;

	#[test]
	fn pick_choices_show_their_labels() {
		for preset in TextAnimatorPreset::ALL {
			assert_eq!(PresetChoice(preset).to_string(), preset.label());
		}
		assert_eq!(UnitChoice(RangeUnit::Characters).to_string(), "Characters");
		assert_eq!(
			UnitChoice(RangeUnit::CharactersExcludingSpaces).to_string(),
			"Characters (no spaces)"
		);
		assert_eq!(UnitChoice(RangeUnit::Lines).to_string(), "Lines");
		for shape in [
			RangeShape::Square,
			RangeShape::RampUp,
			RangeShape::RampDown,
			RangeShape::Triangle,
			RangeShape::Round,
			RangeShape::Smooth,
		] {
			assert!(!ShapeChoice(shape).to_string().is_empty());
		}
	}

	#[test]
	fn channel_defaults_come_from_a_blank_animator() {
		assert_eq!(default_value(AnimatorChannel::ScaleX), 1.0);
		assert_eq!(default_value(AnimatorChannel::SelectorEnd), 100.0);
		assert_eq!(default_value(AnimatorChannel::SelectorAmount), 100.0);
		assert_eq!(default_value(AnimatorChannel::PositionY), 0.0);
		// Optional properties have no static value until they are switched on.
		assert_eq!(default_value(AnimatorChannel::Opacity), 0.0);
		assert_eq!(default_value(AnimatorChannel::StrokeWidth), 0.0);
	}

	#[test]
	fn optional_properties_follow_the_animator() {
		let mut animator = TextAnimator::default();
		for prop in AnimatorOptionalProp::ALL {
			assert!(!optional_enabled(&animator, prop));
		}
		animator.properties.opacity = Some(0.0);
		animator.properties.stroke_width = Some(0.0);
		assert!(optional_enabled(&animator, AnimatorOptionalProp::Opacity));
		assert!(!optional_enabled(&animator, AnimatorOptionalProp::FillColor));
		assert!(optional_enabled(&animator, AnimatorOptionalProp::StrokeWidth));
	}

	#[test]
	fn animator_colors_show_their_evaluated_value() {
		let mut animator = TextAnimator::default();
		assert_eq!(animator_color(&animator, AnimatorColorTarget::Fill, 0.0), WHITE);
		assert_eq!(animator_color(&animator, AnimatorColorTarget::Stroke, 0.0), BLACK);

		animator.properties.fill_color = Some([0.2, 0.4, 0.6, 0.5]);
		assert_eq!(
			animator_color(&animator, AnimatorColorTarget::Fill, 0.0),
			[0.2, 0.4, 0.6, 0.5]
		);
		// A keyed component wins over the static value at every time.
		animator.properties.fill_color_curves[0].add_key(1.0, 1.0);
		assert_eq!(
			animator_color(&animator, AnimatorColorTarget::Fill, 0.2),
			[1.0, 0.4, 0.6, 0.5]
		);
	}

	#[test]
	fn channel_key_state_follows_the_curve() {
		let mut animator = TextAnimator::default();
		let channel = AnimatorChannel::Rotation;
		assert_eq!(channel_key_state(&animator, channel, 1.0), KeyState::Static);
		animator.toggle_key_at(channel, 1.0);
		assert_eq!(channel_key_state(&animator, channel, 1.0), KeyState::OnKey);
		assert_eq!(channel_key_state(&animator, channel, 0.5), KeyState::Animated);
	}
}
