//! macOS: the application menus live in the system menu bar.
//!
//! The items mirror [`MenuKind::BAR`] built by the app's `menu_entries`, so
//! the in-window bar (other platforms) and the native one stay in step.
//! Item ids are `"<menu>:<entry>"`; a click is resolved against freshly
//! built entries, so only the enabled state has to be kept in sync.

use std::cell::RefCell;

use iced::futures::Stream;
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
	NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion,
	NSAboutPanelOptionCredits, NSAboutPanelOptionKey, NSApplication, NSFont, NSFontAttributeName, NSImage,
};
use objc2_foundation::{MainThreadMarker, NSAttributedString, NSData, NSDictionary, NSString, ns_string};

use crate::message::{MenuMessage, Message};
use crate::shell::menu::{Entry, MenuKind};

const QUIT_ID: &str = "app.quit";
const ABOUT_ID: &str = "app.about";
const ABOUT_NAME: &str = "Nade";
const ABOUT_COPYRIGHT: &str = "Copyright © 2026 POTI. All rights reserved.";
/// The panel draws a plain credits string in Helvetica 12; the rest of the
/// panel is set in the system font at 10, so the credits have to ask for it
/// explicitly.
const ABOUT_CREDITS_FONT_SIZE: f64 = 10.0;
const ABOUT_ICON: &[u8] = include_bytes!("../../../../assets/icons/x1024.png");

struct NativeMenu {
	/// Kept alive: dropping it would empty the menu bar.
	_menu: Menu,
	/// Per bar menu, per entry: the item (separators are `None`) and whether
	/// it is currently enabled.
	items: Vec<Vec<Option<(MenuItem, bool)>>>,
}

thread_local! {
	static MENU: RefCell<Option<NativeMenu>> = const { RefCell::new(None) };
}

/// Whether the menu bar has been installed.
pub fn is_installed() -> bool {
	MENU.with_borrow(Option::is_some)
}

/// Install the menu bar on first call, then mirror which items are enabled.
/// Must run on the main thread after the app finished launching.
pub fn sync(entries: impl Fn(MenuKind) -> Vec<Entry>) {
	MENU.with_borrow_mut(|slot| {
		let menu = slot.get_or_insert_with(|| build(&entries));
		for (kind, items) in MenuKind::BAR.into_iter().zip(&mut menu.items) {
			for (entry, item) in entries(kind).iter().zip(items.iter_mut()) {
				let (Entry::Item { action, .. }, Some((item, enabled))) = (entry, item) else {
					continue;
				};
				if *enabled != action.is_some() {
					*enabled = action.is_some();
					item.set_enabled(*enabled);
				}
			}
		}
	});
}

/// The message for a clicked item id, if it is still enabled.
pub fn action(id: &str, entries: impl Fn(MenuKind) -> Vec<Entry>) -> Option<Message> {
	if id == QUIT_ID {
		return Some(Message::CloseRequested(iced::window::Id::unique()));
	}
	if id == ABOUT_ID {
		show_about_panel();
		return None;
	}
	let (menu, entry) = id.split_once(':')?;
	let kind = *MenuKind::BAR.get(menu.parse::<usize>().ok()?)?;
	match entries(kind).into_iter().nth(entry.parse().ok()?)? {
		Entry::Item { action, .. } => action,
		Entry::Separator => None,
	}
}

/// Menu clicks as app messages (for `Subscription::run`).
pub fn events() -> impl Stream<Item = Message> {
	let (sender, receiver) = iced::futures::channel::mpsc::unbounded();
	MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
		let _ = sender.unbounded_send(Message::Menu(MenuMessage::Native(event.id.0)));
	}));
	receiver
}

fn build(entries: &impl Fn(MenuKind) -> Vec<Entry>) -> NativeMenu {
	let menu = Menu::new();
	let quit = MenuItem::with_id(QUIT_ID, "Quit Nade", true, accelerator("⌘Q"));
	let app = Submenu::new("Nade", true);
	let about = MenuItem::with_id(ABOUT_ID, "About Nade", true, None);
	for item in [
		&about as &dyn muda::IsMenuItem,
		&PredefinedMenuItem::separator(),
		&PredefinedMenuItem::services(None),
		&PredefinedMenuItem::separator(),
		&PredefinedMenuItem::hide(None),
		&PredefinedMenuItem::hide_others(None),
		&PredefinedMenuItem::show_all(None),
		&PredefinedMenuItem::separator(),
		&quit,
	] {
		append_to(&app, item);
	}
	append(&menu, &app);

	let mut items = Vec::new();
	for (index, kind) in MenuKind::BAR.into_iter().enumerate() {
		let submenu = Submenu::new(kind.title(), true);
		let mut row = Vec::new();
		for (entry_index, entry) in entries(kind).into_iter().enumerate() {
			match entry {
				Entry::Separator => {
					append_to(&submenu, &PredefinedMenuItem::separator());
					row.push(None);
				}
				Entry::Item {
					label,
					shortcut,
					action,
				} => {
					let enabled = action.is_some();
					let item =
						MenuItem::with_id(format!("{index}:{entry_index}"), label, enabled, accelerator(shortcut));
					append_to(&submenu, &item);
					row.push(Some((item, enabled)));
				}
			}
		}
		append(&menu, &submenu);
		items.push(row);
	}

	let window = Submenu::new("Window", true);
	append_to(&window, &PredefinedMenuItem::fullscreen(None));
	append_to(&window, &PredefinedMenuItem::maximize(None));
	append_to(&window, &PredefinedMenuItem::separator());
	append_to(&window, &PredefinedMenuItem::bring_all_to_front(None));
	append(&menu, &window);
	window.set_as_windows_menu_for_nsapp();

	menu.init_for_nsapp();
	tracing::info!("NativeMenu: installed the macOS menu bar");
	NativeMenu { _menu: menu, items }
}

/// The credits text under the version: description, author, license and
/// repository.
fn about_credits() -> String {
	format!(
		"{}\n\nCreated by {}\nReleased under the {} License\n{}",
		env!("CARGO_PKG_DESCRIPTION"),
		env!("CARGO_PKG_AUTHORS"),
		env!("CARGO_PKG_LICENSE"),
		env!("CARGO_PKG_REPOSITORY"),
	)
}

/// AppKit draws the standard panel itself; the options carry the name,
/// version, icon, credits and copyright.
fn show_about_panel() {
	let Some(mtm) = MainThreadMarker::new() else {
		tracing::error!("About: not on the main thread");
		return;
	};
	let mut keys: Vec<&NSAboutPanelOptionKey> = Vec::new();
	let mut values: Vec<Retained<AnyObject>> = Vec::new();
	keys.push(unsafe { NSAboutPanelOptionApplicationName });
	values.push(Retained::into_super(Retained::into_super(NSString::from_str(
		ABOUT_NAME,
	))));
	keys.push(unsafe { NSAboutPanelOptionApplicationVersion });
	values.push(Retained::into_super(Retained::into_super(NSString::from_str(env!(
		"CARGO_PKG_VERSION"
	)))));
	if let Some(icon) = about_icon() {
		keys.push(unsafe { NSAboutPanelOptionApplicationIcon });
		values.push(Retained::into_super(Retained::into_super(icon)));
	}
	keys.push(unsafe { NSAboutPanelOptionCredits });
	values.push(Retained::into_super(Retained::into_super(about_credits_attributed())));
	keys.push(ns_string!("Copyright"));
	values.push(Retained::into_super(Retained::into_super(NSString::from_str(
		ABOUT_COPYRIGHT,
	))));
	let options = NSDictionary::from_retained_objects(&keys, &values);
	unsafe { NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanelWithOptions(&options) };
}

/// The credits keep the system font and size; the panel would draw a plain
/// string in Helvetica 12.
fn about_credits_attributed() -> Retained<NSAttributedString> {
	let font = NSFont::systemFontOfSize(ABOUT_CREDITS_FONT_SIZE);
	let attributes = NSDictionary::<NSString, AnyObject>::from_retained_objects(
		&[unsafe { NSFontAttributeName }],
		&[Retained::into_super(Retained::into_super(font))],
	);
	unsafe {
		NSAttributedString::initWithString_attributes(
			NSAttributedString::alloc(),
			&NSString::from_str(&about_credits()),
			Some(&attributes),
		)
	}
}

/// The window icon, decoded for the About panel. A missing icon is fine:
/// the panel falls back to the bundle icon.
fn about_icon() -> Option<Retained<NSImage>> {
	let data = NSData::with_bytes(ABOUT_ICON);
	NSImage::initWithData(NSImage::alloc(), &data)
}

fn append(menu: &Menu, item: &dyn muda::IsMenuItem) {
	if let Err(error) = menu.append(item) {
		tracing::error!("NativeMenu: failed to add a menu: {error}");
	}
}

fn append_to(submenu: &Submenu, item: &dyn muda::IsMenuItem) {
	if let Err(error) = submenu.append(item) {
		tracing::error!("NativeMenu: failed to add a menu item: {error}");
	}
}

/// Key equivalent for a `⇧⌘S`-style shortcut label.
///
/// Only ⌘ shortcuts get one: a bare key (`B`, `[`, `F9`) would be swallowed
/// by the menu even while typing. ⌘X / ⌘C / ⌘V stay with the focused text
/// field, which receives them as normal key presses (the app's own shortcut
/// handler still copies layers when no field has focus).
fn accelerator(shortcut: &str) -> Option<Accelerator> {
	let mut modifiers = Modifiers::empty();
	let mut key = None;
	for symbol in shortcut.chars() {
		match symbol {
			'⌘' => modifiers |= Modifiers::META,
			'⇧' => modifiers |= Modifiers::SHIFT,
			'⌥' => modifiers |= Modifiers::ALT,
			'⌃' => modifiers |= Modifiers::CONTROL,
			other => key = Some(other.to_ascii_uppercase()),
		}
	}
	let key = key.filter(char::is_ascii_alphanumeric)?;
	if !modifiers.contains(Modifiers::META) || (modifiers == Modifiers::META && matches!(key, 'X' | 'C' | 'V')) {
		return None;
	}
	let code = if key.is_ascii_digit() {
		format!("Digit{key}")
	} else {
		format!("Key{key}")
	};
	Some(Accelerator::new(modifiers, code.parse::<Code>().ok()?))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::message::ShellMessage;

	#[test]
	fn only_command_shortcuts_become_key_equivalents() {
		let save_as = accelerator("⇧⌘S").expect("⇧⌘S");
		assert_eq!(save_as.modifiers(), Modifiers::META | Modifiers::SHIFT);
		assert_eq!(save_as.key(), Code::KeyS);
		assert!(accelerator("⇧⌘C").is_some(), "pre-compose");
		for label in ["", "B", "[", "⌥[", "F9", "⌫", "Home", "⌘C", "⌘X", "⌘V"] {
			assert!(accelerator(label).is_none(), "{label}");
		}
	}

	#[test]
	fn about_panel_describes_the_app() {
		let credits = about_credits();
		for detail in [
			env!("CARGO_PKG_DESCRIPTION"),
			env!("CARGO_PKG_AUTHORS"),
			env!("CARGO_PKG_LICENSE"),
			env!("CARGO_PKG_REPOSITORY"),
		] {
			assert!(credits.contains(detail), "{detail}");
		}
		let attributed = about_credits_attributed();
		assert_eq!(attributed.length(), credits.encode_utf16().count());
		assert!(about_icon().is_some(), "icon");
	}

	#[test]
	fn ids_resolve_to_entry_actions() {
		let entries = |kind: MenuKind| match kind {
			MenuKind::Edit => vec![
				Entry::item("Undo", "⌘Z", Message::Tick),
				Entry::Separator,
				Entry::Item {
					label: "Copy",
					shortcut: "⌘C",
					action: None,
				},
			],
			_ => Vec::new(),
		};
		assert!(matches!(action("1:0", entries), Some(Message::Tick)));
		assert!(action("1:1", entries).is_none(), "separator");
		assert!(action("1:2", entries).is_none(), "disabled");
		assert!(action("9:0", entries).is_none());
		assert!(matches!(action(QUIT_ID, entries), Some(Message::CloseRequested(_))));
	}

	/// The File menu's import items (media and both subtitle workflows) resolve from the
	/// native menu ids too.
	#[test]
	fn file_menu_imports_resolve() {
		let entries = |kind: MenuKind| match kind {
			MenuKind::File => crate::shell::menu::import_entries(true, Message::Shell),
			_ => Vec::new(),
		};
		assert!(matches!(
			action("0:0", entries),
			Some(Message::Shell(ShellMessage::ImportMedia))
		));
		assert!(matches!(
			action("0:1", entries),
			Some(Message::Shell(ShellMessage::ImportSubtitles))
		));
		assert!(matches!(
			action("0:2", entries),
			Some(Message::Shell(ShellMessage::ImportSubtitlesAsClips))
		));
		assert!(action("0:3", entries).is_none());

		// Without a composition the subtitle items resolve to nothing.
		let closed = |kind: MenuKind| match kind {
			MenuKind::File => crate::shell::menu::import_entries(false, Message::Shell),
			_ => Vec::new(),
		};
		assert!(matches!(
			action("0:0", closed),
			Some(Message::Shell(ShellMessage::ImportMedia))
		));
		assert!(action("0:1", closed).is_none());
		assert!(action("0:2", closed).is_none());
	}
}
