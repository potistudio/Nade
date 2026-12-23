//! インスペクターのテキスト入力と、キャンバスのインライン編集・IME の橋渡し。

use nade_inspector_panel::InspectorMessage;

/// What typing into an Inspector text widget does to inline canvas editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InspectorTextFocus {
	/// The field replaces the canvas session (content editor, layer name).
	EndsInlineEdit,
	/// The field acts on the inline selection (span fill hex, font filter for the span's family):
	/// the session and its selection stay, only the canvas IME request pauses.
	SuspendsIme,
}

/// Inspector messages that come from typing into one of its text widgets.
pub(super) fn inspector_text_focus(msg: &InspectorMessage) -> Option<InspectorTextFocus> {
	use nade_inspector_panel::TextEdit;
	match msg {
		// スクロールだけではエディタを使い始めたことにならない
		InspectorMessage::Text(TextEdit::EditorAction(iced::widget::text_editor::Action::Scroll { .. })) => None,
		InspectorMessage::Text(TextEdit::EditorAction(_)) | InspectorMessage::Rename(_) => {
			Some(InspectorTextFocus::EndsInlineEdit)
		}
		InspectorMessage::Text(TextEdit::SetFontSearch(_)) | InspectorMessage::HexEdited(_) => {
			Some(InspectorTextFocus::SuspendsIme)
		}
		_ => None,
	}
}

/// Whether an action of the Properties content editor ends a typing burst: caret moves and
/// selections start the next keystroke's own undo step, line breaks and pastes are steps of
/// their own (like inline `Enter` / `⌘V`).
pub(super) fn editor_action_breaks_typing(action: &iced::widget::text_editor::Action) -> bool {
	use iced::widget::text_editor::{Action, Edit};
	matches!(
		action,
		Action::Move(_)
			| Action::Click(_)
			| Action::Drag(_)
			| Action::Select(_)
			| Action::SelectWord
			| Action::SelectLine
			| Action::SelectAll
			| Action::Edit(Edit::Enter | Edit::Paste(_))
	)
}

/// Text the inspector editor shows for `document` at `time`: a source text key holds the
/// text from its time on, so the editor always shows what the layer renders.
pub(super) fn editor_text(document: &nade_typography::TextDocument, time: f32) -> String {
	document
		.source_text
		.evaluate_at(time, &document.text, &document.spans)
		.0
		.to_string()
}

#[cfg(test)]
mod tests {
	use super::{InspectorTextFocus, editor_action_breaks_typing, inspector_text_focus};
	use iced::widget::text_editor::{Action, Edit, Motion};
	use nade_inspector_panel::{InspectorMessage, TextEdit};
	use std::sync::Arc;

	/// Typing into Inspector fields stops the canvas from asking for the IME: fields that
	/// replace the canvas session end it, fields that act on its selection only pause the IME.
	#[test]
	fn inspector_text_fields_release_the_canvas_ime() {
		let ends = Some(InspectorTextFocus::EndsInlineEdit);
		let suspends = Some(InspectorTextFocus::SuspendsIme);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::EditorAction(
				iced::widget::text_editor::Action::SelectAll
			))),
			ends
		);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::EditorAction(
				iced::widget::text_editor::Action::Scroll { lines: 1 }
			))),
			None,
			"scrolling over the editor does not focus it"
		);
		assert_eq!(inspector_text_focus(&InspectorMessage::Rename("A".into())), ends);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::SetFontSearch("rub".into()))),
			suspends
		);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::HexEdited("ff".into())),
			suspends
		);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::SetFontSize(12.0))),
			None
		);
	}

	/// Caret moves and selections in the Properties content editor end a typing burst; line
	/// breaks and pastes are steps of their own; typed characters and deletions continue it.
	#[test]
	fn inspector_editor_actions_break_typing_bursts() {
		let point = iced::Point::ORIGIN;
		for action in [
			Action::Move(Motion::Left),
			Action::Select(Motion::WordRight),
			Action::Click(point),
			Action::Drag(point),
			Action::SelectWord,
			Action::SelectLine,
			Action::SelectAll,
			Action::Edit(Edit::Enter),
			Action::Edit(Edit::Paste(Arc::new("pasted".to_string()))),
		] {
			assert!(editor_action_breaks_typing(&action), "{action:?}");
		}
		for action in [
			Action::Edit(Edit::Insert('a')),
			Action::Edit(Edit::Backspace),
			Action::Edit(Edit::Delete),
			Action::Scroll { lines: 1 },
		] {
			assert!(!editor_action_breaks_typing(&action), "{action:?}");
		}
	}
}
