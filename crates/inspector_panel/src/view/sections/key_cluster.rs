//! `[‹][◆][›]` key cluster shared by the Text rows and the animator cards, plus the key state
//! they render.

use iced::widget::{Space, button, row, tooltip};
use iced::{Alignment, Color, Element};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{KEYFRAME_COLOR, TEXT_MUTED_COLOR, TEXT_SECONDARY_COLOR};
use nade_constants::widgets::{self, button_body_center};

use crate::InspectorMessage;
use crate::view::{KEY_CLUSTER_WIDTH, ROW_HEIGHT};

/// Key state of one stopwatch row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct RowKeys {
	/// Any channel of the row has keys.
	pub animated: bool,
	/// A key of the row sits on the playhead.
	pub on_key: bool,
	/// A key exists before / after the playhead.
	pub previous: bool,
	pub next: bool,
}

/// `[‹][◆][›]` — key navigation around the stopwatch toggle.
pub(crate) fn key_cluster<'a>(
	keys: RowKeys,
	on_toggle: InspectorMessage,
	on_jump: impl Fn(bool) -> InspectorMessage + 'a,
) -> Element<'a, InspectorMessage> {
	let (glyph, color, label) = match (keys.animated, keys.on_key) {
		(_, true) => (Icon::KeyframeFilled, KEYFRAME_COLOR, "Remove Keyframe"),
		(true, false) => (Icon::Keyframe, KEYFRAME_COLOR, "Add Keyframe"),
		(false, false) => (Icon::Keyframe, TEXT_MUTED_COLOR, "Animate Property"),
	};

	let diamond = widgets::tip(
		button(button_body_center(icon(glyph, 12.0, color)))
			.padding(0)
			.width(18)
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press(on_toggle),
		label,
		tooltip::Position::Left,
	);

	let navigate = |forward: bool, exists: bool| -> Element<'a, InspectorMessage> {
		if !keys.animated {
			return Space::new().width(12).into();
		}
		let glyph = if forward { Icon::ChevronRight } else { Icon::ChevronLeft };
		let color = if exists {
			TEXT_SECONDARY_COLOR
		} else {
			Color {
				a: 0.3,
				..TEXT_MUTED_COLOR
			}
		};
		button(button_body_center(icon(glyph, 9.0, color)))
			.padding(0)
			.width(12)
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press_maybe(exists.then(|| on_jump(forward)))
			.into()
	};

	row![navigate(false, keys.previous), diamond, navigate(true, keys.next)]
		.spacing(0)
		.align_y(Alignment::Center)
		.into()
}

/// Empty gap as wide as a cluster (rows that cannot be keyed).
pub(crate) fn no_keys<'a>() -> Element<'a, InspectorMessage> {
	Space::new().width(KEY_CLUSTER_WIDTH).into()
}
