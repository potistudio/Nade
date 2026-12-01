//! Panel-local UI state: section disclosure, folded effects, links, drafts and the Text
//! section's editor / font picker caches.

use iced::Animation;
use iced::time::{Duration, Instant};
use iced::widget::text_editor;
use nade_core::InstanceId;
use nade_typography::{FontCatalog, FontFamilyNames, FontSpec};
use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use crate::fonts::{FamilyChoice, FontFaceInfo, filter_families};
use crate::{EffectEdit, EffectTarget, InspectorMessage, Section, TextAnimatorEdit, TextEdit};

/// Panel-local UI state owned by the app (section disclosure, links, drafts).
pub struct InspectorUi {
	layer_open: Animation<bool>,
	transform_open: Animation<bool>,
	text_open: Animation<bool>,
	solid_open: Animation<bool>,
	footage_open: Animation<bool>,
	effects_open: Animation<bool>,
	/// Effects whose controls are folded, per layer.
	collapsed_effects: HashSet<(InstanceId, u32)>,
	/// Text animators whose controls are folded, per layer.
	collapsed_animators: HashSet<(InstanceId, u32)>,
	pub scale_linked: bool,
	pub hex_draft: Option<String>,
	/// Stack the Effects section edits on text layers (other layers always edit their own).
	pub effect_target: EffectTarget,
	/// Multiline content editor of the Text section.
	pub(crate) text_editor: text_editor::Content,
	/// Layer whose text `text_editor` shows.
	text_editor_layer: Option<InstanceId>,
	/// Layer text `text_editor` last agreed with; a different layer text means an external
	/// change (undo, another panel) and reloads the editor.
	text_editor_synced_text: String,
	/// Font family filter.
	pub font_search: String,
	/// Every catalog family, sorted (scanned once).
	font_families: OnceCell<Vec<FontFamilyNames>>,
	/// `font_families` filtered by `font_search`; cleared when the search changes.
	filtered_families: OnceCell<Vec<FamilyChoice>>,
	/// Face facts of the last looked up font (resolving every frame would re-read the font).
	font_info: RefCell<Option<(FontSpec, Arc<FontFaceInfo>)>>,
	/// Layer the per-layer drafts (`hex_draft`) belong to.
	draft_layer: Option<InstanceId>,
}

impl fmt::Debug for InspectorUi {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("InspectorUi")
			.field("collapsed_effects", &self.collapsed_effects)
			.field("collapsed_animators", &self.collapsed_animators)
			.field("scale_linked", &self.scale_linked)
			.field("hex_draft", &self.hex_draft)
			.field("text_editor_layer", &self.text_editor_layer)
			.field("font_search", &self.font_search)
			.finish_non_exhaustive()
	}
}

impl Default for InspectorUi {
	fn default() -> Self {
		let disclosure = || {
			Animation::new(true)
				.duration(Duration::from_millis(nade_constants::style::MOTION_FAST_MS + 40))
				.easing(iced::animation::Easing::EaseOutCubic)
		};
		Self {
			layer_open: disclosure(),
			transform_open: disclosure(),
			text_open: disclosure(),
			solid_open: disclosure(),
			footage_open: disclosure(),
			effects_open: disclosure(),
			collapsed_effects: HashSet::new(),
			collapsed_animators: HashSet::new(),
			scale_linked: true,
			hex_draft: None,
			effect_target: EffectTarget::Layer,
			text_editor: text_editor::Content::new(),
			text_editor_layer: None,
			text_editor_synced_text: String::new(),
			font_search: String::new(),
			font_families: OnceCell::new(),
			filtered_families: OnceCell::new(),
			font_info: RefCell::new(None),
			draft_layer: None,
		}
	}
}

impl InspectorUi {
	/// Applies panel-local UI messages and returns the rest for the shell.
	pub fn apply(
		&mut self,
		msg: InspectorMessage,
		now: Instant,
		selected: Option<InstanceId>,
	) -> Option<InspectorMessage> {
		match msg {
			InspectorMessage::ToggleSection(section) => {
				self.toggle(section, now);
				None
			}
			InspectorMessage::ToggleScaleLink => {
				self.scale_linked = !self.scale_linked;
				None
			}
			InspectorMessage::HexEdited(draft) => {
				self.hex_draft = Some(draft);
				None
			}
			InspectorMessage::SetEffectTarget(target) => {
				self.effect_target = target;
				None
			}
			InspectorMessage::Text(TextEdit::EditorAction(action)) => self.perform_editor_action(action, selected),
			InspectorMessage::Text(TextEdit::SetFontSearch(search)) => {
				self.set_font_search(search);
				None
			}
			InspectorMessage::Text(TextEdit::ClearFontSearch) => {
				self.set_font_search(String::new());
				None
			}
			InspectorMessage::Text(TextEdit::SetFontFamily(family)) => {
				// A pick closes the picker: the next search starts from the whole catalog.
				self.set_font_search(String::new());
				Some(InspectorMessage::Text(TextEdit::SetFontFamily(family)))
			}
			InspectorMessage::Effect {
				id,
				edit: EffectEdit::ToggleExpanded,
			} => {
				if let Some(instance) = selected {
					self.toggle_effect(instance, id);
				}
				None
			}
			InspectorMessage::Text(TextEdit::Animator {
				id,
				edit: TextAnimatorEdit::ToggleExpanded,
			}) => {
				if let Some(instance) = selected {
					self.toggle_animator(instance, id);
				}
				None
			}
			other => Some(other),
		}
	}

	pub(crate) fn disclosure(&self, section: Section) -> &Animation<bool> {
		match section {
			Section::Layer => &self.layer_open,
			Section::Transform => &self.transform_open,
			Section::Text => &self.text_open,
			Section::Solid => &self.solid_open,
			Section::Footage => &self.footage_open,
			Section::Effects => &self.effects_open,
		}
	}

	pub fn toggle(&mut self, section: Section, now: Instant) {
		let animation = match section {
			Section::Layer => &mut self.layer_open,
			Section::Transform => &mut self.transform_open,
			Section::Text => &mut self.text_open,
			Section::Solid => &mut self.solid_open,
			Section::Footage => &mut self.footage_open,
			Section::Effects => &mut self.effects_open,
		};
		let open = animation.value();
		animation.go_mut(!open, now);
	}

	pub fn is_open(&self, section: Section) -> bool {
		self.disclosure(section).value()
	}
	/// Fold / unfold the controls of one effect.
	pub fn toggle_effect(&mut self, layer: InstanceId, effect: u32) {
		if !self.collapsed_effects.remove(&(layer, effect)) {
			self.collapsed_effects.insert((layer, effect));
		}
	}

	/// Unfold an effect (e.g. right after adding it).
	pub fn expand_effect(&mut self, layer: InstanceId, effect: u32) {
		self.collapsed_effects.remove(&(layer, effect));
	}

	pub(crate) fn is_effect_open(&self, layer: InstanceId, effect: u32) -> bool {
		!self.collapsed_effects.contains(&(layer, effect))
	}

	/// Fold / unfold the controls of one text animator.
	pub fn toggle_animator(&mut self, layer: InstanceId, animator: u32) {
		if !self.collapsed_animators.remove(&(layer, animator)) {
			self.collapsed_animators.insert((layer, animator));
		}
	}

	/// Unfold a text animator (e.g. right after adding it).
	pub fn expand_animator(&mut self, layer: InstanceId, animator: u32) {
		self.collapsed_animators.remove(&(layer, animator));
	}

	pub(crate) fn is_animator_open(&self, layer: InstanceId, animator: u32) -> bool {
		!self.collapsed_animators.contains(&(layer, animator))
	}

	/// Points the content editor at `layer`'s `text`.
	///
	/// Reloads (resetting the cursor) only when the layer changed or its text differs from what
	/// the editor last produced, so typing keeps the cursor while undo, redo and edits from
	/// other panels still show up.
	pub fn sync_text_editor(&mut self, layer: Option<InstanceId>, text: &str) {
		if self.text_editor_layer == layer && self.text_editor_synced_text == text {
			return;
		}
		self.text_editor = text_editor::Content::with_text(text);
		self.text_editor_layer = layer;
		self.text_editor_synced_text = text.to_string();
	}

	/// Applies an editor action; returns the layer edit when the text actually changed.
	fn perform_editor_action(
		&mut self,
		action: text_editor::Action,
		selected: Option<InstanceId>,
	) -> Option<InspectorMessage> {
		let is_edit = action.is_edit();
		self.text_editor.perform(action);
		if !is_edit || self.text_editor_layer.is_none() || self.text_editor_layer != selected {
			return None;
		}
		let text = self.text_editor.text();
		if text == self.text_editor_synced_text {
			return None;
		}
		self.text_editor_synced_text.clone_from(&text);
		Some(InspectorMessage::Text(TextEdit::SetText(text)))
	}

	pub fn set_font_search(&mut self, search: String) {
		if search != self.font_search {
			self.font_search = search;
			self.filtered_families = OnceCell::new();
		}
	}

	/// Every catalog family, sorted.
	pub(crate) fn font_families(&self) -> &[FontFamilyNames] {
		self.font_families.get_or_init(|| FontCatalog::global().family_names())
	}

	/// Families matching `font_search`.
	pub(crate) fn filtered_families(&self) -> &[FamilyChoice] {
		self.filtered_families
			.get_or_init(|| filter_families(self.font_families(), &self.font_search))
	}

	/// Face facts for `spec`, cached until the face (not its axis coordinates) changes.
	pub(crate) fn font_info(&self, spec: &FontSpec) -> Arc<FontFaceInfo> {
		let key = FontSpec {
			variations: Vec::new(),
			..spec.clone()
		};
		let mut cache = self.font_info.borrow_mut();
		if let Some((cached, info)) = cache.as_ref()
			&& *cached == key
		{
			return info.clone();
		}
		let info = Arc::new(FontFaceInfo::lookup(&key));
		*cache = Some((key, info.clone()));
		info
	}

	/// Follows the selected layer: per-layer drafts (the hex field draft) are dropped when
	/// another layer (or nothing) gets selected.
	pub fn on_selection_changed(&mut self, selected: Option<InstanceId>) {
		if self.draft_layer == selected {
			return;
		}
		self.draft_layer = selected;
		self.hex_draft = None;
	}

	pub fn is_animating(&self, now: Instant) -> bool {
		[
			&self.layer_open,
			&self.transform_open,
			&self.text_open,
			&self.solid_open,
			&self.footage_open,
			&self.effects_open,
		]
		.iter()
		.any(|animation| animation.is_animating(now))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use iced::widget::text_editor::{Action, Edit, Motion};

	fn layer(id: usize) -> Option<InstanceId> {
		Some(InstanceId::new(id))
	}

	fn ui_with_families(families: &[&str]) -> InspectorUi {
		let ui = InspectorUi::default();
		ui.font_families
			.set(
				families
					.iter()
					.map(|family| FontFamilyNames {
						family: family.to_string(),
						localized: Vec::new(),
					})
					.collect(),
			)
			.expect("fresh cache");
		ui
	}

	fn apply(ui: &mut InspectorUi, edit: TextEdit, selected: Option<InstanceId>) -> Option<InspectorMessage> {
		ui.apply(InspectorMessage::Text(edit), Instant::now(), selected)
	}

	#[test]
	fn editor_edits_become_set_text() {
		let mut ui = InspectorUi::default();
		ui.sync_text_editor(layer(1), "Hi");
		apply(
			&mut ui,
			TextEdit::EditorAction(Action::Move(Motion::DocumentEnd)),
			layer(1),
		);

		let out = apply(
			&mut ui,
			TextEdit::EditorAction(Action::Edit(Edit::Insert('!'))),
			layer(1),
		);

		assert!(matches!(out, Some(InspectorMessage::Text(TextEdit::SetText(text))) if text == "Hi!"));
		assert_eq!(ui.text_editor_synced_text, "Hi!");
	}

	#[test]
	fn cursor_moves_and_selections_never_reach_the_layer() {
		let mut ui = InspectorUi::default();
		ui.sync_text_editor(layer(1), "Hello");

		for action in [Action::Move(Motion::Right), Action::SelectAll, Action::SelectWord] {
			assert!(apply(&mut ui, TextEdit::EditorAction(action), layer(1)).is_none());
		}
	}

	#[test]
	fn edits_for_another_layer_are_dropped() {
		let mut ui = InspectorUi::default();
		ui.sync_text_editor(layer(1), "A");

		let out = apply(
			&mut ui,
			TextEdit::EditorAction(Action::Edit(Edit::Insert('x'))),
			layer(2),
		);

		assert!(out.is_none());
	}

	#[test]
	fn sync_keeps_the_cursor_until_the_text_changes_elsewhere() {
		let mut ui = InspectorUi::default();
		ui.sync_text_editor(layer(1), "abc");
		ui.text_editor.perform(Action::Move(Motion::DocumentEnd));
		let end = ui.text_editor.cursor();

		// Same layer and text (e.g. right after the user's own edit): untouched.
		ui.sync_text_editor(layer(1), "abc");
		assert_eq!(ui.text_editor.cursor(), end);

		// Undo / another panel changed the text: reloaded.
		ui.sync_text_editor(layer(1), "xyz");
		assert_eq!(ui.text_editor.text(), "xyz");

		// Another layer with the same text still reloads.
		ui.text_editor.perform(Action::Move(Motion::DocumentEnd));
		ui.sync_text_editor(layer(2), "xyz");
		assert_ne!(ui.text_editor.cursor(), end);
		assert_eq!(ui.text_editor_layer, layer(2));
	}

	#[test]
	fn font_search_filters_and_is_panel_local() {
		let mut ui = ui_with_families(&["Arial", "Inter", "Rubik"]);
		assert_eq!(ui.filtered_families().len(), 3);

		let out = apply(&mut ui, TextEdit::SetFontSearch("rub".to_string()), None);

		assert!(out.is_none());
		assert_eq!(ui.filtered_families(), [FamilyChoice::new("Rubik")]);

		// Closing the picker drops the search.
		assert!(apply(&mut ui, TextEdit::ClearFontSearch, None).is_none());
		assert_eq!(ui.filtered_families().len(), 3);

		// Picking a family passes through and drops the search too.
		apply(&mut ui, TextEdit::SetFontSearch("int".to_string()), None);
		let out = apply(&mut ui, TextEdit::SetFontFamily("Inter".to_string()), layer(1));
		assert!(matches!(out, Some(InspectorMessage::Text(TextEdit::SetFontFamily(_)))));
		assert!(ui.font_search.is_empty());
	}

	#[test]
	fn animator_folding_is_panel_local() {
		let mut ui = InspectorUi::default();
		let layer = InstanceId::new(1);
		assert!(ui.is_animator_open(layer, 4));

		let fold = || TextEdit::Animator {
			id: 4,
			edit: TextAnimatorEdit::ToggleExpanded,
		};
		assert!(apply(&mut ui, fold(), Some(layer)).is_none());
		assert!(!ui.is_animator_open(layer, 4));
		assert!(apply(&mut ui, fold(), Some(layer)).is_none());
		assert!(ui.is_animator_open(layer, 4));

		// Every layer folds its own animators.
		apply(&mut ui, fold(), Some(InstanceId::new(2)));
		assert!(ui.is_animator_open(layer, 4));
		assert!(!ui.is_animator_open(InstanceId::new(2), 4));

		// Both adding and unfolding reach the layer.
		ui.expand_animator(layer, 4);
		assert!(ui.is_animator_open(layer, 4));

		// Other animator edits still reach the layer.
		let out = apply(
			&mut ui,
			TextEdit::Animator {
				id: 4,
				edit: TextAnimatorEdit::ToggleEnabled,
			},
			Some(layer),
		);
		assert!(matches!(out, Some(InspectorMessage::Text(TextEdit::Animator { .. }))));

		// Without a selection a fold is dropped.
		let out = apply(
			&mut ui,
			TextEdit::Animator {
				id: 5,
				edit: TextAnimatorEdit::ToggleExpanded,
			},
			None,
		);
		assert!(out.is_none());
		assert!(ui.is_animator_open(layer, 5));
	}

	#[test]
	fn layer_text_edits_pass_through() {
		let mut ui = InspectorUi::default();
		let out = apply(&mut ui, TextEdit::SetFontSize(12.0), layer(1));
		assert!(matches!(out, Some(InspectorMessage::Text(TextEdit::SetFontSize(_)))));
	}

	#[test]
	fn selection_changes_drop_per_layer_drafts() {
		let mut ui = InspectorUi::default();
		ui.on_selection_changed(layer(1));
		ui.hex_draft = Some("ff00".to_string());

		// Same layer: kept.
		ui.on_selection_changed(layer(1));
		assert_eq!(ui.hex_draft.as_deref(), Some("ff00"));

		ui.on_selection_changed(layer(2));
		assert_eq!(ui.hex_draft, None);

		ui.hex_draft = Some("ff00".to_string());
		ui.on_selection_changed(None);
		assert_eq!(ui.hex_draft, None);
	}
}
