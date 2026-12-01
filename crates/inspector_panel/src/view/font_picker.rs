//! Searchable font family picker: one field that shows the current family, filters the
//! catalog as you type and drops the matches under it.
//!
//! - Click (or Tab into) the field to search; the list shows every family until you type.
//! - Typing highlights the best match; ↑ / ↓ (Tab / Shift-Tab) move through the matches,
//!   Enter picks the highlighted one, Escape or clicking elsewhere closes the list and keeps
//!   the current family.
//!
//! The search text lives in the panel state (`on_search` / `on_close`), so the caller
//! decides how matches are ranked and passes them in already filtered.

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Clipboard, Shell, overlay, renderer};
use iced::event::Event;
use iced::keyboard::{self, key::Named};
use iced::mouse;
use iced::widget::overlay::menu;
use iced::widget::text::LineHeight;
use iced::widget::text_input::{self, TextInput, Value};
use iced::{Element, Length, Padding, Pixels, Rectangle, Renderer, Size, Theme, Vector};

use crate::fonts::FamilyChoice;

/// Row shown in place of the matches when the search finds nothing (picking it just closes).
const NO_MATCH: &str = "No matching fonts";

/// Widget ID of the font picker's field, for focusing it from the shell.
pub fn font_picker_id() -> iced::widget::Id {
	iced::widget::Id::new("inspector-font-picker")
}

/// Messages of the inner text input.
#[derive(Debug, Clone)]
enum InputEvent {
	Changed(String),
}

pub(crate) struct FontPicker<'a, Message> {
	/// Families matching the search, best first (every family for an empty search).
	matches: &'a [FamilyChoice],
	/// Family the layer uses; shown while the field is not focused.
	selected: Value,
	/// Current search text (decides which row starts highlighted).
	search: String,
	text_input: TextInput<'a, InputEvent, Theme, Renderer>,
	on_search: Box<dyn Fn(String) -> Message + 'a>,
	on_select: Box<dyn Fn(String) -> Message + 'a>,
	on_close: Message,
	menu_padding: Padding,
	text_size: Pixels,
	line_height: LineHeight,
	/// Rows the list shows before it scrolls.
	menu_rows: usize,
	/// The list is at least this wide; a narrower field lets it grow to the left.
	menu_min_width: f32,
	menu_class: <Theme as menu::Catalog>::Class<'a>,
	/// The single "no match" row the menu shows when `matches` is empty.
	no_match: [FamilyChoice; 1],
}

impl<'a, Message: Clone> FontPicker<'a, Message> {
	/// `search` is the current search text; `on_close` must clear it.
	pub(crate) fn new(
		matches: &'a [FamilyChoice],
		search: &str,
		selected: &str,
		placeholder: &str,
		on_search: impl Fn(String) -> Message + 'a,
		on_select: impl Fn(String) -> Message + 'a,
		on_close: Message,
	) -> Self {
		Self {
			matches,
			selected: Value::new(selected),
			search: search.to_string(),
			text_input: TextInput::new(placeholder, search)
				.id(font_picker_id())
				.on_input(InputEvent::Changed),
			on_search: Box::new(on_search),
			on_select: Box::new(on_select),
			on_close,
			menu_padding: Padding::ZERO,
			text_size: Pixels(13.0),
			line_height: LineHeight::default(),
			menu_rows: 10,
			menu_min_width: 0.0,
			menu_class: <Theme as menu::Catalog>::default(),
			no_match: [FamilyChoice::new(NO_MATCH)],
		}
	}

	/// Padding of the field.
	pub(crate) fn padding(mut self, padding: impl Into<Padding>) -> Self {
		self.text_input = self.text_input.padding(padding);
		self
	}

	/// Padding of each row of the list.
	pub(crate) fn menu_padding(mut self, padding: impl Into<Padding>) -> Self {
		self.menu_padding = padding.into();
		self
	}

	pub(crate) fn size(mut self, size: impl Into<Pixels>) -> Self {
		self.text_size = size.into();
		self.text_input = self.text_input.size(self.text_size);
		self
	}

	pub(crate) fn line_height(mut self, line_height: impl Into<LineHeight>) -> Self {
		self.line_height = line_height.into();
		self.text_input = self.text_input.line_height(self.line_height);
		self
	}

	pub(crate) fn width(mut self, width: impl Into<Length>) -> Self {
		self.text_input = self.text_input.width(width);
		self
	}

	/// Rows the list shows before it scrolls.
	pub(crate) fn menu_rows(mut self, rows: usize) -> Self {
		self.menu_rows = rows.max(1);
		self
	}

	/// Smallest width of the list (long family names need more room than the field).
	pub(crate) fn menu_min_width(mut self, width: f32) -> Self {
		self.menu_min_width = width;
		self
	}

	pub(crate) fn input_style(mut self, style: impl Fn(&Theme, text_input::Status) -> text_input::Style + 'a) -> Self {
		self.text_input = self.text_input.style(style);
		self
	}

	pub(crate) fn menu_style(mut self, style: impl Fn(&Theme) -> menu::Style + 'a) -> Self {
		self.menu_class = Box::new(style);
		self
	}

	/// Row highlighted when the list opens or the matches change: the best match while
	/// searching. Without a search nothing is, so Enter never swaps the font by accident.
	fn initial_hover(&self) -> Option<usize> {
		(!self.search.is_empty() && !self.matches.is_empty()).then_some(0)
	}

	/// What the highlighted row was placed for; a change re-places it.
	fn list_key(&self) -> ListKey {
		ListKey {
			search: self.search.clone(),
			count: self.matches.len(),
			first: self.matches.first().map(|choice| choice.family.clone()),
		}
	}
}

#[derive(Debug, Clone, PartialEq, Default)]
struct ListKey {
	search: String,
	count: usize,
	first: Option<String>,
}

/// Widget state next to the inner text input's.
struct State {
	menu: menu::State,
	hovered: Option<usize>,
	/// Whether the list was showing (set by `overlay`, which also runs after a programmatic
	/// focus that `update` never sees).
	open: bool,
	list: ListKey,
}

fn input_state(tree: &Tree) -> &text_input::State<<Renderer as iced::advanced::text::Renderer>::Paragraph> {
	tree.children[0]
		.state
		.downcast_ref::<text_input::State<<Renderer as iced::advanced::text::Renderer>::Paragraph>>()
}

fn input_state_mut(tree: &mut Tree) -> &mut text_input::State<<Renderer as iced::advanced::text::Renderer>::Paragraph> {
	tree.children[0]
		.state
		.downcast_mut::<text_input::State<<Renderer as iced::advanced::text::Renderer>::Paragraph>>()
}

impl<Message: Clone> Widget<Message, Theme, Renderer> for FontPicker<'_, Message> {
	fn size(&self) -> Size<Length> {
		Widget::<InputEvent, Theme, Renderer>::size(&self.text_input)
	}

	fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
		let focused = input_state(tree).is_focused();
		self.text_input.layout(
			&mut tree.children[0],
			renderer,
			limits,
			(!focused).then_some(&self.selected),
		)
	}

	fn tag(&self) -> widget::tree::Tag {
		widget::tree::Tag::of::<State>()
	}

	fn state(&self) -> widget::tree::State {
		widget::tree::State::new(State {
			menu: menu::State::new(),
			hovered: None,
			open: false,
			list: ListKey::default(),
		})
	}

	fn children(&self) -> Vec<Tree> {
		vec![Tree::new(&self.text_input as &dyn Widget<InputEvent, Theme, Renderer>)]
	}

	fn diff(&self, tree: &mut Tree) {
		tree.diff_children(&[&self.text_input as &dyn Widget<InputEvent, Theme, Renderer>]);
	}

	fn operate(
		&mut self,
		tree: &mut Tree,
		layout: Layout<'_>,
		renderer: &Renderer,
		operation: &mut dyn widget::Operation,
	) {
		self.text_input
			.operate(&mut tree.children[0], layout, renderer, operation);
	}

	fn update(
		&mut self,
		tree: &mut Tree,
		event: &Event,
		layout: Layout<'_>,
		cursor: mouse::Cursor,
		renderer: &Renderer,
		clipboard: &mut dyn Clipboard,
		shell: &mut Shell<'_, Message>,
		viewport: &Rectangle,
	) {
		let was_focused = input_state(tree).is_focused();

		let mut typed = Vec::new();
		let mut local = Shell::new(&mut typed);
		self.text_input.update(
			&mut tree.children[0],
			event,
			layout,
			cursor,
			renderer,
			clipboard,
			&mut local,
			viewport,
		);
		if local.is_event_captured() {
			shell.capture_event();
		}
		shell.request_redraw_at(local.redraw_request());
		shell.request_input_method(local.input_method());
		for InputEvent::Changed(search) in typed {
			shell.publish((self.on_search)(search));
		}

		let focused = input_state(tree).is_focused();
		let state = tree.state.downcast_mut::<State>();
		if !focused {
			state.open = false;
		}

		let mut picked = None;
		if focused
			&& let Event::Keyboard(keyboard::Event::KeyPressed {
				key: keyboard::Key::Named(named),
				modifiers,
				..
			}) = event
		{
			let count = self.matches.len();
			match named {
				Named::Enter => {
					picked = Some(
						state
							.hovered
							.and_then(|index| self.matches.get(index))
							.map(|choice| choice.family.clone()),
					);
					shell.capture_event();
				}
				Named::ArrowUp | Named::Tab if *named == Named::ArrowUp || modifiers.shift() => {
					if count > 0 {
						let index = state.hovered.unwrap_or(0);
						state.hovered = Some(if index == 0 { count - 1 } else { index - 1 });
					}
					shell.capture_event();
					shell.request_redraw();
				}
				Named::ArrowDown | Named::Tab => {
					if count > 0 {
						state.hovered = Some(state.hovered.map_or(0, |index| (index + 1) % count));
					}
					shell.capture_event();
					shell.request_redraw();
				}
				_ => {}
			}
		}

		if let Some(family) = picked {
			// Enter on "no match" only closes the list.
			match family {
				Some(family) => shell.publish((self.on_select)(family)),
				None => shell.publish(self.on_close.clone()),
			}
			input_state_mut(tree).unfocus();
			tree.state.downcast_mut::<State>().open = false;
			shell.invalidate_widgets();
			return;
		}

		if was_focused != focused {
			// The list opens or closes: the tree (and the shown value) changes with it.
			shell.invalidate_widgets();
			if !focused && !self.search.is_empty() {
				shell.publish(self.on_close.clone());
			}
		}
	}

	fn mouse_interaction(
		&self,
		tree: &Tree,
		layout: Layout<'_>,
		cursor: mouse::Cursor,
		viewport: &Rectangle,
		renderer: &Renderer,
	) -> mouse::Interaction {
		self.text_input
			.mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
	}

	fn draw(
		&self,
		tree: &Tree,
		renderer: &mut Renderer,
		theme: &Theme,
		_style: &renderer::Style,
		layout: Layout<'_>,
		cursor: mouse::Cursor,
		viewport: &Rectangle,
	) {
		let focused = input_state(tree).is_focused();
		self.text_input.draw(
			&tree.children[0],
			renderer,
			theme,
			layout,
			cursor,
			(!focused).then_some(&self.selected),
			viewport,
		);
	}

	fn overlay<'b>(
		&'b mut self,
		tree: &'b mut Tree,
		layout: Layout<'b>,
		_renderer: &Renderer,
		viewport: &Rectangle,
		translation: Vector,
	) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
		if !input_state(tree).is_focused() {
			return None;
		}
		let list_key = self.list_key();
		let initial_hover = self.initial_hover();
		let Tree { state, children, .. } = tree;
		let State {
			menu,
			hovered,
			open,
			list,
		} = state.downcast_mut::<State>();
		if !*open {
			*open = true;
			*menu = menu::State::new();
			*list = list_key;
			*hovered = initial_hover;
		} else if *list != list_key {
			*list = list_key;
			*hovered = initial_hover;
		}
		let input = &mut children[0];
		let bounds = layout.bounds();
		let empty = self.matches.is_empty();
		let options: &'b [FamilyChoice] = if empty { &self.no_match } else { self.matches };
		let on_select = &self.on_select;
		let on_close = &self.on_close;

		let width = bounds.width.max(self.menu_min_width);
		let list = menu::Menu::new(
			menu,
			options,
			hovered,
			move |choice: FamilyChoice| {
				input
					.state
					.downcast_mut::<text_input::State<<Renderer as iced::advanced::text::Renderer>::Paragraph>>()
					.unfocus();
				if empty {
					on_close.clone()
				} else {
					on_select(choice.family)
				}
			},
			None,
			&self.menu_class,
		)
		.width(width)
		.padding(self.menu_padding)
		.text_size(self.text_size)
		.text_line_height(self.line_height);

		// A wider list grows to the left so it stays inside the panel.
		let mut position = layout.position() + translation;
		position.x = (position.x - (width - bounds.width)).max(viewport.x);
		let row_height = self.line_height.to_absolute(self.text_size).0 + self.menu_padding.y();
		let height = if options.len() > self.menu_rows {
			Length::Fixed(row_height * self.menu_rows as f32)
		} else {
			Length::Shrink
		};
		Some(list.overlay(position, *viewport, bounds.height, height))
	}
}

impl<'a, Message: Clone + 'a> From<FontPicker<'a, Message>> for Element<'a, Message> {
	fn from(picker: FontPicker<'a, Message>) -> Self {
		Element::new(picker)
	}
}
