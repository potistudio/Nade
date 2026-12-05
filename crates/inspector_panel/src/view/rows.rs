//! A stack of property rows with a hairline between neighbouring rows.

use iced::widget::column;
use iced::{Element, Length};
use nade_constants::style::SPACE_1;
use nade_constants::widgets;

use crate::InspectorMessage;

/// Builds like a column, but draws a hairline between two consecutive rows.
#[derive(Default)]
pub(crate) struct Rows<'a> {
	rows: Vec<Element<'a, InspectorMessage>>,
}

impl<'a> Rows<'a> {
	pub(crate) fn new() -> Self {
		Self::default()
	}

	pub(crate) fn push(mut self, row: impl Into<Element<'a, InspectorMessage>>) -> Self {
		self.rows.push(row.into());
		self
	}
}

impl<'a> From<Rows<'a>> for Element<'a, InspectorMessage> {
	fn from(rows: Rows<'a>) -> Self {
		let mut stack = column![].spacing(SPACE_1).width(Length::Fill);
		for (index, row) in rows.rows.into_iter().enumerate() {
			if index > 0 {
				stack = stack.push(widgets::separator());
			}
			stack = stack.push(row);
		}
		stack.into()
	}
}
