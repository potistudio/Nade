//! Debug-only helpers for UI work.
//!
//! `NADE_SCREENSHOT=out.png` saves the interface as a PNG and quits, without
//! opening a window — handy for PR screenshots. `NADE_SCREENSHOT_SCENE` stages
//! the UI first (also in a window, without `NADE_SCREENSHOT`), one step after
//! another. Then `NADE_SCREENSHOT_DELAY_MS` (default 2500) of the app's time
//! pass, so playback and notifications have moved on. An example of a scene:
//! `select=Title;workspace=graph;tool=t;time=1.5;loop=1;play=1;menu=2;tab=2:1;addtab=2`
//! (`tab=AREA:INDEX` clicks a header tab, `addtab=AREA` opens the new-tab menu).
//! Media can be staged too: `import=/path/clip.mp4;add=1;solid=1;export=/tmp/out.mp4` (`import=a.png|b.png`
//! imports files together, as when they are picked at once), and edits
//! run with `edit=split` (`undo`, `redo`, `duplicate`, `copy`, `cut`, `paste`, `delete`, `precompose`, `work-start`, `work-end`, `move-in`,
//! `move-out`, `trim-in`, `trim-out`, `ease`). Menus open with `menubar=edit` or
//! `context=640,400` (window coordinates). Import feedback stages with
//! `hover=/path/clip.mov` (files dragged over the window) and
//! `importing=/path/clip.mov` (a placeholder row that never finishes). `pass=2` opens the selected
//! multi-layer OpenEXR asset and selects its third pass, so `add=1` then places that pass.

use std::path::PathBuf;

use iced::time::Duration;

use crate::app::headless::Headless;
use crate::message::{AppPanelMessage, Message, ShellMessage};
use crate::workspace::Workspace;
use nade_viewer_panel::Tool;

/// A picture to take instead of opening a window.
#[derive(Debug)]
pub struct Capture {
	path: PathBuf,
	delay: Duration,
}

impl Capture {
	pub fn from_env() -> Option<Self> {
		let path = std::env::var_os("NADE_SCREENSHOT")?;
		let delay = std::env::var("NADE_SCREENSHOT_DELAY_MS")
			.ok()
			.and_then(|value| value.parse().ok())
			.unwrap_or(2500);
		Some(Self {
			path: PathBuf::from(path),
			delay: Duration::from_millis(delay),
		})
	}

	/// Runs the app without a window, stages the scene and saves the picture.
	/// Returns whether that worked.
	pub fn run(&self) -> bool {
		let mut headless = Headless::start(None);
		// 最初に描くとビューアのデバイスが決まり、以降のプレビューはウィンドウと同じく GPU で描かれる
		headless.draw();
		for message in scene_messages() {
			headless.send(message);
			headless.finish_export();
		}
		headless.advance(self.delay);

		let (size, pixels) = headless.draw();
		match image::save_buffer(
			&self.path,
			&pixels,
			size.width,
			size.height,
			image::ExtendedColorType::Rgba8,
		) {
			Ok(()) => {
				tracing::info!("devtools: saved screenshot to {}", self.path.display());
				true
			}
			Err(error) => {
				tracing::error!("devtools: failed to save screenshot: {error}");
				false
			}
		}
	}
}

/// Messages that stage the UI described by `NADE_SCREENSHOT_SCENE`.
pub fn scene_messages() -> Vec<Message> {
	use nade_panel_system::PanelSystemMessage;

	let Ok(scene) = std::env::var("NADE_SCREENSHOT_SCENE") else {
		return Vec::new();
	};

	scene
		.split(';')
		.filter_map(|step| step.split_once('='))
		.flat_map(|(key, value)| -> Vec<Message> {
			let value = value.trim();
			match key.trim() {
				// 名前は届いた時点のプロジェクトで引く（open= で開いたあとのレイヤーも選べる）
				"select" => vec![Message::DevSelect(value.to_string())],
				"workspace" => Workspace::ALL
					.into_iter()
					.find(|workspace| workspace.label().eq_ignore_ascii_case(value))
					.map(|workspace| Message::Shell(ShellMessage::SelectWorkspace(workspace)))
					.into_iter()
					.collect(),
				"tool" => Tool::from_key(value)
					.map(|tool| Message::Shell(ShellMessage::SelectTool(tool)))
					.into_iter()
					.collect(),
				"time" => value
					.parse()
					.ok()
					.map(|time| Message::Timeline(nade_timeline_panel::TimelineMessage::PlayheadChanged(time)))
					.into_iter()
					.collect(),
				"loop" => vec![Message::Transport(crate::message::TransportMessage::ToggleLoop)],
				"menu" => value
					.parse()
					.ok()
					.map(|area| Message::PanelSystem(PanelSystemMessage::ToggleEditorMenu(area)))
					.into_iter()
					.collect(),
				"menubar" => crate::shell::menu::MenuKind::BAR
					.into_iter()
					.find(|kind| kind.title().eq_ignore_ascii_case(value))
					.map(|kind| Message::Menu(crate::message::MenuMessage::ToggleBar(kind)))
					.into_iter()
					.collect(),
				"context" => value
					.split_once(',')
					.and_then(|(x, y)| {
						let point = iced::Point::new(x.trim().parse().ok()?, y.trim().parse().ok()?);
						Some(Message::Menu(crate::message::MenuMessage::OpenContext(point)))
					})
					.into_iter()
					.collect(),
				"addtab" => value
					.parse()
					.ok()
					.map(|area| Message::PanelSystem(PanelSystemMessage::ToggleAddTabMenu(area)))
					.into_iter()
					.collect(),
				// A click: press and release without moving.
				"tab" => value
					.split_once(':')
					.and_then(|(area, index)| Some((area.parse().ok()?, index.parse().ok()?)))
					.map(|(area, index)| {
						vec![
							Message::PanelSystem(PanelSystemMessage::TabPress(area, index)),
							Message::PanelSystem(PanelSystemMessage::TabDragEnd),
						]
					})
					.unwrap_or_default(),
				"play" => vec![Message::Transport(crate::message::TransportMessage::TogglePlay)],
				// `|` で区切った複数ファイルは、ファイルダイアログでの複数選択と同じくまとめて取り込む
				"import" => {
					let sources = nade_media::group_imports(value.split('|').map(PathBuf::from));
					let files = sources
						.into_iter()
						.map(|source| {
							let info = nade_media::probe_source(&source).map_err(|error| format!("{error:#}"));
							(source, info)
						})
						.collect();
					vec![Message::MediaImported(files)]
				}
				"add" => vec![Message::PanelSystem(PanelSystemMessage::AppMessage(
					AppPanelMessage::Assets(nade_asset_browser::AssetBrowserMessage::AddToTimeline),
				))],
				"solid" => vec![Message::Shell(ShellMessage::NewSolid)],
				"hover" => vec![Message::FileHovered(PathBuf::from(value))],
				"importing" => vec![Message::DevStageImport(PathBuf::from(value))],
				"pass" => value
					.parse()
					.map(|index| vec![Message::DevSelectPass(index)])
					.unwrap_or_default(),
				"export" => vec![Message::ExportTo(Some(PathBuf::from(value)))],
				"save" => vec![Message::SaveProjectTo(Some(PathBuf::from(value)))],
				"open" => vec![Message::ProjectChosen(Some(PathBuf::from(value)))],
				// インスペクターの連番のレート（comp でコンポのレート）
				"rate" => vec![Message::PanelSystem(PanelSystemMessage::AppMessage(
					AppPanelMessage::Inspector(nade_inspector_panel::InspectorMessage::SetFootageRate(
						value.parse().ok(),
					)),
				))],
				// インスペクターの素材のアルファの解釈（auto / straight / premultiplied / ignore）
				"alpha" => nade_core::color::AlphaMode::ALL
					.into_iter()
					.find(|mode| mode.label().eq_ignore_ascii_case(value))
					.map(|mode| {
						vec![Message::PanelSystem(PanelSystemMessage::AppMessage(
							AppPanelMessage::Inspector(nade_inspector_panel::InspectorMessage::SetFootageAlpha(mode)),
						))]
					})
					.unwrap_or_default(),
				// ファイルダイアログを開かずに、インスペクターの素材をこのファイルへ差し替える
				"replace" => vec![Message::DevReplace(PathBuf::from(value))],
				"edit" => {
					use crate::message::EditCommand;
					let command = match value {
						"undo" => EditCommand::Undo,
						"redo" => EditCommand::Redo,
						"split" => EditCommand::Split,
						"duplicate" => EditCommand::Duplicate,
						"copy" => EditCommand::Copy,
						"cut" => EditCommand::Cut,
						"paste" => EditCommand::Paste,
						"delete" => EditCommand::Delete,
						"precompose" => EditCommand::Precompose,
						"work-start" => EditCommand::WorkAreaStart,
						"work-end" => EditCommand::WorkAreaEnd,
						"move-in" => EditCommand::MoveInPoint,
						"move-out" => EditCommand::MoveOutPoint,
						"trim-in" => EditCommand::TrimInPoint,
						"trim-out" => EditCommand::TrimOutPoint,
						"ease" => EditCommand::EasyEase,
						_ => return Vec::new(),
					};
					vec![Message::Edit(command)]
				}
				_ => Vec::new(),
			}
		})
		.collect()
}
