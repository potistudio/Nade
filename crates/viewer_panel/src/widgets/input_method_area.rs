//! A transparent wrapper that turns the platform input method (IME) on while a text layer is
//! edited inline, with the candidate window placed at the caret.
//!
//! iced only enables the IME for widgets that call [`Shell::request_input_method`] on every
//! redraw. The viewer overlay is a canvas program, which cannot, so this wrapper asks on its
//! behalf. Composition ([`input_method::Event::Preedit`]) and commit events then reach the app
//! through its event subscription; the preedit is drawn on the spot by the overlay, so none is
//! passed to the runtime.

use iced::advanced::input_method::{self, InputMethod};
use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, overlay, renderer};
use iced::{Element, Event, Length, Rectangle, Size, Vector, window};

/// Everything needed to place the caret on screen for any widget size.
#[derive(Debug, Clone, Copy)]
pub struct CaretGeometry {
	pub frame: Size,
	pub zoom: f32,
	pub offset: Vector,
	/// Layer space → comp space.
	pub matrix: nade_core::Affine,
	/// Caret endpoints in layer space.
	pub caret: ([f32; 2], [f32; 2]),
}

impl CaretGeometry {
	/// Caret rect relative to a viewer of `size`.
	pub fn rect(&self, size: Size) -> Rectangle {
		let viewport = crate::widgets::viewport::Viewport::new(size, self.frame, self.zoom, self.offset);
		let (a, b) = self.caret;
		let a = viewport.comp_to_screen(self.matrix.apply(a));
		let b = viewport.comp_to_screen(self.matrix.apply(b));
		let (min_x, max_x) = (a.x.min(b.x), a.x.max(b.x));
		let (min_y, max_y) = (a.y.min(b.y), a.y.max(b.y));
		Rectangle::new(
			iced::Point::new(min_x, min_y),
			Size::new((max_x - min_x).max(1.0), (max_y - min_y).max(1.0)),
		)
	}
}

/// Wraps `content`, requesting the IME at `caret` (when set) on every redraw.
pub struct InputMethodArea<'a, Message, Theme, Renderer> {
	content: Element<'a, Message, Theme, Renderer>,
	caret: Option<CaretGeometry>,
}

impl<'a, Message, Theme, Renderer> InputMethodArea<'a, Message, Theme, Renderer> {
	pub fn new(content: impl Into<Element<'a, Message, Theme, Renderer>>, caret: Option<CaretGeometry>) -> Self {
		Self {
			content: content.into(),
			caret,
		}
	}
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer> for InputMethodArea<'_, Message, Theme, Renderer>
where
	Renderer: renderer::Renderer,
{
	fn children(&self) -> Vec<Tree> {
		vec![Tree::new(&self.content)]
	}

	fn diff(&self, tree: &mut Tree) {
		tree.diff_children(std::slice::from_ref(&self.content));
	}

	fn size(&self) -> Size<Length> {
		self.content.as_widget().size()
	}

	fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
		self.content
			.as_widget_mut()
			.layout(&mut tree.children[0], renderer, limits)
	}

	fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
		self.content
			.as_widget_mut()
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
		self.content.as_widget_mut().update(
			&mut tree.children[0],
			event,
			layout,
			cursor,
			renderer,
			clipboard,
			shell,
			viewport,
		);
		if let (Event::Window(window::Event::RedrawRequested(_)), Some(caret)) = (event, &self.caret) {
			let bounds = layout.bounds();
			let rect = caret.rect(bounds.size());
			shell.request_input_method(&InputMethod::<&str>::Enabled {
				cursor: Rectangle::new(iced::Point::new(bounds.x + rect.x, bounds.y + rect.y), rect.size()),
				purpose: input_method::Purpose::Normal,
				preedit: None,
			});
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
		self.content
			.as_widget()
			.mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
	}

	fn draw(
		&self,
		tree: &Tree,
		renderer: &mut Renderer,
		theme: &Theme,
		style: &renderer::Style,
		layout: Layout<'_>,
		cursor: mouse::Cursor,
		viewport: &Rectangle,
	) {
		self.content
			.as_widget()
			.draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
	}

	fn overlay<'b>(
		&'b mut self,
		tree: &'b mut Tree,
		layout: Layout<'b>,
		renderer: &Renderer,
		viewport: &Rectangle,
		translation: Vector,
	) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
		self.content
			.as_widget_mut()
			.overlay(&mut tree.children[0], layout, renderer, viewport, translation)
	}
}

impl<'a, Message, Theme, Renderer> From<InputMethodArea<'a, Message, Theme, Renderer>>
	for Element<'a, Message, Theme, Renderer>
where
	Message: 'a,
	Theme: 'a,
	Renderer: 'a + renderer::Renderer,
{
	fn from(area: InputMethodArea<'a, Message, Theme, Renderer>) -> Self {
		Element::new(area)
	}
}
