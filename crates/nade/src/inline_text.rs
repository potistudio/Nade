//! Inline text editing on the viewer canvas: caret / selection state of the edited text layer,
//! keyboard and IME (input method) handling, and the overlay geometry the viewer draws.
//!
//! # Keymap (while a text layer is edited inline)
//!
//! "Inline arrows" run along the lines: `←` / `→` in horizontal text, `↑` / `↓` in vertical
//! text. "Cross arrows" change lines: `↑` / `↓` (horizontal), `→` (previous column) / `←` (next
//! column) in vertical text. `Shift` extends the selection on every movement.
//!
//! | Keys                              | Action                                                     |
//! |-----------------------------------|------------------------------------------------------------|
//! | Arrows                            | Move by grapheme / line (visual, [`CursorMove`])          |
//! | `⌥` + inline arrow                | Manual kerning ±20 /1000 em at the caret (`⇧`: ±100);      |
//! |                                   | with a selection: tracking of the selection ±20 / ±100     |
//! | `⌥` + cross arrow                 | Same as the plain arrow                                    |
//! | `⌃` + inline arrow                | Previous / next word                                       |
//! | `⌘` + inline arrow (macOS)        | Line start / end                                           |
//! | `⌘` + cross arrow (macOS)         | Document start / end                                       |
//! | `Home` / `End`                    | Line start / end (`⌘` / `Ctrl`: document start / end)      |
//! | `⌫` / `⌦`                         | Delete the selection or the previous / next grapheme       |
//! | `⌥⌫` / `⌥⌦`                       | Delete the previous / next word                            |
//! | `Enter`                           | Line break                                                 |
//! | `⌘Enter` / `Ctrl+Enter`           | Commit and end editing                                     |
//! | `⌘A` / `⌘C` / `⌘X` / `⌘V`         | Select all / copy / cut / paste (system clipboard)         |
//! | `⌘Z` `⇧⌘Z` `⌘S` `⇧⌘S` `⌘O` `⌘I` `⌘E` `⌘M` | Passed on to the app (undo, redo, save, open, …) |
//! | `Esc` / click outside             | End editing (handled by the shell / viewer)                |
//!
//! Every other key is consumed, so single-key app shortcuts (`V`, `H`, `T`, `Space`, `J`, `K`,
//! `Delete`, …) never fire while typing. Kerning uses `⌥` + arrow like Adobe's apps, so word
//! jumps live on `⌃` + arrow (the Windows / Linux convention, also free on macOS where `⌥` is
//! taken); `⌥` + arrow therefore never moves the caret by word.

use std::ops::Range;
use std::sync::Arc;

use iced::advanced::input_method;
use iced::keyboard::{self, Modifiers, key::Named};
use nade_core::{CompositionId, InstanceId};
use nade_typography::{
	Caret, CaretAffinity, CharacterStylePatch, CursorMove, FontCatalog, TextDocument, TextLayout, TextLayoutCache,
	flatten_spans, snap_char_boundary, style_at,
};
use nade_viewer_panel::InlineTextOverlay;

use crate::history::CoalesceKind;

/// Manual kerning / tracking step of `⌥` + arrow (1/1000 em) …
pub const KERNING_STEP: f32 = 20.0;
/// … and with `⇧` held.
pub const KERNING_STEP_LARGE: f32 = 100.0;

/// The text layer being edited inline and its caret.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineTextEdit {
	pub composition: CompositionId,
	pub instance: InstanceId,
	/// Caret byte offset into the committed text.
	pub cursor: usize,
	/// Side of `cursor` the caret is drawn on where a direction boundary gives the offset two
	/// positions (set by clicks and arrow keys, reset to downstream by edits).
	pub affinity: CaretAffinity,
	/// Other end of the selection (`== cursor` when collapsed).
	pub anchor: usize,
	/// IME composition shown at the caret, not yet part of the document.
	pub preedit: String,
	/// Clause of `preedit` the IME is converting (byte range inside `preedit`).
	pub preedit_selection: Option<Range<usize>>,
	/// Another text field (Properties) is being typed in: the canvas stops asking for the IME
	/// until the user comes back to the text (a click on it or a key the editor receives).
	pub ime_suspended: bool,
}

/// A key press for the inline editor.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyInput {
	pub key: keyboard::Key,
	pub modifiers: Modifiers,
	/// Text the key produces (layout and dead keys applied).
	pub text: Option<String>,
}

/// What the shell does after a key press during inline editing.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyOutcome {
	/// Consumed by the editor; `changed` when the document changed.
	Handled { changed: bool },
	/// Write `text` to the system clipboard (`cut`: the selection was removed as well).
	Copy { text: String, cut: bool },
	/// Read the system clipboard and insert it ([`InlineTextEdit::insert`]).
	Paste,
	/// Commit and end inline editing (`⌘Enter` / `Ctrl+Enter`).
	Finish,
	/// Not an editing key: let the app shortcuts have it (undo, save, …).
	Shortcut,
}

/// Cursor action of a navigation key.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Navigation {
	Move(CursorMove),
	/// Plain inline arrow: collapses a selection to its start / end instead of moving.
	Step {
		forward: bool,
	},
	Kern(f32),
}

/// Layout the caret math runs on: the document at `time`, as the viewer shows it.
///
/// Shared through [`TextLayoutCache::global`]: overlay redraws, hit tests and caret moves on
/// unchanged text never re-shape it.
pub fn layout_document(document: &TextDocument, time: f32) -> Arc<TextLayout> {
	TextLayoutCache::global().get_or_layout(&document.evaluate(time), FontCatalog::global())
}

impl InlineTextEdit {
	pub fn new(composition: CompositionId, instance: InstanceId, caret: Caret) -> Self {
		Self {
			composition,
			instance,
			cursor: caret.offset,
			affinity: caret.affinity,
			anchor: caret.offset,
			preedit: String::new(),
			preedit_selection: None,
			ime_suspended: false,
		}
	}

	/// Drops the IME composition (after undo / redo replaced the text under it).
	pub fn clear_preedit(&mut self) {
		self.preedit.clear();
		self.preedit_selection = None;
	}

	/// Selection as an ordered byte range (empty when collapsed).
	pub fn selection(&self) -> Range<usize> {
		self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
	}

	pub fn has_selection(&self) -> bool {
		self.cursor != self.anchor
	}

	/// The caret: its offset and the side it is drawn on.
	pub fn caret(&self) -> Caret {
		Caret {
			offset: self.cursor,
			affinity: self.affinity,
		}
	}

	fn collapse(&mut self, at: usize) {
		self.cursor = at;
		self.anchor = at;
		self.affinity = CaretAffinity::Downstream;
	}

	/// Keeps the caret and the anchor inside `text` on char boundaries (after undo / redo or an
	/// edit from elsewhere). A caret that had to move loses its affinity.
	pub fn clamp_to(&mut self, text: &str) {
		let cursor = snap_char_boundary(text, self.cursor);
		if cursor != self.cursor {
			self.affinity = CaretAffinity::Downstream;
		}
		self.cursor = cursor;
		self.anchor = snap_char_boundary(text, self.anchor);
	}

	/// Places the caret at `caret`; `extend` keeps the anchor (Shift + click, drags).
	pub fn place_caret(&mut self, caret: Caret, extend: bool) {
		self.cursor = caret.offset;
		self.affinity = caret.affinity;
		if !extend {
			self.anchor = caret.offset;
		}
	}

	/// Replaces the selection with `text` (line breaks normalized to `\n`). Returns whether the
	/// document changed.
	pub fn insert(&mut self, document: &mut TextDocument, text: &str) -> bool {
		let text = text.replace("\r\n", "\n").replace('\r', "\n");
		if text.is_empty() && !self.has_selection() {
			return false;
		}
		let caret = document.replace_range(self.selection(), &text);
		self.collapse(caret);
		true
	}

	/// Deletes the selection, returning whether there was one.
	fn delete_selection(&mut self, document: &mut TextDocument) -> bool {
		if !self.has_selection() {
			return false;
		}
		let caret = document.delete_range(self.selection());
		self.collapse(caret);
		true
	}

	/// Selected text.
	pub fn selected_text<'a>(&self, document: &'a TextDocument) -> &'a str {
		document.text.get(self.selection()).unwrap_or("")
	}

	/// The document as shown while composing: the committed text with the IME composition
	/// inserted at the caret. `None` without a composition.
	pub fn preview_document(&self, document: &TextDocument) -> Option<TextDocument> {
		if self.preedit.is_empty() {
			return None;
		}
		let mut preview = document.clone();
		preview.insert_str(self.cursor, &self.preedit);
		Some(preview)
	}

	/// Whether the canvas text takes IME input: the viewer has the panel focus and no other text
	/// field suspended it. Only a click on the text or a key the editor receives resumes it.
	pub fn accepts_ime(&self, viewer_focused: bool) -> bool {
		viewer_focused && !self.ime_suspended
	}

	/// [`Self::handle_input_method`] while the canvas text owns the IME
	/// ([`Self::accepts_ime`]); `None` (nothing touched, not even the suspension) otherwise.
	///
	/// Returns `(changed, refresh)`: whether the committed document changed, and whether the
	/// shown text (committed or composing) did.
	pub fn route_input_method(
		&mut self,
		document: &mut TextDocument,
		event: &input_method::Event,
		viewer_focused: bool,
	) -> Option<(bool, bool)> {
		if !self.accepts_ime(viewer_focused) {
			return None;
		}
		let composing = self.preedit.clone();
		let changed = self.handle_input_method(document, event);
		Some((changed, changed || self.preedit != composing))
	}

	/// Handles an IME event. Returns whether the committed document changed.
	///
	/// A composition replaces the selection as soon as it starts; it is only shown (see
	/// [`InlineTextEdit::preview_document`]) until the IME commits it.
	pub fn handle_input_method(&mut self, document: &mut TextDocument, event: &input_method::Event) -> bool {
		match event {
			input_method::Event::Opened => false,
			input_method::Event::Preedit(content, selection) => {
				if content.is_empty() {
					self.preedit.clear();
					self.preedit_selection = None;
					return false;
				}
				let changed = self.delete_selection(document);
				self.preedit.clone_from(content);
				self.preedit_selection = selection
					.clone()
					.map(|range| snap_char_boundary(content, range.start)..snap_char_boundary(content, range.end));
				changed
			}
			input_method::Event::Commit(text) => {
				self.preedit.clear();
				self.preedit_selection = None;
				self.insert(document, text)
			}
			input_method::Event::Closed => {
				self.preedit.clear();
				self.preedit_selection = None;
				false
			}
		}
	}

	/// Handles a key press. `layout` lays out the (committed) document for visual movement.
	pub fn handle_key(
		&mut self,
		document: &mut TextDocument,
		layout: impl Fn(&TextDocument) -> Arc<TextLayout>,
		input: &KeyInput,
	) -> KeyOutcome {
		self.clamp_to(&document.text);
		let modifiers = input.modifiers;
		// 変換中のキーは IME のもの
		if !self.preedit.is_empty() {
			return KeyOutcome::Handled { changed: false };
		}

		if modifiers.command()
			&& let keyboard::Key::Character(c) = input.key.as_ref()
		{
			return self.command_key(document, &c.to_lowercase(), modifiers.shift());
		}

		if is_finish_key(input) {
			return KeyOutcome::Finish;
		}

		if let keyboard::Key::Named(named) = input.key.as_ref() {
			let vertical = document.paragraph.writing_mode.is_vertical();
			if let Some(navigation) = navigation(named, modifiers, vertical) {
				return self.navigate(document, layout, navigation, modifiers.shift());
			}
			match named {
				Named::Backspace | Named::Delete => {
					if self.delete_selection(document) {
						return KeyOutcome::Handled { changed: true };
					}
					let forward = named == Named::Delete;
					let other = match (forward, modifiers.alt()) {
						(false, false) => document.prev_grapheme_boundary(self.cursor),
						(false, true) => document.prev_word_boundary(self.cursor),
						(true, false) => document.next_grapheme_boundary(self.cursor),
						(true, true) => document.next_word_boundary(self.cursor),
					};
					if other == self.cursor {
						return KeyOutcome::Handled { changed: false };
					}
					let caret = document.delete_range(self.cursor.min(other)..self.cursor.max(other));
					self.collapse(caret);
					return KeyOutcome::Handled { changed: true };
				}
				Named::Enter => {
					return KeyOutcome::Handled {
						changed: self.insert(document, "\n"),
					};
				}
				_ => {}
			}
		}

		if !modifiers.command()
			&& !modifiers.control()
			&& let Some(text) = &input.text
		{
			let typed: String = text.chars().filter(|c| is_typed_char(*c)).collect();
			if !typed.is_empty() {
				return KeyOutcome::Handled {
					changed: self.insert(document, &typed),
				};
			}
		}
		// 単キーのショートカット（V / H / T / Space / Delete …）は編集中は発火させない
		KeyOutcome::Handled { changed: false }
	}

	/// `⌘` + letter.
	fn command_key(&mut self, document: &mut TextDocument, key: &str, shift: bool) -> KeyOutcome {
		match (key, shift) {
			("a", false) => {
				self.anchor = 0;
				self.cursor = document.text.len();
				self.affinity = CaretAffinity::Downstream;
				KeyOutcome::Handled { changed: false }
			}
			("c", false) | ("x", false) if self.has_selection() => {
				let text = self.selected_text(document).to_string();
				let cut = key == "x";
				if cut {
					self.delete_selection(document);
				}
				KeyOutcome::Copy { text, cut }
			}
			("v", false) => KeyOutcome::Paste,
			// 取り消し・保存・開く・読み込み・書き出しはアプリに任せる
			("z" | "s", _) | ("o" | "i" | "e" | "m", false) => KeyOutcome::Shortcut,
			// レイヤー操作（複製・分割など）は編集中は無効
			_ => KeyOutcome::Handled { changed: false },
		}
	}

	fn navigate(
		&mut self,
		document: &mut TextDocument,
		layout: impl Fn(&TextDocument) -> Arc<TextLayout>,
		navigation: Navigation,
		extend: bool,
	) -> KeyOutcome {
		let movement = match navigation {
			Navigation::Kern(delta) => return self.kern(document, delta),
			Navigation::Step { forward } if self.has_selection() && !extend => {
				let selection = self.selection();
				self.collapse(if forward { selection.end } else { selection.start });
				return KeyOutcome::Handled { changed: false };
			}
			Navigation::Step { forward } => {
				let vertical = document.paragraph.writing_mode.is_vertical();
				match (vertical, forward) {
					(false, false) => CursorMove::Left,
					(false, true) => CursorMove::Right,
					(true, false) => CursorMove::Up,
					(true, true) => CursorMove::Down,
				}
			}
			Navigation::Move(movement) => movement,
		};
		let caret = layout(document).move_caret(&document.text, self.caret(), movement);
		self.place_caret(caret, extend);
		KeyOutcome::Handled { changed: false }
	}

	/// `⌥` + inline arrow: pair kerning at a collapsed caret, tracking of a selection.
	fn kern(&mut self, document: &mut TextDocument, delta: f32) -> KeyOutcome {
		if !self.has_selection() {
			let before = document.kerning_overrides.clone();
			document.adjust_kerning_at(self.cursor, delta);
			return KeyOutcome::Handled {
				changed: document.kerning_overrides != before,
			};
		}
		let selection = self.selection();
		let current = style_at(
			&document.default_style,
			&flatten_spans(&document.text, &document.spans),
			selection.start,
		)
		.tracking;
		document.apply_style_patch(
			selection,
			CharacterStylePatch {
				tracking: Some(current + delta),
				..CharacterStylePatch::default()
			},
		);
		KeyOutcome::Handled { changed: true }
	}

	/// Overlay geometry for the viewer: caret, selection and composition of the shown text.
	///
	/// The viewer only asks for the IME while it has the panel focus (`viewer_focused`) and no
	/// other text field took over, so a composition never lands on the canvas from elsewhere.
	pub fn overlay(
		&self,
		document: &TextDocument,
		time: f32,
		is_area_text: bool,
		viewer_focused: bool,
	) -> InlineTextOverlay {
		let preview = self.preview_document(document);
		let shown = preview.as_ref().unwrap_or(document);
		let layout = layout_document(shown, time);
		let composing = !self.preedit.is_empty();
		let caret = match &self.preedit_selection {
			Some(range) if composing => self.cursor + range.end,
			_ if composing => self.cursor + self.preedit.len(),
			_ => self.cursor,
		};
		let caret = Caret {
			offset: caret,
			// 変換中のキャレットは変換文字列の中にある
			affinity: if composing {
				CaretAffinity::Downstream
			} else {
				self.affinity
			},
		};
		let preedit = self.cursor..self.cursor + self.preedit.len();
		InlineTextOverlay {
			instance: self.instance,
			caret: layout.caret_segment_for(caret),
			selection_rects: if composing {
				Vec::new()
			} else {
				layout.selection_rects(self.selection())
			},
			preedit_rects: if composing {
				layout.selection_rects(preedit)
			} else {
				Vec::new()
			},
			preedit_focus_rects: match &self.preedit_selection {
				Some(range) if composing && range.start < range.end => {
					layout.selection_rects(self.cursor + range.start..self.cursor + range.end)
				}
				_ => Vec::new(),
			},
			writing_mode: shown.paragraph.writing_mode,
			is_area_text,
			requests_ime: self.accepts_ime(viewer_focused),
		}
	}
}

/// Navigation action of `named` (see the module keymap).
fn navigation(named: Named, modifiers: Modifiers, vertical: bool) -> Option<Navigation> {
	let large = modifiers.shift();
	// 行方向の矢印（前 / 次）と、行をまたぐ矢印（前の行 / 次の行）
	let (inline, cross) = match (named, vertical) {
		(Named::ArrowLeft, false) | (Named::ArrowUp, true) => (Some(false), None),
		(Named::ArrowRight, false) | (Named::ArrowDown, true) => (Some(true), None),
		(Named::ArrowUp, false) | (Named::ArrowRight, true) => (None, Some(false)),
		(Named::ArrowDown, false) | (Named::ArrowLeft, true) => (None, Some(true)),
		(Named::Home, _) if modifiers.command() => return Some(Navigation::Move(CursorMove::DocStart)),
		(Named::End, _) if modifiers.command() => return Some(Navigation::Move(CursorMove::DocEnd)),
		(Named::Home, _) => return Some(Navigation::Move(CursorMove::LineStart)),
		(Named::End, _) => return Some(Navigation::Move(CursorMove::LineEnd)),
		_ => return None,
	};
	if let Some(forward) = inline {
		if modifiers.alt() {
			let step = if large { KERNING_STEP_LARGE } else { KERNING_STEP };
			return Some(Navigation::Kern(if forward { step } else { -step }));
		}
		if is_line_jump(modifiers) {
			return Some(Navigation::Move(if forward {
				CursorMove::LineEnd
			} else {
				CursorMove::LineStart
			}));
		}
		if modifiers.control() {
			return Some(Navigation::Move(if forward {
				CursorMove::NextWord
			} else {
				CursorMove::PrevWord
			}));
		}
		return Some(Navigation::Step { forward });
	}
	let forward = cross?;
	if is_line_jump(modifiers) {
		return Some(Navigation::Move(if forward {
			CursorMove::DocEnd
		} else {
			CursorMove::DocStart
		}));
	}
	// 前の行は横書きなら上、縦書きなら右の列
	Some(Navigation::Move(match (vertical, forward) {
		(false, false) => CursorMove::Up,
		(false, true) => CursorMove::Down,
		(true, false) => CursorMove::Right,
		(true, true) => CursorMove::Left,
	}))
}

/// `⌘Enter` / `Ctrl+Enter`: commit and stop editing (plain `Enter` breaks the line).
fn is_finish_key(input: &KeyInput) -> bool {
	matches!(input.key.as_ref(), keyboard::Key::Named(Named::Enter))
		&& (input.modifiers.command() || input.modifiers.control())
}

/// Undo grouping of a key press that changed the document: typing and deleting characters
/// (and `⌥` + arrow kerning) merge into one undo step while they follow each other quickly;
/// line breaks, cut / paste and everything else get their own step (`None`).
pub fn coalesce_kind(input: &KeyInput) -> Option<CoalesceKind> {
	let modifiers = input.modifiers;
	match input.key.as_ref() {
		keyboard::Key::Named(Named::Backspace | Named::Delete) => Some(CoalesceKind::Typing),
		keyboard::Key::Named(Named::ArrowLeft | Named::ArrowRight | Named::ArrowUp | Named::ArrowDown)
			if modifiers.alt() =>
		{
			Some(CoalesceKind::Kerning)
		}
		keyboard::Key::Named(Named::Enter) => None,
		_ if modifiers.command() || modifiers.control() => None,
		_ => input
			.text
			.as_deref()
			.is_some_and(|text| text.chars().any(is_typed_char))
			.then_some(CoalesceKind::Typing),
	}
}

/// `⌘` + arrow jumps to line / document edges (macOS only: elsewhere `Ctrl` is the word key).
fn is_line_jump(modifiers: Modifiers) -> bool {
	cfg!(target_os = "macos") && modifiers.logo()
}

/// Characters a key press may type: no control characters, no macOS function-key private use
/// characters (arrows and friends report text in `U+F700..=U+F8FF`).
fn is_typed_char(c: char) -> bool {
	!c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&c)
}

#[cfg(test)]
mod tests {
	use super::*;
	use nade_typography::WritingMode;

	fn edit_at(cursor: usize) -> InlineTextEdit {
		InlineTextEdit::new(CompositionId::new(0), InstanceId::new(0), Caret::downstream(cursor))
	}

	fn document(text: &str) -> TextDocument {
		TextDocument::new(text)
	}

	fn named(key: Named, modifiers: Modifiers) -> KeyInput {
		KeyInput {
			key: keyboard::Key::Named(key),
			modifiers,
			text: None,
		}
	}

	fn typed(text: &str) -> KeyInput {
		KeyInput {
			key: keyboard::Key::Character(text.into()),
			modifiers: Modifiers::empty(),
			text: Some(text.to_string()),
		}
	}

	fn command(key: &str, modifiers: Modifiers) -> KeyInput {
		KeyInput {
			key: keyboard::Key::Character(key.into()),
			modifiers: Modifiers::COMMAND | modifiers,
			text: None,
		}
	}

	fn press(edit: &mut InlineTextEdit, document: &mut TextDocument, input: KeyInput) -> KeyOutcome {
		edit.handle_key(document, |document| layout_document(document, 0.0), &input)
	}

	/// `⌘Enter` / `Ctrl+Enter` ends editing without typing a line break; plain `Enter` breaks.
	#[test]
	fn command_enter_finishes_editing() {
		let mut doc = document("Hi");
		let mut edit = edit_at(2);
		for modifiers in [Modifiers::COMMAND, Modifiers::CTRL] {
			assert_eq!(
				press(&mut edit, &mut doc, named(Named::Enter, modifiers)),
				KeyOutcome::Finish
			);
		}
		assert_eq!(doc.text, "Hi");
		assert_eq!(
			press(&mut edit, &mut doc, named(Named::Enter, Modifiers::SHIFT)),
			KeyOutcome::Handled { changed: true }
		);
		assert_eq!(doc.text, "Hi\n");
	}

	/// Typing, deleting and kerning coalesce; line breaks and command keys do not.
	#[test]
	fn key_presses_classify_their_undo_grouping() {
		assert_eq!(coalesce_kind(&typed("a")), Some(CoalesceKind::Typing));
		assert_eq!(
			coalesce_kind(&named(Named::Backspace, Modifiers::ALT)),
			Some(CoalesceKind::Typing)
		);
		assert_eq!(
			coalesce_kind(&named(Named::ArrowRight, Modifiers::ALT | Modifiers::SHIFT)),
			Some(CoalesceKind::Kerning)
		);
		assert_eq!(coalesce_kind(&named(Named::Enter, Modifiers::empty())), None);
		assert_eq!(coalesce_kind(&command("v", Modifiers::empty())), None);
		assert_eq!(coalesce_kind(&command("x", Modifiers::empty())), None);
	}

	/// A suspended session keeps its caret but stops asking the viewer for the IME.
	#[test]
	fn suspended_sessions_do_not_request_the_ime() {
		let doc = document("Hi");
		let mut edit = edit_at(1);
		assert!(edit.overlay(&doc, 0.0, false, true).requests_ime);
		assert!(
			!edit.overlay(&doc, 0.0, false, false).requests_ime,
			"another panel has the focus"
		);
		edit.ime_suspended = true;
		assert!(!edit.overlay(&doc, 0.0, false, true).requests_ime);

		edit.preedit = "か".to_string();
		edit.preedit_selection = Some(0..3);
		edit.clear_preedit();
		assert!(edit.preedit.is_empty() && edit.preedit_selection.is_none());
	}

	#[test]
	fn typing_inserts_at_the_caret_and_replaces_the_selection() {
		let mut doc = document("Hello");
		let mut edit = edit_at(5);
		assert_eq!(
			press(&mut edit, &mut doc, typed("!")),
			KeyOutcome::Handled { changed: true }
		);
		assert_eq!(doc.text, "Hello!");
		assert_eq!(edit.cursor, 6);

		edit.anchor = 0;
		edit.cursor = 5;
		press(&mut edit, &mut doc, typed("Bye"));
		assert_eq!(doc.text, "Bye!");
		assert_eq!((edit.cursor, edit.anchor), (3, 3));

		press(&mut edit, &mut doc, named(Named::Enter, Modifiers::empty()));
		assert_eq!(doc.text, "Bye\n!");
	}

	/// Single-key app shortcuts type their letter instead (and `Space` a space).
	#[test]
	fn single_key_shortcuts_are_blocked_while_editing() {
		let mut doc = document("");
		let mut edit = edit_at(0);
		for key in ["v", "h", "t", "z", " ", "j", "k", "i", "o"] {
			assert_eq!(
				press(&mut edit, &mut doc, typed(key)),
				KeyOutcome::Handled { changed: true },
				"{key:?}"
			);
		}
		assert_eq!(doc.text, "vhtz jkio");
		// Keys without text (F9, Tab, Page Up) are swallowed too.
		for key in [Named::F9, Named::Tab, Named::PageUp] {
			assert_eq!(
				press(&mut edit, &mut doc, named(key, Modifiers::empty())),
				KeyOutcome::Handled { changed: false }
			);
		}
		assert_eq!(doc.text, "vhtz jkio");
	}

	/// Undo / redo / save reach the app; layer shortcuts (duplicate, split) are blocked.
	#[test]
	fn command_shortcuts() {
		let mut doc = document("Hello");
		let mut edit = edit_at(0);
		assert_eq!(
			press(&mut edit, &mut doc, command("z", Modifiers::empty())),
			KeyOutcome::Shortcut
		);
		assert_eq!(
			press(&mut edit, &mut doc, command("z", Modifiers::SHIFT)),
			KeyOutcome::Shortcut
		);
		assert_eq!(
			press(&mut edit, &mut doc, command("s", Modifiers::empty())),
			KeyOutcome::Shortcut
		);
		for key in ["d", "k", "y"] {
			assert_eq!(
				press(&mut edit, &mut doc, command(key, Modifiers::empty())),
				KeyOutcome::Handled { changed: false }
			);
		}

		press(&mut edit, &mut doc, command("a", Modifiers::empty()));
		assert_eq!(edit.selection(), 0..5);
		assert_eq!(
			press(&mut edit, &mut doc, command("c", Modifiers::empty())),
			KeyOutcome::Copy {
				text: "Hello".to_string(),
				cut: false
			}
		);
		assert_eq!(doc.text, "Hello");
		assert_eq!(
			press(&mut edit, &mut doc, command("x", Modifiers::empty())),
			KeyOutcome::Copy {
				text: "Hello".to_string(),
				cut: true
			}
		);
		assert_eq!(doc.text, "");
		assert_eq!(
			press(&mut edit, &mut doc, command("v", Modifiers::empty())),
			KeyOutcome::Paste
		);
		assert!(edit.insert(&mut doc, "a\r\nb"));
		assert_eq!(doc.text, "a\nb");
	}

	#[test]
	fn backspace_and_delete_work_on_graphemes_and_selections() {
		// "e" + combining acute is one grapheme.
		let mut doc = document("ae\u{301}b");
		let mut edit = edit_at(4);
		press(&mut edit, &mut doc, named(Named::Backspace, Modifiers::empty()));
		assert_eq!(doc.text, "ab");
		assert_eq!(edit.cursor, 1);

		press(&mut edit, &mut doc, named(Named::Delete, Modifiers::empty()));
		assert_eq!(doc.text, "a");
		assert_eq!(
			press(&mut edit, &mut doc, named(Named::Delete, Modifiers::empty())),
			KeyOutcome::Handled { changed: false }
		);

		let mut doc = document("one two");
		let mut edit = edit_at(7);
		press(&mut edit, &mut doc, named(Named::Backspace, Modifiers::ALT));
		assert_eq!(doc.text, "one ");

		let mut edit = InlineTextEdit {
			anchor: 1,
			..edit_at(3)
		};
		press(&mut edit, &mut doc, named(Named::Delete, Modifiers::empty()));
		assert_eq!(doc.text, "o ");
		assert_eq!(edit.cursor, 1);
	}

	#[test]
	fn arrows_move_and_extend_the_selection() {
		let mut doc = document("Hello world");
		let mut edit = edit_at(0);
		press(&mut edit, &mut doc, named(Named::ArrowRight, Modifiers::empty()));
		assert_eq!(edit.cursor, 1);
		press(&mut edit, &mut doc, named(Named::ArrowRight, Modifiers::SHIFT));
		press(&mut edit, &mut doc, named(Named::ArrowRight, Modifiers::SHIFT));
		assert_eq!(edit.selection(), 1..3);
		// A plain arrow collapses the selection to its side.
		press(&mut edit, &mut doc, named(Named::ArrowLeft, Modifiers::empty()));
		assert_eq!((edit.cursor, edit.anchor), (1, 1));

		press(&mut edit, &mut doc, named(Named::End, Modifiers::empty()));
		assert_eq!(edit.cursor, 11);
		press(&mut edit, &mut doc, named(Named::Home, Modifiers::SHIFT));
		assert_eq!(edit.selection(), 0..11);

		// Ctrl + arrow: words.
		let mut edit = edit_at(0);
		press(&mut edit, &mut doc, named(Named::ArrowRight, Modifiers::CTRL));
		assert_ne!(edit.cursor, 0);
		assert!(edit.cursor <= 6, "{}", edit.cursor);
		assert_eq!(doc.text, "Hello world", "navigation never edits");
	}

	/// Vertical text: ↑ / ↓ run along the column, ← moves to the next column.
	#[test]
	fn vertical_arrows_follow_the_columns() {
		let mut doc = document("あいう\nえお");
		doc.paragraph.writing_mode = WritingMode::VerticalRl;
		let mut edit = edit_at(0);
		press(&mut edit, &mut doc, named(Named::ArrowDown, Modifiers::empty()));
		assert_eq!(edit.cursor, "あ".len());
		press(&mut edit, &mut doc, named(Named::ArrowUp, Modifiers::empty()));
		assert_eq!(edit.cursor, 0);
		press(&mut edit, &mut doc, named(Named::ArrowLeft, Modifiers::empty()));
		assert!(edit.cursor >= "あいう\n".len(), "{}", edit.cursor);
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn command_arrows_jump_to_line_and_document_edges() {
		let mut doc = document("ab\ncd");
		let mut edit = edit_at(4);
		press(&mut edit, &mut doc, named(Named::ArrowLeft, Modifiers::LOGO));
		assert_eq!(edit.cursor, 3);
		press(&mut edit, &mut doc, named(Named::ArrowRight, Modifiers::LOGO));
		assert_eq!(edit.cursor, 5);
		press(&mut edit, &mut doc, named(Named::ArrowUp, Modifiers::LOGO));
		assert_eq!(edit.cursor, 0);
		press(
			&mut edit,
			&mut doc,
			named(Named::ArrowDown, Modifiers::LOGO | Modifiers::SHIFT),
		);
		assert_eq!(edit.selection(), 0..5);
	}

	/// ⌥ + inline arrow kerns the pair at the caret (±20, ⇧ ±100) without moving it.
	#[test]
	fn alt_arrows_kern_manually() {
		let mut doc = document("AV");
		let mut edit = edit_at(1);
		assert_eq!(
			press(&mut edit, &mut doc, named(Named::ArrowRight, Modifiers::ALT)),
			KeyOutcome::Handled { changed: true }
		);
		assert_eq!(doc.kerning_at(1), 20.0);
		press(&mut edit, &mut doc, named(Named::ArrowLeft, Modifiers::ALT));
		press(
			&mut edit,
			&mut doc,
			named(Named::ArrowLeft, Modifiers::ALT | Modifiers::SHIFT),
		);
		assert_eq!(doc.kerning_at(1), -100.0);
		press(
			&mut edit,
			&mut doc,
			named(Named::ArrowRight, Modifiers::ALT | Modifiers::SHIFT),
		);
		assert_eq!(doc.kerning_at(1), 0.0);
		assert_eq!((edit.cursor, edit.anchor), (1, 1), "kerning never moves the caret");
		assert_eq!(doc.text, "AV");

		// ⌥ + cross arrow is a plain line move, not kerning.
		press(&mut edit, &mut doc, named(Named::ArrowDown, Modifiers::ALT));
		assert_eq!(doc.kerning_at(1), 0.0);
	}

	/// Vertical text kerns with ⌥ + ↑ / ↓; a selection gets tracking instead.
	#[test]
	fn alt_arrows_kern_vertical_text_and_track_selections() {
		let mut doc = document("縦書き");
		doc.paragraph.writing_mode = WritingMode::VerticalRl;
		let mut edit = edit_at("縦".len());
		press(&mut edit, &mut doc, named(Named::ArrowDown, Modifiers::ALT));
		assert_eq!(doc.kerning_at("縦".len()), 20.0);
		press(&mut edit, &mut doc, named(Named::ArrowLeft, Modifiers::ALT));
		assert_eq!(doc.kerning_at("縦".len()), 20.0, "← is a cross arrow in vertical text");

		let mut doc = document("Hello");
		let mut edit = InlineTextEdit {
			anchor: 0,
			..edit_at(5)
		};
		press(
			&mut edit,
			&mut doc,
			named(Named::ArrowRight, Modifiers::ALT | Modifiers::SHIFT),
		);
		assert_eq!(doc.evaluate(0.0).style_at(2).tracking, 100.0);
		assert_eq!(doc.default_style.tracking, 0.0);
		assert!(doc.kerning_overrides.is_empty());
	}

	/// The composition is only previewed until the IME commits it.
	#[test]
	fn ime_preedit_previews_then_commits() {
		let mut doc = document("ab");
		let mut edit = edit_at(1);
		let changed = edit.handle_input_method(
			&mut doc,
			&input_method::Event::Preedit("にほん".to_string(), Some(0.."に".len())),
		);
		assert!(!changed);
		assert_eq!(doc.text, "ab", "the committed text is untouched");
		assert_eq!(edit.preview_document(&doc).unwrap().text, "aにほんb");
		// Keys typed during composition belong to the IME.
		assert_eq!(
			press(&mut edit, &mut doc, typed("x")),
			KeyOutcome::Handled { changed: false }
		);
		assert_eq!(doc.text, "ab");

		let overlay = edit.overlay(&doc, 0.0, false, true);
		assert!(!overlay.preedit_rects.is_empty());
		assert!(!overlay.preedit_focus_rects.is_empty());
		assert!(overlay.selection_rects.is_empty());

		assert!(!edit.handle_input_method(&mut doc, &input_method::Event::Preedit(String::new(), None)));
		assert!(edit.handle_input_method(&mut doc, &input_method::Event::Commit("日本".to_string())));
		assert_eq!(doc.text, "a日本b");
		assert_eq!(edit.cursor, 1 + "日本".len());
		assert!(edit.preview_document(&doc).is_none());
		assert!(edit.overlay(&doc, 0.0, false, true).preedit_rects.is_empty());
	}

	/// A composition replaces the selection; closing the IME drops an unfinished one.
	#[test]
	fn ime_replaces_the_selection_and_cancels_on_close() {
		let mut doc = document("Hello");
		let mut edit = InlineTextEdit {
			anchor: 0,
			..edit_at(5)
		};
		assert!(edit.handle_input_method(&mut doc, &input_method::Event::Preedit("か".to_string(), None)));
		assert_eq!(doc.text, "");
		edit.handle_input_method(&mut doc, &input_method::Event::Closed);
		assert!(edit.preedit.is_empty());
		assert_eq!(doc.text, "");
	}

	/// While another panel (the Inspector) has the focus, IME events never reach the canvas
	/// text: a composition does not delete its selection, a commit inserts nothing.
	#[test]
	fn unfocused_viewers_ignore_the_ime() {
		let mut doc = document("Hello");
		let mut edit = InlineTextEdit {
			anchor: 0,
			..edit_at(5)
		};
		let before = edit.clone();
		for event in [
			input_method::Event::Opened,
			input_method::Event::Preedit("か".to_string(), Some(0..3)),
			input_method::Event::Commit("か".to_string()),
			input_method::Event::Closed,
		] {
			assert_eq!(edit.route_input_method(&mut doc, &event, false), None, "{event:?}");
		}
		assert_eq!(doc.text, "Hello");
		assert_eq!(edit, before, "selection and composition untouched");

		// Focused, the same composition replaces the selection.
		assert_eq!(
			edit.route_input_method(&mut doc, &input_method::Event::Preedit("か".to_string(), None), true),
			Some((true, true))
		);
		assert_eq!(doc.text, "");
		assert_eq!(
			edit.route_input_method(&mut doc, &input_method::Event::Commit("か".to_string()), true),
			Some((true, true))
		);
		assert_eq!(doc.text, "か");
	}

	/// IME open / close (and any other IME event) never resume a suspended session; only a
	/// click on the text or a key the editor receives does.
	#[test]
	fn ime_events_never_resume_a_suspended_session() {
		let mut doc = document("Hi");
		let mut edit = edit_at(2);
		edit.ime_suspended = true;
		for event in [
			input_method::Event::Opened,
			input_method::Event::Closed,
			input_method::Event::Preedit("か".to_string(), None),
			input_method::Event::Commit("か".to_string()),
		] {
			assert_eq!(edit.route_input_method(&mut doc, &event, true), None, "{event:?}");
			assert!(edit.ime_suspended);
		}
		assert_eq!(doc.text, "Hi");

		// Even unrouted, the editor itself never touches the suspension.
		let mut edit = edit_at(2);
		edit.ime_suspended = true;
		edit.handle_input_method(&mut doc, &input_method::Event::Opened);
		edit.handle_input_method(&mut doc, &input_method::Event::Closed);
		assert!(edit.ime_suspended);
	}

	/// Drawn caret x of `edit`.
	fn caret_x(edit: &InlineTextEdit, doc: &TextDocument) -> f32 {
		edit.overlay(doc, 0.0, false, true).caret.0[0]
	}

	/// ← / → walk every visual edge of a mixed-direction line in screen order (through the
	/// right-to-left run), and a click on a direction boundary draws the caret where it landed.
	#[test]
	fn arrows_and_clicks_follow_mixed_direction_carets() {
		let mut doc = document("abc אבג def");
		let mut edit = edit_at(0);
		let mut xs = vec![caret_x(&edit, &doc)];
		let mut carets = vec![edit.caret()];
		for _ in 0..20 {
			press(&mut edit, &mut doc, named(Named::ArrowRight, Modifiers::empty()));
			if edit.caret() == *carets.last().unwrap() {
				break;
			}
			let x = caret_x(&edit, &doc);
			assert!(x > xs.last().unwrap() + 1e-3, "{carets:?} → {:?}", edit.caret());
			xs.push(x);
			carets.push(edit.caret());
		}
		assert_eq!(xs.len(), 12, "11 graphemes, 12 caret stops: {carets:?}");
		// The run "ג ב א" is entered at ג's left edge, the space's upstream side.
		assert_eq!(carets[4], Caret::upstream(4));
		assert_eq!(carets[5], Caret::downstream(8));
		assert_eq!(edit.cursor, doc.text.len());

		let mut back = vec![caret_x(&edit, &doc)];
		for _ in 0..20 {
			let caret = edit.caret();
			press(&mut edit, &mut doc, named(Named::ArrowLeft, Modifiers::empty()));
			if edit.caret() == caret {
				break;
			}
			let x = caret_x(&edit, &doc);
			assert!(x < back.last().unwrap() - 1e-3, "{caret:?} → {:?}", edit.caret());
			back.push(x);
		}
		assert_eq!(back.len(), xs.len());
		for (left, right) in back.iter().rev().zip(&xs) {
			assert!((left - right).abs() < 1e-3, "{back:?} vs {xs:?}");
		}
		assert_eq!(edit.cursor, 0);

		// A click just right of ג's left edge (like `place_inline_caret`).
		let edge = xs[4];
		let overlay = edit.overlay(&doc, 0.0, false, true);
		let y = (overlay.caret.0[1] + overlay.caret.1[1]) * 0.5;
		let layout = layout_document(&doc, 0.0);
		edit.place_caret(layout.hit_test_caret([edge + (xs[5] - edge) * 0.2, y]), false);
		assert_eq!(edit.caret(), Caret::upstream(10));
		assert!((caret_x(&edit, &doc) - edge).abs() < 1e-3, "drawn at ג's left edge");
		// Typing there resets the affinity.
		press(&mut edit, &mut doc, typed("x"));
		assert_eq!(edit.affinity, CaretAffinity::Downstream);
	}

	#[test]
	fn clamping_snaps_to_char_boundaries() {
		let mut edit = InlineTextEdit {
			anchor: 100,
			..edit_at(2)
		};
		edit.clamp_to("日本");
		assert_eq!((edit.cursor, edit.anchor), (0, "日本".len()));
	}
}
