//! Scrubbable numeric field (After Effects "hot text" / Cavalry style).
//!
//! - Drag horizontally to scrub (Shift ×10, Option ×0.1).
//! - Click to type a value; Enter/Tab commits, Escape cancels, clicking
//!   elsewhere commits.
//! - Command-click resets to the default value.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::text::{self as advanced_text};
use iced::advanced::widget::{self, Widget};
use iced::advanced::{Clipboard, Shell, input_method, mouse};
use iced::event::Event;
use iced::keyboard::{self, key::Named};
use iced::mouse::Cursor;
use iced::{Border, Color, Element, Length, Pixels, Point, Rectangle, Size, border};
use nade_constants::style::{
	ACCENT_COLOR, BORDER_RADIUS, FONT_LABEL, KEYFRAME_COLOR, TEXT_PRIMARY_COLOR, WELL_COLOR, WIDGET_COLOR,
	WIDGET_HOVER_COLOR, mix,
};

use crate::view::ROW_HEIGHT;

/// Keyframe state of the property behind a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyState {
	#[default]
	Static,
	/// Animated, but no key at the current time.
	Animated,
	/// A key sits on the current time.
	OnKey,
}

const DRAG_THRESHOLD: f32 = 2.0;
const TEXT_PADDING: f32 = 7.0;
/// Digits sit on the baseline of a line box that reserves room for descenders, so centring the
/// box leaves the text looking a touch high; push it down to centre the glyphs themselves.
const TEXT_OFFSET_Y: f32 = 0.5;

/// Side of a [`NumberField`] that touches a neighbouring field, whose corners are squared off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
	/// A field follows on the right.
	Right,
	/// A field precedes on the left.
	Left,
}

pub struct NumberField<'a, Message> {
	value: f32,
	default_value: f32,
	step: f32,
	precision: usize,
	scale: f32,
	suffix: &'static str,
	prefix: Option<(&'static str, Color)>,
	key_state: KeyState,
	on_change: Box<dyn Fn(f32) -> Message + 'a>,
	width: Length,
	join: Option<Join>,
	overhang: f32,
}

impl<'a, Message> NumberField<'a, Message> {
	pub fn new(value: f32, on_change: impl Fn(f32) -> Message + 'a) -> Self {
		Self {
			value,
			default_value: 0.0,
			step: 0.1,
			precision: 2,
			scale: 1.0,
			suffix: "",
			prefix: None,
			key_state: KeyState::Static,
			on_change: Box::new(on_change),
			width: Length::Fill,
			join: None,
			overhang: 0.0,
		}
	}

	/// Value restored by Command-click.
	pub fn default_value(mut self, value: f32) -> Self {
		self.default_value = value;
		self
	}

	/// Change in value per scrubbed pixel.
	pub fn step(mut self, step: f32) -> Self {
		self.step = step;
		self
	}

	pub fn precision(mut self, precision: usize) -> Self {
		self.precision = precision;
		self
	}

	/// Display multiplier (e.g. `100.0` to show `0.85` as `85`).
	pub fn scale(mut self, scale: f32) -> Self {
		self.scale = scale;
		self
	}

	pub fn suffix(mut self, suffix: &'static str) -> Self {
		self.suffix = suffix;
		self
	}

	/// Inline axis label drawn at the left edge.
	pub fn prefix(mut self, label: &'static str, color: Color) -> Self {
		self.prefix = Some((label, color));
		self
	}

	pub fn key_state(mut self, key_state: KeyState) -> Self {
		self.key_state = key_state;
		self
	}

	/// Square off the corners on the side touching a neighbouring field and stretch the background
	/// `overhang` px over the gap between them, so the pair reads as one piece while the text
	/// stays exactly where it is.
	pub fn joined(mut self, join: Option<Join>, overhang: f32) -> Self {
		self.join = join;
		self.overhang = overhang;
		self
	}

	pub fn width(mut self, width: impl Into<Length>) -> Self {
		self.width = width.into();
		self
	}

	fn corner_radius(&self) -> border::Radius {
		let round = BORDER_RADIUS;
		match self.join {
			None => round.into(),
			Some(Join::Right) => border::Radius {
				top_left: round,
				top_right: 0.0,
				bottom_right: 0.0,
				bottom_left: round,
			},
			Some(Join::Left) => border::Radius {
				top_left: 0.0,
				top_right: round,
				bottom_right: round,
				bottom_left: 0.0,
			},
		}
	}

	fn display(&self) -> String {
		format!("{:.*}{}", self.precision, self.value * self.scale, self.suffix)
	}

	fn draft(&self) -> String {
		let shown = format!("{:.*}", self.precision, self.value * self.scale);
		// 末尾の 0 を落として編集しやすくする
		if shown.contains('.') {
			shown.trim_end_matches('0').trim_end_matches('.').to_string()
		} else {
			shown
		}
	}
}

pub fn number_field<'a, Message>(value: f32, on_change: impl Fn(f32) -> Message + 'a) -> NumberField<'a, Message> {
	NumberField::new(value, on_change)
}

#[derive(Debug, Clone, PartialEq, Default)]
enum Mode {
	#[default]
	Idle,
	Pressed {
		start: Point,
	},
	Scrubbing {
		start_x: f32,
		start_value: f32,
	},
	Editing {
		draft: String,
		/// The whole draft is selected; typing replaces it.
		replace: bool,
	},
}

#[derive(Debug, Default)]
struct State {
	mode: Mode,
	modifiers: keyboard::Modifiers,
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer> for NumberField<'_, Message>
where
	Renderer: advanced_text::Renderer<Font = iced::Font>,
{
	fn size(&self) -> Size<Length> {
		Size {
			width: self.width,
			height: Length::Fixed(ROW_HEIGHT),
		}
	}

	fn layout(&mut self, _tree: &mut widget::Tree, _renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
		layout::Node::new(limits.resolve(self.width, Length::Fixed(ROW_HEIGHT), Size::new(48.0, ROW_HEIGHT)))
	}

	fn tag(&self) -> widget::tree::Tag {
		widget::tree::Tag::of::<State>()
	}

	fn state(&self) -> widget::tree::State {
		widget::tree::State::new(State::default())
	}

	fn draw(
		&self,
		tree: &widget::Tree,
		renderer: &mut Renderer,
		_theme: &Theme,
		_style: &renderer::Style,
		layout: Layout<'_>,
		cursor: Cursor,
		viewport: &Rectangle,
	) {
		let state = tree.state.downcast_ref::<State>();
		let bounds = layout.bounds();
		let hovered = cursor.is_over(bounds);
		let editing = matches!(state.mode, Mode::Editing { .. });

		let mut background = match state.mode {
			Mode::Editing { .. } => WELL_COLOR,
			Mode::Scrubbing { .. } => WIDGET_HOVER_COLOR,
			_ if hovered => WIDGET_HOVER_COLOR,
			_ => WIDGET_COLOR,
		};
		if self.key_state == KeyState::OnKey && !editing {
			background = mix(background, KEYFRAME_COLOR, 0.14);
		}

		let mut surface = bounds;
		match self.join {
			Some(Join::Right) => surface.width += self.overhang,
			Some(Join::Left) => {
				surface.x -= self.overhang;
				surface.width += self.overhang;
			}
			None => {}
		}
		renderer.fill_quad(
			renderer::Quad {
				bounds: surface,
				border: Border {
					radius: self.corner_radius(),
					width: if editing { 1.0 } else { 0.0 },
					color: ACCENT_COLOR,
				},
				..Default::default()
			},
			background,
		);

		let font = renderer.default_font();
		let center_y = bounds.center_y() + TEXT_OFFSET_Y;
		let mut value_left = bounds.x + TEXT_PADDING;

		// 狭くて値と重なる場合は軸ラベルを省く
		let estimated = self.display().chars().count() as f32 * FONT_LABEL * 0.6;
		let prefix = self
			.prefix
			.filter(|_| bounds.width - TEXT_PADDING * 2.0 >= estimated + 12.0);

		if let Some((label, color)) = prefix {
			renderer.fill_text(
				text_spec(
					label.to_string(),
					bounds,
					FONT_LABEL - 1.0,
					advanced_text::Alignment::Left,
					font,
				),
				Point::new(bounds.x + TEXT_PADDING, center_y),
				color,
				*viewport,
			);
			value_left += 10.0;
		}

		let value_area = Rectangle {
			x: value_left,
			width: (bounds.x + bounds.width - TEXT_PADDING - value_left).max(0.0),
			..bounds
		};

		match &state.mode {
			Mode::Editing { draft, replace } => {
				let approx = draft.chars().count() as f32 * FONT_LABEL * 0.58;
				let text_right = value_area.x + value_area.width;
				if *replace && !draft.is_empty() {
					renderer.fill_quad(
						renderer::Quad {
							bounds: Rectangle {
								x: text_right - approx - 1.0,
								y: center_y - FONT_LABEL * 0.65,
								width: approx + 2.0,
								height: FONT_LABEL * 1.3,
							},
							border: Border {
								radius: 4.5.into(),
								..Default::default()
							},
							..Default::default()
						},
						Color {
							a: 0.45,
							..ACCENT_COLOR
						},
					);
				}
				renderer.fill_text(
					text_spec(
						draft.clone(),
						value_area,
						FONT_LABEL,
						advanced_text::Alignment::Right,
						font,
					),
					Point::new(text_right, center_y),
					TEXT_PRIMARY_COLOR,
					*viewport,
				);
				if !*replace {
					renderer.fill_quad(
						renderer::Quad {
							bounds: Rectangle {
								x: text_right + 1.0,
								y: center_y - FONT_LABEL * 0.6,
								width: 1.0,
								height: FONT_LABEL * 1.2,
							},
							..Default::default()
						},
						ACCENT_COLOR,
					);
				}
			}
			_ => {
				let color = match self.key_state {
					KeyState::Static => TEXT_PRIMARY_COLOR,
					KeyState::Animated | KeyState::OnKey => KEYFRAME_COLOR,
				};
				let (align, anchor_x) = if prefix.is_some() {
					(advanced_text::Alignment::Right, value_area.x + value_area.width)
				} else {
					(advanced_text::Alignment::Center, value_area.center_x())
				};
				renderer.fill_text(
					text_spec(self.display(), value_area, FONT_LABEL, align, font),
					Point::new(anchor_x, center_y),
					color,
					*viewport,
				);
			}
		}
	}

	fn update(
		&mut self,
		tree: &mut widget::Tree,
		event: &Event,
		layout: Layout<'_>,
		cursor: Cursor,
		_renderer: &Renderer,
		_clipboard: &mut dyn Clipboard,
		shell: &mut Shell<'_, Message>,
		_viewport: &Rectangle,
	) {
		let state = tree.state.downcast_mut::<State>();
		let bounds = layout.bounds();

		if let Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
			state.modifiers = *modifiers;
		}

		if let Mode::Editing { draft, replace } = &mut state.mode {
			match event {
				Event::Keyboard(keyboard::Event::KeyPressed { key, text, .. }) => {
					match key.as_ref() {
						keyboard::Key::Named(Named::Enter | Named::Tab) => {
							if let Ok(parsed) = draft.trim().parse::<f32>() {
								shell.publish((self.on_change)(parsed / self.scale));
							}
							state.mode = Mode::Idle;
						}
						keyboard::Key::Named(Named::Escape) => state.mode = Mode::Idle,
						keyboard::Key::Named(Named::Backspace) => {
							if *replace {
								draft.clear();
							} else {
								draft.pop();
							}
							*replace = false;
						}
						_ => {
							if let Some(text) = text {
								type_numeric(draft, replace, text);
							}
						}
					}
					shell.capture_event();
					shell.request_redraw();
				}
				// 入力中の IME イベントはここで止め、キャンバスのテキストへ漏らさない
				Event::InputMethod(ime) => {
					if let input_method::Event::Commit(text) = ime
						&& type_numeric(draft, replace, text)
					{
						shell.request_redraw();
					}
					shell.capture_event();
				}
				Event::Keyboard(keyboard::Event::KeyReleased { .. }) => shell.capture_event(),
				Event::Mouse(mouse::Event::ButtonPressed(_)) if !cursor.is_over(bounds) => {
					if let Ok(parsed) = draft.trim().parse::<f32>() {
						shell.publish((self.on_change)(parsed / self.scale));
					}
					state.mode = Mode::Idle;
				}
				_ => {}
			}
			return;
		}

		match event {
			Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
				if let Some(position) = cursor.position_over(bounds) {
					state.mode = Mode::Pressed { start: position };
					shell.capture_event();
				}
			}
			Event::Mouse(mouse::Event::CursorMoved { position }) => match state.mode {
				Mode::Pressed { start } if (position.x - start.x).abs() > DRAG_THRESHOLD => {
					state.mode = Mode::Scrubbing {
						start_x: start.x,
						start_value: self.value,
					};
					shell.capture_event();
				}
				Mode::Scrubbing { start_x, start_value } => {
					let speed = if state.modifiers.shift() {
						10.0
					} else if state.modifiers.alt() {
						0.1
					} else {
						1.0
					};
					let next = start_value + (position.x - start_x) * self.step * speed;
					let next = (next * 1000.0).round() / 1000.0;
					if (next - self.value).abs() > f32::EPSILON {
						shell.publish((self.on_change)(next));
					}
					shell.capture_event();
				}
				_ => {}
			},
			Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => match state.mode {
				Mode::Pressed { .. } => {
					state.mode = if state.modifiers.command() {
						shell.publish((self.on_change)(self.default_value));
						Mode::Idle
					} else {
						Mode::Editing {
							draft: self.draft(),
							replace: true,
						}
					};
					shell.capture_event();
					shell.request_redraw();
				}
				Mode::Scrubbing { .. } => {
					state.mode = Mode::Idle;
					shell.capture_event();
				}
				_ => {}
			},
			_ => {}
		}
	}

	fn mouse_interaction(
		&self,
		tree: &widget::Tree,
		layout: Layout<'_>,
		cursor: Cursor,
		_viewport: &Rectangle,
		_renderer: &Renderer,
	) -> mouse::Interaction {
		let state = tree.state.downcast_ref::<State>();
		match state.mode {
			Mode::Scrubbing { .. } => mouse::Interaction::ResizingHorizontally,
			Mode::Editing { .. } if cursor.is_over(layout.bounds()) => mouse::Interaction::Text,
			_ if cursor.is_over(layout.bounds()) => mouse::Interaction::ResizingHorizontally,
			_ => mouse::Interaction::default(),
		}
	}
}

/// Appends the numeric characters of `text` to `draft` (replacing it while `replace` is set):
/// ASCII digits, `.`, `-`, `+`, `e` / `E`, and their fullwidth forms typed through a CJK input
/// method. Returns whether anything was typed.
fn type_numeric(draft: &mut String, replace: &mut bool, text: &str) -> bool {
	let accepted: String = text.chars().filter_map(numeric_char).collect();
	if accepted.is_empty() {
		return false;
	}
	if *replace {
		draft.clear();
	}
	draft.push_str(&accepted);
	*replace = false;
	true
}

/// `c` as a character of a typed number, fullwidth forms folded to ASCII.
fn numeric_char(c: char) -> Option<char> {
	match c {
		'0'..='9' | '.' | '-' | '+' | 'e' | 'E' => Some(c),
		'０'..='９' => char::from_u32(u32::from(c) - u32::from('０') + u32::from('0')),
		'．' => Some('.'),
		'－' => Some('-'),
		'＋' => Some('+'),
		_ => None,
	}
}

fn text_spec(
	content: String,
	bounds: Rectangle,
	size: f32,
	align_x: advanced_text::Alignment,
	font: iced::Font,
) -> advanced_text::Text {
	advanced_text::Text {
		content,
		// 幅で折り返さないよう十分に広く取る（位置合わせは align_x で行う）
		bounds: Size::new(bounds.width.max(1.0) + 512.0, bounds.height),
		size: Pixels(size),
		line_height: advanced_text::LineHeight::Relative(1.2),
		font,
		align_x,
		align_y: iced::alignment::Vertical::Center,
		shaping: advanced_text::Shaping::Basic,
		wrapping: advanced_text::Wrapping::None,
	}
}

impl<'a, Message, Theme, Renderer> From<NumberField<'a, Message>> for Element<'a, Message, Theme, Renderer>
where
	Message: 'a,
	Renderer: advanced_text::Renderer<Font = iced::Font> + 'a,
{
	fn from(widget: NumberField<'a, Message>) -> Self {
		Element::new(widget)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[derive(Debug, Clone, PartialEq)]
	enum Changed {
		Value(f32),
	}

	fn editing_tree(draft: &str) -> widget::Tree {
		widget::Tree {
			tag: widget::tree::Tag::of::<State>(),
			state: widget::tree::State::new(State {
				mode: Mode::Editing {
					draft: draft.to_string(),
					replace: true,
				},
				modifiers: keyboard::Modifiers::default(),
			}),
			children: Vec::new(),
		}
	}

	/// Feeds `event` to an editing field; returns whether it was captured and the messages.
	fn feed(tree: &mut widget::Tree, event: Event) -> (bool, Vec<Changed>) {
		let mut field = NumberField::new(1.0, Changed::Value);
		let node = layout::Node::new(Size::new(80.0, ROW_HEIGHT));
		let mut messages = Vec::new();
		let mut shell = Shell::new(&mut messages);
		let viewport = Rectangle::new(Point::ORIGIN, Size::new(80.0, ROW_HEIGHT));
		Widget::<Changed, iced::Theme, ()>::update(
			&mut field,
			tree,
			&event,
			Layout::new(&node),
			Cursor::Unavailable,
			&(),
			&mut iced::advanced::clipboard::Null,
			&mut shell,
			&viewport,
		);
		let captured = shell.is_event_captured();
		(captured, messages)
	}

	fn draft(tree: &widget::Tree) -> (String, bool) {
		match &tree.state.downcast_ref::<State>().mode {
			Mode::Editing { draft, replace } => (draft.clone(), *replace),
			mode => panic!("not editing: {mode:?}"),
		}
	}

	#[test]
	fn fullwidth_characters_fold_to_ascii() {
		let typed: String = "１２．５ｅ－３＋x".chars().filter_map(numeric_char).collect();
		assert_eq!(typed, "12.5-3+");
		assert_eq!(numeric_char('ｅ'), None, "fullwidth letters are not numeric");
	}

	/// IME events never pass an editing field (they would reach the canvas text otherwise).
	#[test]
	fn editing_captures_every_input_method_event() {
		let mut tree = editing_tree("1");
		for event in [
			input_method::Event::Opened,
			input_method::Event::Preedit("１".to_string(), None),
			input_method::Event::Closed,
		] {
			let (captured, messages) = feed(&mut tree, Event::InputMethod(event));
			assert!(captured);
			assert!(messages.is_empty());
		}
		assert_eq!(draft(&tree), ("1".to_string(), true), "a composition types nothing");

		let (captured, _) = feed(
			&mut tree,
			Event::InputMethod(input_method::Event::Commit("１２．５".to_string())),
		);
		assert!(captured);
		assert_eq!(draft(&tree), ("12.5".to_string(), false));

		// Committed text without numbers is still swallowed.
		let (captured, _) = feed(
			&mut tree,
			Event::InputMethod(input_method::Event::Commit("あ".to_string())),
		);
		assert!(captured);
		assert_eq!(draft(&tree), ("12.5".to_string(), false));

		let enter = Event::Keyboard(keyboard::Event::KeyPressed {
			key: keyboard::Key::Named(Named::Enter),
			modified_key: keyboard::Key::Named(Named::Enter),
			physical_key: keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
			location: keyboard::Location::Standard,
			modifiers: keyboard::Modifiers::default(),
			text: None,
			repeat: false,
		});
		let (_, messages) = feed(&mut tree, enter);
		assert_eq!(messages, vec![Changed::Value(12.5)]);
	}

	/// An idle field leaves IME events to the rest of the window.
	#[test]
	fn idle_fields_ignore_input_method_events() {
		let mut tree = editing_tree("");
		tree.state.downcast_mut::<State>().mode = Mode::Idle;
		let (captured, _) = feed(
			&mut tree,
			Event::InputMethod(input_method::Event::Commit("1".to_string())),
		);
		assert!(!captured);
	}
}
