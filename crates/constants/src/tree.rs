//! Outline rows shared by the Layers and Assets panels (Finder-style
//! sidebar rows: inset selection pill, disclosure chevron, tinted glyph).

use std::borrow::Cow;

use iced::widget::text::Wrapping;
use iced::widget::{Space, container, hover, mouse_area, row};
use iced::{Alignment, Border, Color, Element, Length};

use crate::icons::{Icon, icon, icon_transformed};
use crate::style::{
	BORDER_RADIUS, FONT_LABEL, FONT_TINY, ROW_HEIGHT, SPACE_2, SPACE_3, TEXT_MUTED_COLOR, TEXT_PRIMARY_COLOR,
	TEXT_PRIMARY_COLOR_INVERTED, TREE_INDENT, WARNING_COLOR,
};
use crate::widgets::{list_row, mono_label, ui_label};

/// Disclosure state of a row that has children.
#[derive(Debug, Clone)]
pub struct Disclosure<Message> {
	pub expanded: bool,
	pub on_toggle: Message,
}

/// One outline row.
pub struct TreeRow<'a, Message> {
	pub depth: usize,
	pub disclosure: Option<Disclosure<Message>>,
	pub icon: Icon,
	pub icon_color: Color,
	/// Borrowed when the caller already owns the text.
	pub label: Cow<'a, str>,
	/// Replaces the label while the name is edited in place (fills the row).
	pub editor: Option<Element<'a, Message>>,
	/// Trailing mono label; borrowed when the caller already owns the text.
	pub meta: Option<Cow<'a, str>>,
	/// The trailing label reports a problem (drawn in the warning color).
	pub meta_warning: bool,
	pub selected: bool,
	pub on_select: Message,
	pub on_open: Message,
	/// Sent on a right-click, before the context menu opens (`None`: the
	/// row ignores it).
	pub on_context: Option<Message>,
}

impl<'a, Message: Clone + 'a> TreeRow<'a, Message> {
	pub fn view(self) -> Element<'a, Message> {
		let selected = self.selected;
		let fg = |color: Color| if selected { TEXT_PRIMARY_COLOR_INVERTED } else { color };

		let disclosure: Element<'a, Message> = match self.disclosure {
			Some(Disclosure { expanded, on_toggle }) => mouse_area(
				container(icon_transformed(
					Icon::ChevronRight,
					9.0,
					fg(TEXT_MUTED_COLOR),
					if expanded { std::f32::consts::FRAC_PI_2 } else { 0.0 },
					1.0,
				))
				.width(14)
				.height(ROW_HEIGHT)
				.center_y(ROW_HEIGHT),
			)
			.on_press(on_toggle)
			.into(),
			None => Space::new().width(14).into(),
		};

		let name: Element<'a, Message> = match self.editor {
			Some(editor) => editor,
			// 行の高さは固定なので、長い名前は折り返さずに末尾を切る
			None => container(
				match self.label {
					Cow::Borrowed(label) => ui_label(label, FONT_LABEL),
					Cow::Owned(label) => ui_label(label, FONT_LABEL),
				}
				.color(fg(TEXT_PRIMARY_COLOR))
				.wrapping(Wrapping::None),
			)
			.width(Length::Fill)
			.clip(true)
			.into(),
		};
		let mut content = row![
			Space::new().width(self.depth as f32 * TREE_INDENT),
			disclosure,
			icon(self.icon, 14.0, fg(self.icon_color)),
			name,
		]
		.spacing(SPACE_3)
		.align_y(Alignment::Center)
		.height(ROW_HEIGHT);

		if let Some(meta) = self.meta {
			// 借用したまま渡せるものはアロケートしない
			let meta = match meta {
				Cow::Borrowed(meta) => mono_label(meta, FONT_TINY),
				Cow::Owned(meta) => mono_label(meta, FONT_TINY),
			};
			content = content.push(meta.color(match (selected, self.meta_warning) {
				(true, false) => Color::from_rgba(1.0, 1.0, 1.0, 0.75),
				(true, true) => TEXT_PRIMARY_COLOR_INVERTED,
				(false, false) => TEXT_MUTED_COLOR,
				(false, true) => WARNING_COLOR,
			}));
		}

		let base = container(content)
			.width(Length::Fill)
			.height(ROW_HEIGHT)
			.padding([0.0, SPACE_2 + 2.0])
			.style(list_row(selected));

		let row: Element<'a, Message> = if selected {
			base.into()
		} else {
			// ホバー時だけ淡いハイライトを重ねる
			hover(
				base,
				container(Space::new())
					.width(Length::Fill)
					.height(ROW_HEIGHT)
					.style(|_| container::Style {
						background: Some(Color::from_rgba(1.0, 1.0, 1.0, 0.05).into()),
						border: Border {
							radius: BORDER_RADIUS.into(),
							..Default::default()
						},
						..Default::default()
					}),
			)
		};

		let mut area = mouse_area(row).on_press(self.on_select).on_double_click(self.on_open);
		if let Some(message) = self.on_context {
			area = area.on_right_press(message);
		}
		container(area).padding([0.0, SPACE_2 + 2.0]).into()
	}
}
