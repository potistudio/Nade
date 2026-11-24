//! Effects section: the target picker (text layers), "Add Effect" picker and the targeted
//! effect stack.

use iced::widget::{button, column, container, pick_list, row, tooltip};
use iced::{Alignment, Element, Length};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{FONT_UI, SPACE_1, SPACE_2, TEXT_MUTED_COLOR, TEXT_SECONDARY_COLOR};
use nade_constants::widgets::{self, button_body_center, ui_label};
use nade_domain::{EffectKind, EffectStack, InstanceContent, MediaKind};

use crate::state::InspectorUi;
use crate::target::LayerTarget;
use crate::view::sections::effect_block::effect_block;
use crate::view::{ROW_HEIGHT, labelled};
use crate::{EffectEdit, EffectTarget, InspectorMessage};

/// Whether the layer draws pixels effects could change.
pub(crate) fn accepts_effects(content: &InstanceContent) -> bool {
	match content {
		InstanceContent::Empty => false,
		InstanceContent::Media(source) => source.kind != MediaKind::Audio,
		_ => true,
	}
}

pub(crate) fn remove_all_effects_button<'a>() -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(icon(Icon::Trash, 12.0, TEXT_SECONDARY_COLOR)))
			.padding(0)
			.width(24)
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press(InspectorMessage::RemoveAllEffects),
		"Remove All Effects",
		tooltip::Position::Left,
	)
}

/// The stack the section shows, as [`apply_layer_edit`](crate::apply_layer_edit) edits it:
/// the layer's own, or on a text layer with a text target the effects of the selection's first
/// character (the whole text's without a selection). Text effects are not keyable yet.
pub(crate) struct ShownStack<'a> {
	pub stack: &'a EffectStack,
	pub keyable: bool,
	/// The text target, when the stack is a text's.
	pub text: Option<EffectTarget>,
}

pub(crate) fn shown_stack<'a>(layer: &LayerTarget<'a>, ui: &InspectorUi) -> ShownStack<'a> {
	let text = ui.effect_target.targets_text(layer.instance);
	ShownStack {
		stack: ui.effect_target.stack(layer.instance, layer.text_selection.clone()),
		keyable: !text,
		text: text.then_some(ui.effect_target),
	}
}

/// Target picker (text layers), "Add Effect" picker and every effect of the shown stack.
pub(crate) fn effect_rows<'a>(layer: &LayerTarget<'a>, ui: &'a InspectorUi) -> Element<'a, InspectorMessage> {
	let instance = layer.instance;
	let shown = shown_stack(layer, ui);
	let add = pick_list(EffectKind::ALL, None::<EffectKind>, InspectorMessage::AddEffect)
		.placeholder("Add Effect…")
		.text_size(FONT_UI)
		.padding([2, 8])
		.width(Length::Fill)
		.style(widgets::pick_list)
		.menu_style(widgets::menu);

	let mut rows = column![].spacing(SPACE_2);
	if instance.content().as_text_document().is_some() {
		let target = pick_list(
			EffectTarget::ALL,
			Some(ui.effect_target),
			InspectorMessage::SetEffectTarget,
		)
		.text_size(FONT_UI)
		.padding([2, 8])
		.width(Length::Fill)
		.style(widgets::pick_list)
		.menu_style(widgets::menu);
		rows = rows.push(labelled("Target", target.into()));
		if shown.text.is_some() {
			let selected = layer
				.text_selection
				.as_ref()
				.is_some_and(|range| range.start < range.end);
			let reach = if selected {
				"Applies to the selected text."
			} else {
				"Applies to the whole text. Select text to target a span."
			};
			rows = rows.push(container(ui_label(reach, FONT_UI).color(TEXT_MUTED_COLOR)).padding([0.0, SPACE_1]));
		}
	}
	rows = rows.push(
		row![icon(Icon::Plus, 12.0, TEXT_MUTED_COLOR), add]
			.spacing(SPACE_2)
			.align_y(Alignment::Center)
			.height(ROW_HEIGHT),
	);

	if shown.stack.is_empty() {
		rows = rows.push(
			container(ui_label("No effects. Pick one above or from the Effect menu.", FONT_UI).color(TEXT_MUTED_COLOR))
				.padding([SPACE_1, SPACE_1]),
		);
	}
	let count = shown.stack.len();
	for (index, effect) in shown.stack.iter().enumerate() {
		rows = rows.push(effect_block(layer, effect, index, count, shown.keyable, ui));
	}
	rows.into()
}

pub(crate) fn effect_message(id: u32, edit: EffectEdit) -> InspectorMessage {
	InspectorMessage::Effect { id, edit }
}
