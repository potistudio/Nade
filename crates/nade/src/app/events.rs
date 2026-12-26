//! ウィンドウ・キーボードイベントの写像とショートカット。

use iced::keyboard;
use nade_domain::Instance;
use nade_panel_system::PanelSystemMessage;
use nade_viewer_panel::Tool;

use crate::inline_text::KeyInput;
use crate::message::{EditCommand, MenuMessage, Message, ShellMessage, TransportMessage};

/// 最後に見たカーソル位置（右クリックメニューの表示位置）。f32 2 つを詰めて持つ
static CURSOR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn store_cursor(position: iced::Point) {
	let bits = (u64::from(position.x.to_bits()) << 32) | u64::from(position.y.to_bits());
	CURSOR.store(bits, std::sync::atomic::Ordering::Relaxed);
}

/// アセットの行を押している間だけ、ポインタ移動をメッセージとして流す
/// （常に流すと移動のたびに update が走るため）
static TRACK_POINTER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn set_pointer_tracking(enabled: bool) {
	TRACK_POINTER.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn last_cursor() -> iced::Point {
	let bits = CURSOR.load(std::sync::atomic::Ordering::Relaxed);
	iced::Point::new(f32::from_bits((bits >> 32) as u32), f32::from_bits(bits as u32))
}

/// ウィンドウイベントをアプリのメッセージへ写像する（キャプチャ済みのキーは無視）
pub(super) fn on_window_event(
	event: iced::Event,
	status: iced::event::Status,
	_id: iced::window::Id,
) -> Option<Message> {
	match event {
		iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
			store_cursor(position);
			TRACK_POINTER
				.load(std::sync::atomic::Ordering::Relaxed)
				.then_some(Message::PointerMoved(position))
		}
		// 右クリック: 押した対象を選択したうえでコンテキストメニューを開く
		iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Right)) => {
			Some(Message::Menu(MenuMessage::OpenContext(last_cursor())))
		}
		iced::Event::Window(iced::window::Event::Resized(size)) => Some(Message::WindowResized(size)),
		iced::Event::Window(iced::window::Event::Focused) => Some(Message::WindowFocused),
		iced::Event::Window(iced::window::Event::FileDropped(path)) => Some(Message::FileDropped(path)),
		iced::Event::Window(iced::window::Event::FileHovered(path)) => Some(Message::FileHovered(path)),
		iced::Event::Window(iced::window::Event::FilesHoveredLeft) => Some(Message::FilesHoveredLeft),
		// 押下（キャプチャ済みを含む）でポインタ下のパネルへフォーカス
		iced::Event::Mouse(iced::mouse::Event::ButtonPressed(_)) => {
			Some(Message::PanelSystem(PanelSystemMessage::FocusPointer))
		}
		// パネル外での解放でもドラッグを終える（パネル内の解放はドラッグオーバーレイが処理する）
		iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
			Some(Message::PanelSystem(PanelSystemMessage::PointerReleased))
		}
		iced::Event::Mouse(iced::mouse::Event::ButtonReleased(_)) => Some(Message::PointerReleased),
		// Esc は、ドラッグ中のパネル操作を取り消せるよう処理済みでも通知する
		iced::Event::Keyboard(keyboard::Event::KeyPressed {
			key: keyboard::Key::Named(keyboard::key::Named::Escape),
			modifiers,
			..
		}) if !modifiers.command() && !modifiers.alt() && !modifiers.control() => {
			Some(Message::EscapePressed(status == iced::event::Status::Ignored))
		}
		// ショートカットかインライン編集の入力かは update で振り分ける
		iced::Event::Keyboard(keyboard::Event::KeyPressed {
			key, modifiers, text, ..
		}) if status == iced::event::Status::Ignored => Some(Message::KeyPressed(KeyInput {
			key,
			modifiers,
			text: text.map(|text| text.to_string()),
		})),
		// 他の入力欄（インスペクターなど）が受け取った IME はキャンバスに流さない
		iced::Event::InputMethod(event) if status == iced::event::Status::Ignored => Some(Message::InputMethod(event)),
		_ => None,
	}
}

/// Whether text layer `layer` can stay in inline editing at `time`: not while playing, only
/// inside the layer's time span, and never once its Source Text is keyframed (the keys own the
/// text; it is edited in Properties then).
pub(super) fn inline_text_editable(layer: &Instance, time: f32, is_playing: bool) -> bool {
	!is_playing
		&& layer.is_active_at(time)
		&& layer
			.content()
			.as_text_document()
			.is_some_and(|document| document.source_text.keys.is_empty())
}

/// After Effects / Premiere 風のショートカット
pub(super) fn shortcut(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> Option<Message> {
	use keyboard::key::Named;

	if modifiers.command() {
		let keyboard::Key::Character(c) = key.as_ref() else {
			return None;
		};
		let edit = |command| Some(Message::Edit(command));
		return match (c.to_ascii_lowercase().as_str(), modifiers.shift()) {
			("z", false) => edit(EditCommand::Undo),
			("z", true) => edit(EditCommand::Redo),
			("k", false) | ("d", true) => edit(EditCommand::Split),
			("d", false) => edit(EditCommand::Duplicate),
			("c", false) => edit(EditCommand::Copy),
			("c", true) => edit(EditCommand::Precompose),
			("x", false) => edit(EditCommand::Cut),
			("v", false) => edit(EditCommand::Paste),
			("y", false) => Some(Message::Shell(ShellMessage::NewSolid)),
			("i", false) => Some(Message::Shell(ShellMessage::ImportMedia)),
			("m", false) | ("e", false) => Some(Message::Shell(ShellMessage::Export)),
			("s", false) => Some(Message::Shell(ShellMessage::SaveProject)),
			("s", true) => Some(Message::Shell(ShellMessage::SaveProjectAs)),
			("o", false) => Some(Message::Shell(ShellMessage::OpenProject)),
			_ => None,
		};
	}
	if modifiers.alt() && !modifiers.control() {
		return match key.as_ref() {
			keyboard::Key::Character("[") => Some(Message::Edit(EditCommand::TrimInPoint)),
			keyboard::Key::Character("]") => Some(Message::Edit(EditCommand::TrimOutPoint)),
			_ => None,
		};
	}
	if modifiers.control() {
		return None;
	}

	match key.as_ref() {
		keyboard::Key::Named(Named::Space) => Some(Message::Transport(TransportMessage::TogglePlay)),
		keyboard::Key::Named(Named::Home) => Some(Message::Transport(TransportMessage::GoToStart)),
		keyboard::Key::Named(Named::End) => Some(Message::Transport(TransportMessage::GoToEnd)),
		keyboard::Key::Named(Named::ArrowLeft) => Some(Message::Transport(TransportMessage::StepBackward)),
		keyboard::Key::Named(Named::ArrowRight) => Some(Message::Transport(TransportMessage::StepForward)),
		keyboard::Key::Named(Named::PageUp) => Some(Message::Transport(TransportMessage::StepBackward)),
		keyboard::Key::Named(Named::PageDown) => Some(Message::Transport(TransportMessage::StepForward)),
		keyboard::Key::Named(Named::F9) => Some(Message::Edit(EditCommand::EasyEase)),
		keyboard::Key::Character(c) if !modifiers.shift() => match c {
			"b" => Some(Message::Edit(EditCommand::WorkAreaStart)),
			"n" => Some(Message::Edit(EditCommand::WorkAreaEnd)),
			"[" => Some(Message::Edit(EditCommand::MoveInPoint)),
			"]" => Some(Message::Edit(EditCommand::MoveOutPoint)),
			"i" => Some(Message::Transport(TransportMessage::GoToLayerIn)),
			"o" => Some(Message::Transport(TransportMessage::GoToLayerOut)),
			"j" => Some(Message::Transport(TransportMessage::PreviousEditPoint)),
			"k" => Some(Message::Transport(TransportMessage::NextEditPoint)),
			_ => Tool::from_key(c).map(|tool| Message::Shell(ShellMessage::SelectTool(tool))),
		},
		keyboard::Key::Named(Named::Delete | Named::Backspace) => Some(Message::Edit(EditCommand::Delete)),
		keyboard::Key::Named(Named::Enter) if !modifiers.shift() => Some(Message::Shell(ShellMessage::Rename)),
		keyboard::Key::Character(c) => Tool::from_key(c).map(|tool| Message::Shell(ShellMessage::SelectTool(tool))),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::{inline_text_editable, on_window_event, shortcut};
	use crate::message::{EditCommand, Message, TransportMessage};
	use iced::keyboard::{Key, Modifiers};
	use nade_domain::Instance;

	fn key_event(key: &str, modifiers: Modifiers) -> iced::Event {
		iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
			key: Key::Character(key.into()),
			modified_key: Key::Character(key.into()),
			physical_key: iced::keyboard::key::Physical::Unidentified(iced::keyboard::key::NativeCode::Unidentified),
			location: iced::keyboard::Location::Standard,
			modifiers,
			text: Some(key.into()),
			repeat: false,
		})
	}

	/// Uncaptured keys reach `update` as raw input (it decides between inline text editing and
	/// shortcuts); keys a widget captured never do. IME events follow the same rule.
	#[test]
	fn key_presses_are_routed_through_update() {
		let window = iced::window::Id::unique();
		match on_window_event(key_event("v", Modifiers::empty()), iced::event::Status::Ignored, window) {
			Some(Message::KeyPressed(input)) => {
				assert_eq!(input.key, Key::Character("v".into()));
				assert_eq!(input.text.as_deref(), Some("v"));
			}
			other => panic!("expected KeyPressed, got {other:?}"),
		}
		assert!(
			on_window_event(
				key_event("v", Modifiers::empty()),
				iced::event::Status::Captured,
				window
			)
			.is_none()
		);
		assert!(matches!(
			on_window_event(
				iced::Event::InputMethod(iced::advanced::input_method::Event::Commit("あ".into())),
				iced::event::Status::Ignored,
				window
			),
			Some(Message::InputMethod(_))
		));
	}

	/// IME events a focused widget (an Inspector text field) captured never reach the canvas
	/// text, so a commit is never inserted twice.
	#[test]
	fn captured_input_method_events_are_ignored() {
		use iced::advanced::input_method::Event as Ime;
		let window = iced::window::Id::unique();
		for event in [
			Ime::Opened,
			Ime::Preedit("か".into(), Some(0..3)),
			Ime::Commit("あ".into()),
			Ime::Closed,
		] {
			assert!(
				on_window_event(
					iced::Event::InputMethod(event.clone()),
					iced::event::Status::Captured,
					window
				)
				.is_none(),
				"{event:?}"
			);
			assert!(matches!(
				on_window_event(iced::Event::InputMethod(event), iced::event::Status::Ignored, window),
				Some(Message::InputMethod(_))
			));
		}
	}

	/// Inline editing ends once the Source Text is keyed, the playhead leaves the layer or
	/// playback starts.
	#[test]
	fn inline_text_editing_needs_a_static_visible_paused_layer() {
		use nade_core::{InstanceId, NodeId};
		use nade_domain::InstanceContent;

		let mut layer = Instance::new(InstanceId::new(0), NodeId::new(0), "Title", 1.0, 4.0);
		layer.set_content(InstanceContent::text("Hi"));
		assert!(inline_text_editable(&layer, 1.0, false));
		assert!(inline_text_editable(&layer, 4.9, false));

		// Playback.
		assert!(!inline_text_editable(&layer, 2.0, true));
		// Outside the layer's time span.
		assert!(!inline_text_editable(&layer, 0.5, false));
		assert!(!inline_text_editable(&layer, 5.0, false));
		// Keyed Source Text.
		layer
			.content_mut()
			.text_document_mut()
			.expect("text layer")
			.source_text
			.add_key(2.0, "Bye", Vec::new());
		assert!(!inline_text_editable(&layer, 2.0, false));
		// Not a text layer.
		let solid = Instance::new(InstanceId::new(1), NodeId::new(0), "Solid", 0.0, 4.0);
		assert!(!inline_text_editable(&solid, 1.0, false));
	}

	fn press(key: &str, modifiers: Modifiers) -> Option<Message> {
		shortcut(&Key::Character(key.into()), modifiers)
	}

	#[test]
	fn after_effects_shortcuts() {
		let edit = |key, modifiers| match press(key, modifiers) {
			Some(Message::Edit(command)) => Some(command),
			_ => None,
		};
		assert_eq!(edit("b", Modifiers::empty()), Some(EditCommand::WorkAreaStart));
		assert_eq!(edit("n", Modifiers::empty()), Some(EditCommand::WorkAreaEnd));
		assert_eq!(edit("[", Modifiers::empty()), Some(EditCommand::MoveInPoint));
		assert_eq!(edit("]", Modifiers::ALT), Some(EditCommand::TrimOutPoint));
		assert_eq!(
			edit("c", Modifiers::COMMAND | Modifiers::SHIFT),
			Some(EditCommand::Precompose)
		);
		assert!(matches!(
			press("k", Modifiers::empty()),
			Some(Message::Transport(TransportMessage::NextEditPoint))
		));
		assert!(matches!(
			press("y", Modifiers::empty()),
			Some(Message::Shell(crate::message::ShellMessage::SelectTool(
				nade_viewer_panel::Tool::Anchor
			)))
		));
	}
}
