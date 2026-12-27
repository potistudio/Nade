//! What someone at the window would do.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use iced::advanced::widget::operation::{Outcome, black_box};
use iced::keyboard::key::{NativeCode, Physical};
use iced::keyboard::{self, Key, Location, Modifiers};
use iced::{Event, Point, mouse, window};
use iced_runtime::user_interface::UserInterface;
use iced_selector::Selector;

use super::Headless;
use crate::app::events::on_window_event;

/// The pointer position and tracking of [`on_window_event`] are shared by the
/// whole process, so only one app may be used at a time.
static IN_USE: Mutex<()> = Mutex::new(());

/// An app under test. Tests wait here for each other's, so start only one each.
pub(super) fn start() -> (Headless, MutexGuard<'static, ()>) {
	let turn = IN_USE.lock().unwrap_or_else(PoisonError::into_inner);
	(Headless::start(Some("tiny-skia")), turn)
}

impl Headless {
	/// Handles events of the window that come at once, and everything that
	/// follows from them.
	fn events(&mut self, events: impl IntoIterator<Item = Event>) {
		for event in events {
			if let Event::Mouse(mouse::Event::CursorMoved { position }) = &event {
				self.cursor = mouse::Cursor::Available(*position);
			}
			let (status, _) = self.deliver(event.clone());
			if let Some(message) = on_window_event(event, status, self.window) {
				self.update(message);
			}
		}
		self.settle();
	}

	pub(super) fn move_to(&mut self, position: Point) {
		self.events([Event::Mouse(mouse::Event::CursorMoved { position })]);
	}

	pub(super) fn press_button(&mut self, button: mouse::Button) {
		self.events([Event::Mouse(mouse::Event::ButtonPressed(button))]);
	}

	pub(super) fn release_button(&mut self, button: mouse::Button) {
		self.events([Event::Mouse(mouse::Event::ButtonReleased(button))]);
	}

	pub(super) fn click(&mut self, position: Point) {
		self.move_to(position);
		self.press_button(mouse::Button::Left);
		self.release_button(mouse::Button::Left);
	}

	/// Clicks the first widget showing exactly `text`. What a canvas draws
	/// (timeline, curves, viewer) is not found; click its position instead.
	pub(super) fn click_text(&mut self, text: &str) {
		let position = self.find_text(text).unwrap_or_else(|| panic!("“{text}” is not shown"));
		self.click(position);
	}

	/// The middle of the first widget showing exactly `text`, if it is visible.
	pub(super) fn find_text(&mut self, text: &str) -> Option<Point> {
		let mut operation = Selector::find(text);
		let mut interface = UserInterface::build(
			self.app.view(),
			self.size,
			std::mem::take(&mut self.cache),
			&mut self.renderer,
		);
		interface.operate(&self.renderer, &mut black_box(&mut operation));
		self.cache = interface.into_cache();
		match iced::advanced::widget::Operation::finish(&operation) {
			Outcome::Some(found) => Some(found?.visible_bounds()?.center()),
			_ => None,
		}
	}

	/// Presses and releases a key with `modifiers` held.
	pub(super) fn key(&mut self, key: impl Into<Key>, modifiers: Modifiers) {
		let key = key.into();
		let text = match &key {
			Key::Character(text) if !modifiers.command() => Some(text.clone()),
			_ => None,
		};
		let physical_key = Physical::Unidentified(NativeCode::Unidentified);
		self.events([Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers))]);
		self.events([Event::Keyboard(keyboard::Event::KeyPressed {
			key: key.clone(),
			modified_key: key.clone(),
			physical_key,
			location: Location::Standard,
			modifiers,
			text,
			repeat: false,
		})]);
		self.events([Event::Keyboard(keyboard::Event::KeyReleased {
			key: key.clone(),
			modified_key: key,
			physical_key,
			location: Location::Standard,
			modifiers,
		})]);
		self.events([Event::Keyboard(keyboard::Event::ModifiersChanged(Modifiers::empty()))]);
	}

	/// ⌘ and the key `character` (Ctrl off macOS).
	pub(super) fn command(&mut self, character: &str) {
		self.key(Key::Character(character.into()), Modifiers::COMMAND);
	}

	/// Drops files on the window, one event each as the system sends them.
	pub(super) fn drop_files(&mut self, files: impl IntoIterator<Item = PathBuf>) {
		let files = files.into_iter().map(window::Event::FileDropped);
		self.events(files.map(Event::Window));
	}
}
