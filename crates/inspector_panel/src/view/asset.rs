//! A media asset's page: header, then its footage facts and how it is read.

use iced::time::Instant;
use iced::widget::{column, container, row, scrollable};
use iced::{Alignment, Element};
use nade_constants::icons::Icon;
use nade_constants::style::{
	ACCENT_COLOR, FONT_TINY, FONT_TITLE, SPACE_1, SPACE_3, SPACE_4, TEXT_MUTED_COLOR, TEXT_PRIMARY_COLOR,
};
use nade_constants::widgets::{self, ui_label};
use nade_domain::AssetType;

use crate::state::InspectorUi;
use crate::target::AssetTarget;
use crate::view::header::badge;
use crate::view::sections::footage::asset_rows;
use crate::view::sections::section;
use crate::{InspectorMessage, Section};

pub(crate) fn asset_view<'a>(
	target: AssetTarget<'a>,
	ui: &'a InspectorUi,
	now: Instant,
) -> Element<'a, InspectorMessage> {
	let asset = target.asset;
	let (glyph, kind) = match asset.kind() {
		AssetType::Video => (Icon::Video, "Video"),
		AssetType::Audio => (Icon::Audio, "Audio"),
		AssetType::ImageSequence => (Icon::ImageSequence, "Image Sequence"),
		_ => (Icon::Image, "Image"),
	};
	let header = row![
		badge(glyph, ACCENT_COLOR),
		column![
			container(ui_label(asset.name.as_str(), FONT_TITLE + 1.0).color(TEXT_PRIMARY_COLOR)).padding([2, 4]),
			container(ui_label(kind, FONT_TINY + 0.5).color(TEXT_MUTED_COLOR)).padding([0, 4]),
		]
		.spacing(SPACE_1),
	]
	.spacing(SPACE_3 + 2.0)
	.align_y(Alignment::Center);

	let footage = section(
		Section::Footage,
		glyph,
		"Footage",
		None,
		ui,
		now,
		asset_rows(
			asset,
			target.pass,
			target.fps,
			target.float,
			target.input_view_unavailable,
		),
	);

	scrollable(
		column![header, footage]
			.spacing(SPACE_4 + 2.0)
			.padding([SPACE_4, SPACE_4]),
	)
	.style(widgets::scrollable)
	.into()
}
