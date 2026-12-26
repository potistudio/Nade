//! Footage section: source file facts and how the asset's footage is read
//! (its input color).

use iced::widget::{button, column, pick_list, row, tooltip};
use iced::{Alignment, Element, Length};
use nade_constants::icons::{Icon, icon};
use nade_constants::style::{
	FONT_TINY, FONT_UI, SPACE_1, TEXT_MUTED_COLOR, TEXT_PRIMARY_COLOR, TEXT_SECONDARY_COLOR, WARNING_COLOR,
};
use nade_constants::widgets::{self, button_body_center, mono_label, ui_label};
use nade_core::color::{AlphaMode, InputColor, InputColorSpace, ViewTransform};
use nade_domain::{Asset, AssetType, MediaKind, MediaSource};

use crate::InspectorMessage;
use crate::draggable_number::number_field;
use crate::target::{LayerTarget, PassChoice};
use crate::view::{ROW_HEIGHT, labelled};

pub(crate) fn fit_button<'a>() -> Element<'a, InspectorMessage> {
	widgets::tip(
		button(button_body_center(icon(Icon::Fit, 12.0, TEXT_SECONDARY_COLOR)))
			.padding(0)
			.width(24)
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press(InspectorMessage::FitToComposition),
		"Fit to Composition",
		tooltip::Position::Left,
	)
}

/// An entry of the footage "View" picker: a view transform, or none.
#[derive(Debug, Clone, Copy, PartialEq)]
struct InputViewChoice(Option<ViewTransform>);

impl std::fmt::Display for InputViewChoice {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self.0 {
			Some(transform) => f.write_str(transform.label()),
			None => f.write_str("None"),
		}
	}
}

/// An entry of the footage "Alpha" picker; Auto says what it means for
/// this footage (`auto`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct AlphaChoice {
	mode: AlphaMode,
	auto: AlphaMode,
}

impl std::fmt::Display for AlphaChoice {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self.mode {
			AlphaMode::Auto => write!(f, "Auto ({})", self.auto),
			mode => f.write_str(mode.label()),
		}
	}
}

/// Whether the footage at `path` decodes as float pixels (OpenEXR), which
/// decides what Auto alpha means.
fn decodes_as_float(path: &std::path::Path) -> bool {
	path.extension()
		.is_some_and(|extension| extension.eq_ignore_ascii_case("exr"))
}

/// Facts of a media layer's footage, then how its asset is read.
pub(crate) fn footage_rows<'a>(source: &'a MediaSource, layer: &LayerTarget<'a>) -> Element<'a, InspectorMessage> {
	let (instance, fps, passes) = (layer.instance, layer.fps, layer.exr_passes);
	let (color, view_unavailable) = (layer.input_color, layer.input_view_unavailable.clone());
	let (offline, frame_rate) = (layer.footage_offline, layer.frame_rate);
	let fact = |label: &'a str, value: String| -> Element<'a, InspectorMessage> {
		labelled(label, mono_label(value, FONT_UI).color(TEXT_PRIMARY_COLOR).into())
	};
	let file = match &source.sequence {
		Some(sequence) => sequence.pattern_name(),
		None => source
			.path
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default(),
	};

	let mut rows = column![file_row(file, offline)].spacing(SPACE_1);
	if !passes.is_empty() {
		// マルチレイヤー EXR のどのパスを映すか、置いたあとでも選び直せる
		let shown = source
			.exr_layer
			.as_ref()
			.or_else(|| nade_core::default_exr_pass(passes))
			.cloned()
			.map(PassChoice);
		let choices: Vec<PassChoice> = passes.iter().cloned().map(PassChoice).collect();
		let picker = pick_list(choices, shown, |choice: PassChoice| {
			InspectorMessage::SetExrLayer(choice.0)
		})
		.text_size(FONT_UI)
		.padding([2, 8])
		.width(Length::Fill)
		.style(widgets::pick_list)
		.menu_style(widgets::menu);
		rows = rows.push(labelled("Layer", picker.into()));
	} else if let Some(layer) = &source.exr_layer {
		rows = rows.push(fact("Layer", nade_core::exr_pass_label(layer)));
	}
	if source.kind != MediaKind::Audio {
		rows = rows.push(fact("Size", format!("{} × {}", source.info.width, source.info.height)));
		let data = source.exr_layer.as_deref().is_some_and(nade_core::is_data_pass);
		rows = rows.push(input_color_rows(
			color,
			decodes_as_float(&source.path),
			data.then_some("Data pass: read as Non-Color, without the view"),
			view_unavailable,
		));
	}
	if source.kind == MediaKind::ImageSequence {
		// 連番の再生レートは素材の設定（コンポのまま なら置いたコンポのレート）
		rows = rows.push(rate_row(frame_rate, source.info.fps));
	} else if let Some(rate) = source.info.fps.filter(|_| source.kind == MediaKind::Video) {
		rows = rows.push(fact("Rate", format!("{rate:.2} fps")));
	}
	if let Some(sequence) = &source.sequence {
		rows = rows.push(fact("Frames", sequence.frame_count().to_string()));
		let missing = sequence.missing_count();
		if missing > 0 {
			// 欠けたフレームは直前のフレームを表示している
			rows = rows.push(labelled(
				"Missing",
				mono_label(format!("{missing} (holding previous)"), FONT_UI)
					.color(WARNING_COLOR)
					.into(),
			));
		}
	}
	if let Some(duration) = source.info.duration.filter(|_| source.kind != MediaKind::Image) {
		rows = rows.push(fact("Length", nade_core::timecode::format(duration, fps)));
		rows = rows.push(fact("In", nade_core::timecode::format(instance.source_offset, fps)));
	}
	if source.has_audio() {
		rows = rows.push(fact("Audio", "Yes".to_string()));
	}
	rows.into()
}

/// Rates offered for an image sequence, besides the composition's.
const SEQUENCE_RATES: [f32; 11] = [12.0, 15.0, 23.976, 24.0, 25.0, 29.97, 30.0, 48.0, 50.0, 59.94, 60.0];

/// An entry of the image sequence "Rate" picker: a rate, or the
/// composition's (`shown`: the rate that is, when known).
#[derive(Debug, Clone, Copy, PartialEq)]
struct RateChoice {
	rate: Option<f32>,
	shown: Option<f32>,
}

impl std::fmt::Display for RateChoice {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let fps = |rate: f32| {
			// 23.976 や 29.97 は桁を残し、整数のレートは小数を付けない
			let text = format!("{rate:.3}");
			text.trim_end_matches('0').trim_end_matches('.').to_string()
		};
		match (self.rate, self.shown) {
			(Some(rate), _) => write!(f, "{} fps", fps(rate)),
			(None, Some(shown)) => write!(f, "Composition ({} fps)", fps(shown)),
			(None, None) => f.write_str("Composition"),
		}
	}
}

/// Rate an image sequence plays at: the asset's (After Effects' Assume
/// This Frame Rate), or the composition's. `shown` is the rate the layer
/// plays at, for the composition entry.
fn rate_row<'a>(rate: Option<f32>, shown: Option<f32>) -> Element<'a, InspectorMessage> {
	let choice = |rate| RateChoice { rate, shown };
	let mut choices: Vec<RateChoice> = std::iter::once(None)
		.chain(SEQUENCE_RATES.into_iter().map(Some))
		.map(choice)
		.collect();
	// プロジェクトに書かれた一覧に無いレートも選ばれたまま見せる
	if let Some(rate) = rate
		&& !SEQUENCE_RATES.iter().any(|known| (known - rate).abs() < 1e-3)
	{
		choices.push(choice(Some(rate)));
	}
	let selected = choices.iter().copied().find(|entry| match (entry.rate, rate) {
		(Some(entry), Some(rate)) => (entry - rate).abs() < 1e-3,
		(None, None) => true,
		_ => false,
	});
	labelled(
		"Rate",
		picker(pick_list(choices, selected, |choice: RateChoice| {
			InspectorMessage::SetFootageRate(choice.rate)
		}))
		.into(),
	)
}

/// The footage's file name with the Replace Footage button; a file missing
/// on disk is named in the warning color, with a note under it.
fn file_row<'a>(file: String, offline: bool) -> Element<'a, InspectorMessage> {
	let replace = widgets::tip(
		button(button_body_center(icon(Icon::Open, 12.0, TEXT_SECONDARY_COLOR)))
			.padding(0)
			.width(24)
			.height(ROW_HEIGHT)
			.style(widgets::button_ghost)
			.on_press(InspectorMessage::ReplaceFootage),
		"Replace Footage…",
		tooltip::Position::Left,
	);
	let name = ui_label(file, FONT_UI)
		.color(if offline { WARNING_COLOR } else { TEXT_PRIMARY_COLOR })
		.wrapping(iced::widget::text::Wrapping::None)
		.width(Length::Fill);
	let file = labelled(
		"File",
		row![name, replace].spacing(SPACE_1).align_y(Alignment::Center).into(),
	);
	if !offline {
		return file;
	}
	column![
		file,
		labelled(
			"",
			ui_label("Not found on disk", FONT_TINY + 1.0)
				.color(WARNING_COLOR)
				.width(Length::Fill)
				.into(),
		),
	]
	.spacing(SPACE_1)
	.into()
}

/// Facts of a media asset picked in the asset browser, then how it is read.
pub(crate) fn asset_rows<'a>(
	asset: &'a Asset,
	pass: Option<&'a str>,
	fps: f32,
	view_unavailable: Option<String>,
) -> Element<'a, InspectorMessage> {
	let fact = |label: &'a str, value: String| -> Element<'a, InspectorMessage> {
		labelled(label, mono_label(value, FONT_UI).color(TEXT_PRIMARY_COLOR).into())
	};
	let file = match (&asset.sequence, &asset.source_path) {
		(Some(sequence), _) => sequence.pattern_name(),
		(None, Some(path)) => path
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default(),
		(None, None) => String::new(),
	};
	let mut rows = column![file_row(file, asset.offline)].spacing(SPACE_1);
	if let Some(pass) = pass {
		rows = rows.push(fact("Layer", nade_core::exr_pass_label(pass)));
	} else if !asset.exr_passes.is_empty() {
		rows = rows.push(fact("Passes", asset.exr_passes.len().to_string()));
	}
	let info = asset.media_info.as_ref();
	if asset.kind() != AssetType::Audio {
		if let Some(info) = info {
			rows = rows.push(fact("Size", format!("{} × {}", info.width, info.height)));
		}
		// 選んだパスがデータならその旨を、パス全体ならデータのパスがあることを添える
		let note = match pass {
			Some(pass) if nade_core::is_data_pass(pass) => Some("Data pass: read as Non-Color, without the view"),
			Some(_) => None,
			None => asset
				.exr_passes
				.iter()
				.any(|pass| nade_core::is_data_pass(pass))
				.then_some("Data passes stay Non-Color"),
		};
		let float = asset.source_path.as_deref().is_some_and(decodes_as_float);
		rows = rows.push(input_color_rows(asset.color, float, note, view_unavailable));
	}
	if asset.kind() == AssetType::ImageSequence {
		rows = rows.push(rate_row(asset.frame_rate, None));
	} else if let Some(rate) = info
		.and_then(|info| info.fps)
		.filter(|_| asset.kind() == AssetType::Video)
	{
		rows = rows.push(fact("Rate", format!("{rate:.2} fps")));
	}
	if let Some(sequence) = &asset.sequence {
		rows = rows.push(fact("Frames", sequence.frame_count().to_string()));
		let missing = sequence.missing_count();
		if missing > 0 {
			rows = rows.push(labelled(
				"Missing",
				mono_label(format!("{missing} (holding previous)"), FONT_UI)
					.color(WARNING_COLOR)
					.into(),
			));
		}
	}
	if let Some(duration) = info
		.and_then(|info| info.duration)
		.filter(|_| asset.kind() != AssetType::Image)
	{
		rows = rows.push(fact("Length", nade_core::timecode::format(duration, fps)));
	}
	if info.is_some_and(|info| info.has_audio) && asset.kind() != AssetType::Audio {
		rows = rows.push(fact("Audio", "Yes".to_string()));
	}
	rows.into()
}

/// Color space, alpha and input view of an asset (every layer made from it
/// follows them), with `note` under the color space. `float`: the footage
/// decodes as float pixels.
fn input_color_rows<'a>(
	color: InputColor,
	float: bool,
	note: Option<&'static str>,
	view_unavailable: Option<String>,
) -> Element<'a, InspectorMessage> {
	let remark = |text: String, tint| -> Element<'a, InspectorMessage> {
		labelled(
			"",
			ui_label(text, FONT_TINY + 1.0).color(tint).width(Length::Fill).into(),
		)
	};
	let mut rows = column![labelled(
		"Color",
		picker(pick_list(
			InputColorSpace::ALL,
			Some(color.space),
			InspectorMessage::SetFootageColorSpace
		))
		.into(),
	)]
	.spacing(SPACE_1);
	if let Some(text) = note {
		// データのパスは設定によらず色として扱わない
		rows = rows.push(remark(text.to_string(), TEXT_MUTED_COLOR));
	}
	let auto = AlphaMode::auto_for(float);
	let alphas: Vec<AlphaChoice> = AlphaMode::ALL.map(|mode| AlphaChoice { mode, auto }).to_vec();
	rows = rows.push(labelled(
		"Alpha",
		picker(pick_list(
			alphas,
			Some(AlphaChoice {
				mode: color.alpha,
				auto,
			}),
			|choice: AlphaChoice| InspectorMessage::SetFootageAlpha(choice.mode),
		))
		.into(),
	));
	let views: Vec<InputViewChoice> = std::iter::once(InputViewChoice(None))
		.chain(
			ViewTransform::ALL
				.into_iter()
				.map(|transform| InputViewChoice(Some(transform))),
		)
		.collect();
	rows = rows.push(labelled(
		"View",
		picker(pick_list(
			views,
			Some(InputViewChoice(color.view.map(|view| view.transform))),
			|choice: InputViewChoice| InspectorMessage::SetFootageView(choice.0),
		))
		.into(),
	));
	if let Some(view) = color.view {
		if let Some(reason) = view_unavailable {
			rows = rows.push(remark(format!("{reason}. Coming in without it."), WARNING_COLOR));
		}
		let looks = view.transform.looks();
		if looks.len() > 1 {
			rows = rows.push(labelled(
				"Look",
				picker(pick_list(
					looks,
					Some(view.effective_look()),
					InspectorMessage::SetFootageLook,
				))
				.into(),
			));
		}
		rows = rows.push(labelled(
			"Exposure",
			number_field(view.exposure, InspectorMessage::SetFootageExposure)
				.default_value(0.0)
				.step(0.01)
				.precision(2)
				.into(),
		));
	}
	rows.into()
}

/// A footage pick list, styled as the inspector's.
fn picker<'a, T, L, V>(
	list: iced::widget::PickList<'a, T, L, V, InspectorMessage>,
) -> iced::widget::PickList<'a, T, L, V, InspectorMessage>
where
	T: ToString + PartialEq + Clone,
	L: std::borrow::Borrow<[T]> + 'a,
	V: std::borrow::Borrow<T> + 'a,
{
	list.text_size(FONT_UI)
		.padding([2, 8])
		.width(Length::Fill)
		.style(widgets::pick_list)
		.menu_style(widgets::menu)
}
