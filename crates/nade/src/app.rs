//! # Nade アプリケーション
//!
//! NadeのメインUIアプリケーション実装です。

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use iced::animation::Easing;
use iced::keyboard;
use iced::time::{Duration, Instant};
use iced::widget::{column, container, stack};
use iced::{Animation, Element, Length, Size, Subscription, Task};
use nade_asset_browser::{AssetBrowserMessage, AssetBrowserRequest, AssetBrowserState};
use nade_browser_panel::{ObjectId, ProjectPaneMessage, ProjectPaneState, ProjectPaneUpdate};
use nade_constants::icons::Icon;
use nade_curve_editor_panel::{CurveEditorMessage, CurveEditorState};
use nade_inspector_panel::{EditContext, InspectorMessage, apply_layer_edit};
use nade_panel_system::{PanelSystem, PanelSystemMessage};
use nade_timeline_panel::{
	DropPreview, TimelineClip, TimelineInteraction, TimelineMessage, TimelineModel, TimelineTrack,
};
use std::path::PathBuf;
use std::sync::Arc;

use nade_core::{AssetId, CompositionId, CoreEffect, FrameData, InstanceId, MediaInfo, Model, Msg, NodeId, update};
use nade_domain::{
	AssetType, Composition, Instance, InstanceContent, InstanceKey, MediaKind, MediaSource, Project, SolidSettings,
	TransformAnimation, TransformProperty,
};
use nade_renderer::Scene;
use nade_typography::{BoxMode, Caret, OverflowMode, SubtitleCue, cues_to_clips, cues_to_source_text_document};

use crate::history::{CoalesceKey, CoalesceKind, History};
use crate::inline_text::{InlineTextEdit, KeyInput, KeyOutcome, coalesce_kind, layout_document};
use crate::message::{
	AppPanelMessage, EditCommand, MenuMessage, Message, PreviewMessage, ShellMessage, TransportMessage, ViewerRequest,
};
use crate::panel_content::PanelContent;
use crate::panels;
use crate::services::export::ExportTask;
use crate::services::render_service::{RenderConnection, build_render_stream};
use crate::services::render_worker::{RenderJob, RenderWorker};
use crate::shell::menu::{self, Entry, MenuKind, OpenMenu};
use crate::shell::{self, toast::Toast};
use crate::theme::{SHELL_GUTTER, STATUS_BAR_HEIGHT, TITLE_BAR_HEIGHT, panel_area};
use crate::workspace::Workspace;
use nade_viewer_panel::{LayerBox, Tool, ViewerState};

// =============================================================================
// ウィンドウ・キーボードイベント
// =============================================================================

/// 再生中にシークしたあと、音声を立ち上げ直すまでの待ち時間。
/// 再生ヘッドのドラッグ中にイベントごとに ffmpeg を起動しないためのデバウンス。
const AUDIO_SEEK_SETTLE: Duration = Duration::from_millis(100);

/// 最後に見たカーソル位置（右クリックメニューの表示位置）。f32 2 つを詰めて持つ
static CURSOR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn store_cursor(position: iced::Point) {
	let bits = (u64::from(position.x.to_bits()) << 32) | u64::from(position.y.to_bits());
	CURSOR.store(bits, std::sync::atomic::Ordering::Relaxed);
}

/// アセットの行を押している間だけ、ポインタ移動をメッセージとして流す
/// （常に流すと移動のたびに update が走るため）
static TRACK_POINTER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn set_pointer_tracking(enabled: bool) {
	TRACK_POINTER.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

fn last_cursor() -> iced::Point {
	let bits = CURSOR.load(std::sync::atomic::Ordering::Relaxed);
	iced::Point::new(f32::from_bits((bits >> 32) as u32), f32::from_bits(bits as u32))
}

/// ウィンドウイベントをアプリのメッセージへ写像する（キャプチャ済みのキーは無視）
fn on_window_event(event: iced::Event, status: iced::event::Status, _id: iced::window::Id) -> Option<Message> {
	match event {
		iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
			store_cursor(position);
			TRACK_POINTER
				.load(std::sync::atomic::Ordering::Relaxed)
				.then_some(Message::PointerMoved(position))
		}
		// 右クリック: 押した対象を選択したうえでコンテキストメニューを開く
		iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Right)) => {
			Some(Message::Menu(MenuMessage::OpenContext(last_cursor())))
		}
		iced::Event::Window(iced::window::Event::Resized(size)) => Some(Message::WindowResized(size)),
		iced::Event::Window(iced::window::Event::FileDropped(path)) => Some(Message::FileDropped(path)),
		iced::Event::Window(iced::window::Event::FileHovered(path)) => Some(Message::FileHovered(path)),
		iced::Event::Window(iced::window::Event::FilesHoveredLeft) => Some(Message::FilesHoveredLeft),
		// 押下（キャプチャ済みを含む）でポインタ下のパネルへフォーカス
		iced::Event::Mouse(iced::mouse::Event::ButtonPressed(_)) => {
			Some(Message::PanelSystem(PanelSystemMessage::FocusPointer))
		}
		// パネル外での解放でもドラッグを終える（パネル内の解放はドラッグオーバーレイが処理する）
		iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
			Some(Message::PanelSystem(PanelSystemMessage::PointerReleased))
		}
		iced::Event::Mouse(iced::mouse::Event::ButtonReleased(_)) => Some(Message::PointerReleased),
		// Esc は、ドラッグ中のパネル操作を取り消せるよう処理済みでも通知する
		iced::Event::Keyboard(keyboard::Event::KeyPressed {
			key: keyboard::Key::Named(keyboard::key::Named::Escape),
			modifiers,
			..
		}) if !modifiers.command() && !modifiers.alt() && !modifiers.control() => {
			Some(Message::EscapePressed(status == iced::event::Status::Ignored))
		}
		// ショートカットかインライン編集の入力かは update で振り分ける
		iced::Event::Keyboard(keyboard::Event::KeyPressed {
			key, modifiers, text, ..
		}) if status == iced::event::Status::Ignored => Some(Message::KeyPressed(KeyInput {
			key,
			modifiers,
			text: text.map(|text| text.to_string()),
		})),
		// 他の入力欄（インスペクターなど）が受け取った IME はキャンバスに流さない
		iced::Event::InputMethod(event) if status == iced::event::Status::Ignored => Some(Message::InputMethod(event)),
		_ => None,
	}
}

/// What typing into an Inspector text widget does to inline canvas editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorTextFocus {
	/// The field replaces the canvas session (content editor, layer name).
	EndsInlineEdit,
	/// The field acts on the inline selection (span fill hex, font filter for the span's family):
	/// the session and its selection stay, only the canvas IME request pauses.
	SuspendsIme,
}

/// Inspector messages that come from typing into one of its text widgets.
fn inspector_text_focus(msg: &InspectorMessage) -> Option<InspectorTextFocus> {
	use nade_inspector_panel::TextEdit;
	match msg {
		// スクロールだけではエディタを使い始めたことにならない
		InspectorMessage::Text(TextEdit::EditorAction(iced::widget::text_editor::Action::Scroll { .. })) => None,
		InspectorMessage::Text(TextEdit::EditorAction(_)) | InspectorMessage::Rename(_) => {
			Some(InspectorTextFocus::EndsInlineEdit)
		}
		InspectorMessage::Text(TextEdit::SetFontSearch(_)) | InspectorMessage::HexEdited(_) => {
			Some(InspectorTextFocus::SuspendsIme)
		}
		_ => None,
	}
}

/// Whether an action of the Properties content editor ends a typing burst: caret moves and
/// selections start the next keystroke's own undo step, line breaks and pastes are steps of
/// their own (like inline `Enter` / `⌘V`).
fn editor_action_breaks_typing(action: &iced::widget::text_editor::Action) -> bool {
	use iced::widget::text_editor::{Action, Edit};
	matches!(
		action,
		Action::Move(_)
			| Action::Click(_)
			| Action::Drag(_)
			| Action::Select(_)
			| Action::SelectWord
			| Action::SelectLine
			| Action::SelectAll
			| Action::Edit(Edit::Enter | Edit::Paste(_))
	)
}

/// Whether text layer `layer` can stay in inline editing at `time`: not while playing, only
/// inside the layer's time span, and never once its Source Text is keyframed (the keys own the
/// text; it is edited in Properties then).
fn inline_text_editable(layer: &Instance, time: f32, is_playing: bool) -> bool {
	!is_playing
		&& layer.is_active_at(time)
		&& layer
			.content()
			.as_text_document()
			.is_some_and(|document| document.source_text.keys.is_empty())
}

/// After Effects / Premiere 風のショートカット
fn shortcut(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> Option<Message> {
	use keyboard::key::Named;

	if modifiers.command() {
		let keyboard::Key::Character(c) = key.as_ref() else {
			return None;
		};
		let edit = |command| Some(Message::Edit(command));
		return match (c.to_ascii_lowercase().as_str(), modifiers.shift()) {
			("z", false) => edit(EditCommand::Undo),
			("z", true) => edit(EditCommand::Redo),
			("k", false) | ("d", true) => edit(EditCommand::Split),
			("d", false) => edit(EditCommand::Duplicate),
			("c", false) => edit(EditCommand::Copy),
			("c", true) => edit(EditCommand::Precompose),
			("x", false) => edit(EditCommand::Cut),
			("v", false) => edit(EditCommand::Paste),
			("y", false) => Some(Message::Shell(ShellMessage::NewSolid)),
			("i", false) => Some(Message::Shell(ShellMessage::ImportMedia)),
			("m", false) | ("e", false) => Some(Message::Shell(ShellMessage::Export)),
			("s", false) => Some(Message::Shell(ShellMessage::SaveProject)),
			("s", true) => Some(Message::Shell(ShellMessage::SaveProjectAs)),
			("o", false) => Some(Message::Shell(ShellMessage::OpenProject)),
			_ => None,
		};
	}
	if modifiers.alt() && !modifiers.control() {
		return match key.as_ref() {
			keyboard::Key::Character("[") => Some(Message::Edit(EditCommand::TrimInPoint)),
			keyboard::Key::Character("]") => Some(Message::Edit(EditCommand::TrimOutPoint)),
			_ => None,
		};
	}
	if modifiers.control() {
		return None;
	}

	match key.as_ref() {
		keyboard::Key::Named(Named::Space) => Some(Message::Transport(TransportMessage::TogglePlay)),
		keyboard::Key::Named(Named::Home) => Some(Message::Transport(TransportMessage::GoToStart)),
		keyboard::Key::Named(Named::End) => Some(Message::Transport(TransportMessage::GoToEnd)),
		keyboard::Key::Named(Named::ArrowLeft) => Some(Message::Transport(TransportMessage::StepBackward)),
		keyboard::Key::Named(Named::ArrowRight) => Some(Message::Transport(TransportMessage::StepForward)),
		keyboard::Key::Named(Named::PageUp) => Some(Message::Transport(TransportMessage::StepBackward)),
		keyboard::Key::Named(Named::PageDown) => Some(Message::Transport(TransportMessage::StepForward)),
		keyboard::Key::Named(Named::F9) => Some(Message::Edit(EditCommand::EasyEase)),
		keyboard::Key::Character(c) if !modifiers.shift() => match c {
			"b" => Some(Message::Edit(EditCommand::WorkAreaStart)),
			"n" => Some(Message::Edit(EditCommand::WorkAreaEnd)),
			"[" => Some(Message::Edit(EditCommand::MoveInPoint)),
			"]" => Some(Message::Edit(EditCommand::MoveOutPoint)),
			"i" => Some(Message::Transport(TransportMessage::GoToLayerIn)),
			"o" => Some(Message::Transport(TransportMessage::GoToLayerOut)),
			"j" => Some(Message::Transport(TransportMessage::PreviousEditPoint)),
			"k" => Some(Message::Transport(TransportMessage::NextEditPoint)),
			_ => Tool::from_key(c).map(|tool| Message::Shell(ShellMessage::SelectTool(tool))),
		},
		keyboard::Key::Named(Named::Delete | Named::Backspace) => Some(Message::Edit(EditCommand::Delete)),
		keyboard::Key::Named(Named::Enter) if !modifiers.shift() => Some(Message::Shell(ShellMessage::Rename)),
		keyboard::Key::Character(c) => Tool::from_key(c).map(|tool| Message::Shell(ShellMessage::SelectTool(tool))),
		_ => None,
	}
}

fn pill_animation(index: usize) -> Animation<f32> {
	Animation::new(index as f32)
		.duration(Duration::from_millis(nade_constants::style::MOTION_STANDARD_MS))
		.easing(Easing::EaseOutCubic)
}

// =============================================================================
// アプリケーション状態
// =============================================================================

/// タイムラインパネル状態
struct TimelinePanelState {
	state: TimelineInteraction,
	model: TimelineModel,
}

impl Default for TimelinePanelState {
	fn default() -> Self {
		let mut model = TimelineModel::new();
		model.add_track(TimelineTrack::new("Video 1"));

		Self {
			state: TimelineInteraction::new(),
			model,
		}
	}
}

/// Pointer travel before a pressed asset row turns into a drag.
const ASSET_DRAG_THRESHOLD: f32 = 4.0;

/// A media asset row being pressed, and dragged once it moved far enough.
#[derive(Debug, Clone, Copy)]
struct AssetDrag {
	asset: AssetId,
	origin: iced::Point,
	position: iced::Point,
	active: bool,
}

/// Track a dropped asset goes to.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TrackPlacement {
	track: usize,
	/// Open a new track at `track` first (the slot there is taken).
	insert: bool,
}

/// Where a dragged asset would land on the timeline right now.
#[derive(Debug, Clone, Copy, PartialEq)]
struct AssetDrop {
	start: f32,
	duration: f32,
	placement: TrackPlacement,
}

/// Keys being dragged on the timeline, pinned when the drag starts.
struct KeyDragSession {
	clip_id: usize,
	origin: f32,
	/// Every key (transform, effect, text property, source text and animator) that sat on
	/// `origin` when the drag started.
	keys: Vec<InstanceKey>,
}

/// Moves every pinned key of a drag to `time`. Keys keep their value and are clamped between
/// their neighbours, so the pinned handles keep following the pointer for the whole drag.
fn move_pinned_keys(layer: &mut Instance, keys: &[InstanceKey], time: f32) {
	for key in keys {
		layer.move_key(*key, time);
	}
}

/// Main application state managing the UI, rendering, and project data
pub(super) struct NadeApp {
	/// Project data (assets, metadata, etc.)
	project: Project,

	/// Core preview / playback model
	current_model: Model,

	/// タイムラインパネル
	timeline: TimelinePanelState,

	/// アニメーションカーブエディター
	curve_editor: CurveEditorState,

	/// 開いているコンポジション。選択とは独立したアプリ全体の状態で、
	/// タイムライン・ビューア・書き出しなどコンポへの操作はすべてここを対象にする。
	active_composition: Option<CompositionId>,

	/// オブジェクトブラウザ
	project_pane: ProjectPaneState,

	/// アセットブラウザ
	asset_browser: AssetBrowserState,

	/// パネルシステム（レイアウト・リサイズ管理）
	panel_system: PanelSystem<PanelContent>,

	/// 常駐レンダリングワーカー
	render_worker: RenderWorker,
	/// レンダリング結果受信用チャンネル（Subscriptionで使用）
	render_rx: Arc<std::sync::Mutex<Receiver<FrameData>>>,
	/// レンダリングServiceのシャットダウン通知
	render_shutdown_tx: Option<Sender<()>>,
	/// レンダリングServiceのシャットダウン受信機（Serviceへ渡す）
	render_shutdown_rx: Arc<std::sync::Mutex<Receiver<()>>>,

	/// ワーカーが埋まっていて捨てたレンダリング要求があるか（完了時に描き直す）
	render_dirty: bool,
	/// 直近の再生ティック時刻（実時間で再生を進めるため）
	last_play_tick: Option<Instant>,
	/// タイムライン上でドラッグ中のキー
	key_drag: Option<KeyDragSession>,

	/// FPS計算用カウンタ
	frame_count: u32,
	/// FPS更新の基準時刻
	fps_update_time: Instant,
	/// 実測のレンダリングフレームレート
	render_fps: f32,

	/// ビューアの現在のツール
	tool: Tool,
	/// ツールパレットの選択ピル位置
	tool_pill: Animation<f32>,
	/// 現在のワークスペース
	workspace: Workspace,
	/// ループ再生
	loop_playback: bool,
	/// HUD 通知
	toast: Option<Toast>,
	/// 開いているメニュー（メニューバー or コンテキスト）
	menu: Option<OpenMenu>,
	/// 直近の update 時刻（アニメーション評価用）
	now: Instant,
	/// アプリ起動時刻（ステータスの呼吸アニメーション用）
	started: Instant,
	/// ウィンドウの内寸
	window_size: Size,
	/// ビューアの状態（表示設定とビューポート領域）
	viewer: ViewerState,
	/// プロパティパネルの UI 状態
	inspector_ui: nade_inspector_panel::InspectorUi,
	/// Undo / Redo 履歴
	history: History,
	/// コピーしたレイヤー（貼り付け時はクリップ群の先頭を再生ヘッドに合わせる）
	clipboard: Vec<Instance>,
	/// ビューア上でインライン編集中のテキストレイヤー
	inline_text_edit: Option<InlineTextEdit>,
	/// この update の変更を直前の履歴ステップにまとめる入力（連続した入力・カーニング・名前の編集）
	pending_coalesce: Option<CoalesceKey>,
	/// マウスボタン押下中（ドラッグ中は履歴を確定しない）
	pointer_down: bool,
	/// アセットブラウザからタイムラインへのドラッグ
	asset_drag: Option<AssetDrag>,
	/// 実行中の書き出し
	export: Option<ExportTask>,
	/// 再生中の音声
	audio: nade_audio::AudioPreview,
	/// 今回の再生で音声の開始を試みた時刻と再生位置
	audio_started: Option<(Instant, f32)>,
	/// 最後にシークした時刻。音声を立ち上げ直すまで映像をこの位置で止める。
	audio_seek_at: Option<Instant>,
	/// デバッグ用スクリーンショット（`NADE_SCREENSHOT`）
	#[cfg(debug_assertions)]
	capture: Option<crate::devtools::Capture>,
}

//==== Iced API ================================================================
impl NadeApp {
	pub(super) fn new() -> (Self, Task<Message>) {
		let (project, main_comp, assets_folder) = Self::create_sample_project();
		let mut project_pane = ProjectPaneState::default();
		project_pane.expanded_ids.insert(main_comp);
		project_pane.selected_id = Some(ObjectId::Composition(main_comp));

		let mut asset_browser = AssetBrowserState::default();
		asset_browser.expanded_ids.insert(assets_folder);

		let window_size = Size::new(nade_constants::WINDOW_WIDTH, nade_constants::WINDOW_HEIGHT);
		let panel_system = Self::create_panel_layout(Workspace::default(), window_size);
		let (render_tx, render_rx) = unbounded::<FrameData>();
		let (shutdown_tx, shutdown_rx) = bounded(1);
		let render_worker = RenderWorker::start(render_tx);

		let project_for_history = project.snapshot();
		let mut app = Self {
			project,
			current_model: Model::default(),
			timeline: TimelinePanelState::default(),
			curve_editor: CurveEditorState::default(),
			active_composition: None,
			project_pane,
			asset_browser,
			panel_system,
			render_worker,
			render_rx: Arc::new(std::sync::Mutex::new(render_rx)),
			render_shutdown_tx: Some(shutdown_tx),
			render_shutdown_rx: Arc::new(std::sync::Mutex::new(shutdown_rx)),
			render_dirty: false,
			last_play_tick: None,
			key_drag: None,
			frame_count: 0,
			fps_update_time: Instant::now(),
			render_fps: 0.0,
			tool: Tool::default(),
			tool_pill: pill_animation(Tool::default().index()),
			workspace: Workspace::default(),
			loop_playback: true,
			toast: None,
			menu: None,
			now: Instant::now(),
			started: Instant::now(),
			window_size,
			viewer: ViewerState::default(),
			inspector_ui: nade_inspector_panel::InspectorUi::default(),
			history: History::with_snapshot(project_for_history),
			clipboard: Vec::new(),
			inline_text_edit: None,
			pending_coalesce: None,
			pointer_down: false,
			asset_drag: None,
			export: None,
			audio: nade_audio::AudioPreview::new(),
			audio_started: None,
			audio_seek_at: None,
			#[cfg(debug_assertions)]
			capture: crate::devtools::Capture::from_env(),
		};

		app.open_composition(main_comp);

		// 初期フレームを描画
		app.apply_core_msg(Msg::SetTime(0.0));

		// 実際の内寸でパネルレイアウトを合わせる（透明タイトルバー分を含む）
		let initial_size = iced::window::latest()
			.and_then(iced::window::size)
			.map(Message::WindowResized);

		#[cfg(debug_assertions)]
		let initial_size = initial_size.chain(app.dev_scene());

		(app, initial_size)
	}

	/// `NADE_SCREENSHOT_SCENE` で指定された UI 状態を再現する
	#[cfg(debug_assertions)]
	fn dev_scene(&self) -> Task<Message> {
		let project = &self.project;
		let scene = crate::devtools::scene_messages(|name| {
			// コンポ名ならコンポを選択
			if let Some(composition) = project
				.compositions()
				.into_iter()
				.find(|id| project.composition(id).is_some_and(|comp| comp.name() == name))
			{
				return Some(AppPanelMessage::Project(ProjectPaneMessage::Select(
					ObjectId::Composition(composition),
				)));
			}
			project.compositions().into_iter().find_map(|composition| {
				let instance = project
					.composition(&composition)?
					.all_objects()
					.find(|instance| instance.name() == name)?
					.id();
				Some(AppPanelMessage::Project(ProjectPaneMessage::Select(
					ObjectId::Instance { composition, instance },
				)))
			})
		});
		Task::batch(scene.into_iter().map(Task::done))
	}

	fn create_sample_project() -> (Project, CompositionId, AssetId) {
		let mut project = Project::default();

		let assets = project.create_folder("Assets", None);
		project.create_asset_in(Some(assets), "Background", AssetType::Image);
		project.create_asset_in(Some(assets), "0001-0004", AssetType::Video);
		project.create_asset_in(Some(assets), "BGM", AssetType::Audio);

		let main = project.create_composition("Main Composition", 1920, 1080, 60.0);
		let scene = project.create_composition("Scene 1", 1280, 720, 30.0);

		let rectangle = project.create_solid("Rectangle", SolidSettings::new(320.0, 180.0, [0.29, 0.47, 0.96, 1.0]));
		let rectangle = project.solid_content(rectangle).unwrap_or_default();
		let node_rect = project.create_node();
		let node_title = project.create_node();
		let node_badge = project.create_node();
		if let Some(comp) = project.composition_mut(&main) {
			let rect = comp.add_instance_named(node_rect, "Rectangle");
			rect.transform.position = [-120.0, 40.0, 0.0];
			rect.set_content(rectangle);

			let title = comp.add_instance_named(node_title, "Title");
			title.transform.position = [0.0, -60.0, 0.0];
			title.transform.scale = [1.2, 1.2, 1.0];
			title.set_content(InstanceContent::text("Title"));

			let badge = comp.add_instance_named(node_badge, "Badge");
			badge.transform.position = [160.0, 80.0, 0.0];
			badge.transform.opacity = 0.85;
			badge.set_content(InstanceContent::text("Badge"));
		}
		Self::animate_sample(&mut project, main);

		let node_bg = project.create_node();
		if let Some(comp) = project.composition_mut(&scene) {
			comp.add_instance_named(node_bg, "Background");
		}

		(project, main, assets)
	}

	/// サンプルにモーショングラフィックスらしい動きを付ける
	/// （タイトルのスライドイン + フェード、バッジのポップ）
	fn animate_sample(project: &mut Project, composition: CompositionId) {
		let Some(comp) = project.composition_mut(&composition) else {
			return;
		};
		/// (レイヤー名, チャンネル, [(時刻, 値)])
		type SampleKeys = (&'static str, TransformProperty, &'static [(f32, f32)]);
		let keys: [SampleKeys; 6] = [
			("Title", TransformProperty::PositionY, &[(0.0, 40.0), (1.0, -60.0)]),
			("Title", TransformProperty::Opacity, &[(0.0, 0.0), (0.6, 1.0)]),
			("Badge", TransformProperty::ScaleX, &[(0.8, 0.4), (1.4, 1.0)]),
			("Badge", TransformProperty::ScaleY, &[(0.8, 0.4), (1.4, 1.0)]),
			("Badge", TransformProperty::Opacity, &[(0.8, 0.0), (1.1, 0.85)]),
			("Badge", TransformProperty::RotationZ, &[(0.8, -12.0), (1.6, 0.0)]),
		];
		let ids: Vec<(String, InstanceId)> = comp
			.all_objects()
			.map(|instance| (instance.name().to_string(), instance.id()))
			.collect();
		for (name, property, points) in keys {
			let Some(id) = ids.iter().find(|(candidate, _)| candidate == name).map(|(_, id)| *id) else {
				continue;
			};
			if let Some(instance) = comp.get_mut(id) {
				let curve = instance.animation.curve_mut(property);
				for &(time, value) in points {
					curve.add_key(time, value);
				}
			}
		}
	}

	/// ワークスペースのパネルレイアウトを構築
	fn create_panel_layout(workspace: Workspace, window_size: Size) -> PanelSystem<PanelContent> {
		let (layout, next_area_id) = workspace.layout();
		let mut system = PanelSystem::new().with_layout(layout).with_ids(next_area_id);
		system.update(PanelSystemMessage::<PanelContent, AppPanelMessage>::WindowResized(
			panel_area(window_size),
		));
		system
	}

	/// CoreロジックをUIスレッドで適用し、副作用のみを非同期実行する
	fn apply_core_msg(&mut self, msg: Msg) {
		let (next_model, effects) = update(self.current_model.clone(), msg);
		self.current_model = next_model;
		self.handle_effects(effects);
	}

	/// CoreEffectの実行（重い処理のみバックグラウンドへ）
	fn handle_effects(&mut self, effects: Vec<CoreEffect>) {
		for effect in effects {
			match effect {
				CoreEffect::RenderFrame { time, width, height } => {
					if !self.spawn_render(time, width, height) {
						log::trace!("Skipping frame render - render worker busy");
					}
				}
			}
		}
	}

	/// レンダリング要求をワーカーへ送る。キューが満杯なら `false` を返し、
	/// 現在のフレームが描き終わった時点で描き直す。
	fn spawn_render(&mut self, time: f32, _width: u32, _height: u32) -> bool {
		// IME の変換中の文字は、確定前の文書を書き換えずに一時的に差し込んで描く
		let composing = self.inline_preview_document();
		let swapped = composing.and_then(|(_, preview)| {
			let document = self.inline_text_document_mut()?;
			Some(std::mem::replace(document, preview))
		});
		let scene = self
			.active_composition
			.and_then(|id| self.project.composition(&id))
			.map(|comp| {
				let model = &self.timeline.model;
				Scene::from_composition(
					comp,
					time,
					self.viewer.settings.resolution.factor(),
					|track| {
						// タイムライン未作成のトラックは描画する
						track >= model.tracks.len() || model.is_track_rendered(track)
					},
					&self.project,
				)
			});
		if let Some(original) = swapped
			&& let Some(document) = self.inline_text_document_mut()
		{
			*document = original;
		}
		let Some(scene) = scene else {
			return true;
		};

		let submitted = self.render_worker.try_submit(RenderJob { scene });
		self.render_dirty = !submitted;
		submitted
	}

	/// バックグラウンドレンダリング完了を処理する
	fn handle_render_completed(&mut self, frame: FrameData) {
		self.apply_core_msg(Msg::FrameRendered(frame));
		if self.render_dirty && !self.current_model.preview.is_playing {
			self.request_preview_refresh();
		}

		self.frame_count += 1;
		let now = Instant::now();
		let elapsed = now.duration_since(self.fps_update_time).as_secs_f32();
		if elapsed >= 0.5 {
			self.render_fps = self.frame_count as f32 / elapsed;
			self.frame_count = 0;
			self.fps_update_time = now;
		}
	}

	pub(super) fn update(&mut self, message: Message) -> Task<Message> {
		crate::platform::sync_scroll_phase(&mut self.timeline.state);
		match &message {
			// 左ボタン解放はパネルドラッグ終了メッセージで届くため、ここでも共通の解放処置を行う
			Message::PanelSystem(PanelSystemMessage::FocusPointer) => self.pointer_down = true,
			Message::PointerReleased | Message::PanelSystem(PanelSystemMessage::PointerReleased) => {
				self.pointer_down = false;
				self.key_drag = None;
				self.finish_asset_drag();
			}
			_ => {}
		}
		let records_history = !matches!(
			message,
			Message::Tick | Message::RenderCompleted(_) | Message::Edit(EditCommand::Undo | EditCommand::Redo)
		);
		#[cfg(target_os = "macos")]
		let sync_menu = !matches!(message, Message::Tick | Message::RenderCompleted(_));
		let task = self.update_inner(message);
		// 編集中のレイヤーが消えた・選択が外れたらインライン編集を終える
		self.sync_inline_text_edit();
		// 名前の編集中に別パネルへ移ったら、Finder と同じく入力中の名前で確定する
		let task = if self.asset_browser.rename.is_some()
			&& !matches!(self.panel_system.focused_content(), Some(PanelContent::Assets))
		{
			let commit = self.asset_browser.commit_rename(&self.project);
			Task::batch([task, self.run_asset_requests(commit)])
		} else {
			task
		};
		self.sync_audio();
		// 選択変更・取り消し・他パネルでの編集を本文エディタへ反映（入力中のカーソルは保つ）
		self.sync_inspector_text_editor();
		// レイヤーごとの下書き（プリセットの選択・HEX 入力）は選択が変わったら捨てる
		self.inspector_ui.on_selection_changed(self.selected_instance());
		// システムメニューバーは起動完了後（最初の更新）に設置し、以降は有効状態だけ追従
		#[cfg(target_os = "macos")]
		if sync_menu || !shell::native_menu::is_installed() {
			shell::native_menu::sync(|kind| self.menu_entries(kind));
		}
		// ドラッグ中の連続した変更は、ボタンを離した時点で 1 ステップにまとめる
		let coalesce = self.pending_coalesce.take();
		if records_history && !self.pointer_down {
			// 連続した文字入力・カーニング・名前の編集は 1 ステップにまとめる
			match coalesce {
				Some(key) => self.history.checkpoint_coalesced(&self.project, key, self.now),
				None => self.history.checkpoint(&self.project),
			};
		}
		crate::platform::sync_scroll_phase(&mut self.timeline.state);
		task
	}

	fn update_inner(&mut self, message: Message) -> Task<Message> {
		self.now = Instant::now();

		match message {
			Message::RenderCompleted(frame) => {
				self.handle_render_completed(frame);
				Task::none()
			}

			Message::Transport(transport) => {
				self.apply_transport(transport);
				Task::none()
			}

			Message::Shell(shell_message) => self.apply_shell_message(shell_message),

			Message::Edit(command) => {
				self.apply_edit(command);
				Task::none()
			}

			Message::PointerReleased => Task::none(),

			Message::EscapePressed(unhandled) => {
				if self.panel_system.is_move_dragging() {
					self.panel_system
						.update(PanelSystemMessage::<_, AppPanelMessage>::CancelDrag);
					Task::none()
				} else if self.asset_drag.is_some_and(|drag| drag.active) {
					self.cancel_asset_drag();
					Task::none()
				} else if self.menu.is_some() {
					// 開いているメニューを先に閉じる（インライン編集はそのまま）
					self.menu = None;
					Task::none()
				} else if unhandled && let Some(edit) = &self.inline_text_edit {
					// 変換中の Esc は IME が取り消しに使う。数値欄などが使った Esc では編集を終えない
					if edit.preedit.is_empty() {
						self.end_inline_text_edit();
					}
					Task::none()
				} else if self.asset_browser.rename.is_some() {
					// 編集欄は Esc で自分のフォーカスを外して処理済みにするため、未処理かどうかは問わない
					self.apply_assets_message(AssetBrowserMessage::CancelRename)
				} else if unhandled
					&& self.menu.is_none()
					&& self.export.is_none()
					&& matches!(self.panel_system.focused_content(), Some(PanelContent::Assets))
				{
					// メニューや書き出しが無ければ、フォーカス中のアセットブラウザの選択を外す
					self.apply_assets_message(AssetBrowserMessage::ClearSelection)
				} else if unhandled {
					self.update_inner(Message::Shell(ShellMessage::CancelExport))
				} else {
					Task::none()
				}
			}

			Message::WindowResized(size) => {
				self.window_size = size;
				self.panel_system
					.update(PanelSystemMessage::<PanelContent, AppPanelMessage>::WindowResized(
						panel_area(size),
					));
				Task::none()
			}

			Message::Tick => {
				self.timeline.state.tick_scroll_spring(self.now);
				if self.current_model.preview.is_playing {
					// タイマーの遅れに左右されないよう実時間で進める（大きな停止は 1/10 秒まで）
					let wall = self
						.last_play_tick
						.map_or(1.0 / 60.0, |last| self.now.duration_since(last).as_secs_f32())
						.min(0.1);
					self.last_play_tick = Some(self.now);
					// 音声があれば音声の再生位置に映像を合わせる
					let delta = match self.audio_clock() {
						Some(clock) => (clock - self.current_model.preview.time).max(0.0),
						None => wall,
					};
					if delta > 0.0 {
						self.apply_core_msg(Msg::Advance(delta));
					}
					self.wrap_playback();
				} else {
					self.last_play_tick = None;
				}
				self.poll_export();
				if self.toast.as_ref().is_some_and(|toast| !toast.is_active(self.now)) {
					self.toast = None;
				}
				#[cfg(debug_assertions)]
				if let Some(task) = self.capture.as_mut().and_then(|capture| capture.poll(self.now)) {
					return task;
				}
				if self.panel_system.is_animating() {
					self.panel_system
						.update(PanelSystemMessage::<PanelContent, AppPanelMessage>::AnimTick);
				}
				Task::none()
			}

			Message::Timeline(msg) => {
				self.apply_timeline_message(msg);
				Task::none()
			}

			Message::PanelSystem(msg) => {
				let mut task = Task::none();
				match &msg {
					PanelSystemMessage::AppMessage(AppPanelMessage::Timeline(message)) => {
						self.apply_timeline_message(message.clone());
					}
					PanelSystemMessage::AppMessage(AppPanelMessage::CurveEditor(message)) => {
						self.apply_curve_editor_message(message.clone());
					}
					PanelSystemMessage::AppMessage(AppPanelMessage::Project(project_msg)) => {
						self.apply_project_message(project_msg.clone());
					}
					PanelSystemMessage::AppMessage(AppPanelMessage::Assets(assets_msg)) => {
						task = self.apply_assets_message(assets_msg.clone());
					}
					PanelSystemMessage::AppMessage(AppPanelMessage::Inspector(inspector_msg)) => {
						self.apply_inspector_message(inspector_msg.clone());
					}
					PanelSystemMessage::AppMessage(AppPanelMessage::Preview(preview_msg)) => {
						self.apply_preview_message(preview_msg.clone());
					}
					_ => {}
				}
				self.panel_system.update(msg);
				task
			}

			#[cfg(debug_assertions)]
			Message::DevStageImport(path) => {
				self.asset_browser.begin_import(&self.project, &path, self.now);
				Task::none()
			}

			#[cfg(debug_assertions)]
			Message::DevScreenshot(screenshot) => {
				if let Some(capture) = &self.capture {
					capture.save(&screenshot);
				}
				self.update(Message::CloseRequested(iced::window::Id::unique()))
			}

			Message::ProjectChosen(path) => {
				if let Some(path) = path {
					self.open_project(path);
				}
				Task::none()
			}

			Message::SaveProjectTo(path) => {
				if let Some(path) = path {
					let path = if path.extension().is_none() {
						path.with_extension("nade")
					} else {
						path
					};
					match self.project.save_as(&path) {
						Ok(()) => self.show_toast(Icon::Save, format!("Saved “{}”", self.project.name())),
						Err(error) => {
							log::error!("Save failed: {error}");
							self.show_toast(Icon::Close, "Save failed — see log");
						}
					}
				}
				Task::none()
			}

			Message::ExportTo(path) => {
				if let Some(path) = path {
					self.start_export(path);
				}
				Task::none()
			}

			Message::MediaImported(files) => {
				for (path, info) in files {
					let parent = self.asset_browser.import_parent(&self.project);
					self.import_media_path(path, info, parent);
				}
				Task::none()
			}

			Message::MediaPicked(paths) => {
				let tasks: Vec<_> = paths.into_iter().map(|path| self.start_import(path)).collect();
				Task::batch(tasks)
			}

			Message::SrtPicked { as_clips, path } => {
				if let Some(path) = path {
					self.import_subtitles(path, as_clips);
				}
				Task::none()
			}

			Message::MediaProbed(ticket, path, info) => {
				// 別のプロジェクトを開いた後に届いた結果は捨てる
				if let Some(pending) = self.asset_browser.finish_import(ticket) {
					self.import_media_path(path, info, pending.parent);
				}
				Task::none()
			}

			Message::FileHovered(path) => {
				// .nade や未対応の形式は取り込まないので強調しない
				if AssetType::from_path(&path).is_some() {
					self.asset_browser.drop_hover = true;
				}
				Task::none()
			}

			Message::FilesHoveredLeft => {
				self.asset_browser.drop_hover = false;
				Task::none()
			}

			Message::PointerMoved(position) => {
				if let Some(drag) = &mut self.asset_drag {
					drag.position = position;
					// 少し動かすまではクリック（選択）として扱う
					if !drag.active && drag.origin.distance(position) > ASSET_DRAG_THRESHOLD {
						drag.active = true;
					}
				}
				Task::none()
			}

			Message::Menu(message) => self.apply_menu_message(message),

			Message::KeyPressed(input) => self.handle_key_press(input),

			Message::InputMethod(event) => {
				self.handle_input_method(&event);
				Task::none()
			}

			Message::InlineTextPaste(text) => {
				if let Some(text) = text
					&& self
						.with_inline_text(|edit, document| edit.insert(document, &text))
						.unwrap_or(false)
				{
					self.request_preview_refresh();
				}
				Task::none()
			}

			Message::FileDropped(path) => {
				self.asset_browser.drop_hover = false;
				if path
					.extension()
					.is_some_and(|extension| extension.eq_ignore_ascii_case("nade"))
				{
					self.open_project(path);
					return Task::none();
				}
				self.start_import(path)
			}

			Message::CloseRequested(_id) => {
				if let Some(export) = self.export.take() {
					export.cancel();
				}
				if let Some(tx) = self.render_shutdown_tx.take()
					&& let Err(e) = tx.send(())
				{
					log::error!("App: Failed to send render shutdown: {:?}", e);
				}
				iced::exit()
			}
		}
	}

	// -------------------------------------------------------------------------
	// シェル・トランスポート
	// -------------------------------------------------------------------------

	fn apply_shell_message(&mut self, message: ShellMessage) -> Task<Message> {
		match message {
			ShellMessage::SelectTool(tool) => {
				self.tool = tool;
				self.tool_pill.go_mut(tool.index() as f32, self.now);
				Task::none()
			}
			ShellMessage::SelectWorkspace(workspace) => {
				if workspace != self.workspace {
					self.workspace = workspace;
					self.panel_system = Self::create_panel_layout(workspace, self.window_size);
				}
				Task::none()
			}
			ShellMessage::NewComposition => {
				self.create_composition();
				if let Some(name) = self.active_composition_name() {
					self.show_toast(Icon::Comp, format!("Created “{name}”"));
				}
				Task::none()
			}
			ShellMessage::NewTextLayer => {
				self.add_object_under_selection();
				Task::none()
			}
			ShellMessage::NewSolid => {
				self.add_solid_layer();
				Task::none()
			}
			ShellMessage::ImportMedia => Self::pick_media_file(),
			ShellMessage::ImportSubtitles => Self::pick_subtitle_file(false),
			ShellMessage::ImportSubtitlesAsClips => Self::pick_subtitle_file(true),
			ShellMessage::OpenProject => Task::perform(
				async {
					rfd::AsyncFileDialog::new()
						.set_title("Open Project")
						.add_filter("Nade Project", &["nade"])
						.pick_file()
						.await
						.map(|handle| handle.path().to_path_buf())
				},
				Message::ProjectChosen,
			),
			ShellMessage::SaveProject if self.project.path().is_some() => {
				match self.project.save() {
					Ok(()) => self.show_toast(Icon::Save, format!("Saved “{}”", self.project.name())),
					Err(error) => {
						log::error!("Save failed: {error}");
						self.show_toast(Icon::Close, "Save failed — see log");
					}
				}
				Task::none()
			}
			ShellMessage::SaveProject | ShellMessage::SaveProjectAs => {
				let name = self.project.name().to_string();
				Task::perform(
					async move {
						rfd::AsyncFileDialog::new()
							.set_title("Save Project")
							.set_file_name(format!("{name}.nade"))
							.add_filter("Nade Project", &["nade"])
							.save_file()
							.await
							.map(|handle| handle.path().to_path_buf())
					},
					Message::SaveProjectTo,
				)
			}
			ShellMessage::Export => {
				if self.export.is_some() {
					self.show_toast(Icon::Export, "An export is already running");
					return Task::none();
				}
				let Some(name) = self.active_composition_name() else {
					self.show_toast(Icon::Close, "Open a composition to export");
					return Task::none();
				};
				Task::perform(
					async move {
						rfd::AsyncFileDialog::new()
							.set_title("Export Composition")
							.set_file_name(format!("{name}.mp4"))
							.add_filter("MPEG-4 Movie", &["mp4"])
							.add_filter("QuickTime Movie", &["mov"])
							.save_file()
							.await
							.map(|handle| handle.path().to_path_buf())
					},
					Message::ExportTo,
				)
			}
			ShellMessage::CancelExport => {
				// Esc はまず開いているメニューを閉じる
				if self.menu.take().is_some() {
					return Task::none();
				}
				if let Some(export) = &self.export {
					export.cancel();
				}
				Task::none()
			}
			ShellMessage::DragWindow => iced::window::latest().and_then(iced::window::drag),
			ShellMessage::ToggleMaximize => iced::window::latest().and_then(iced::window::toggle_maximize),
			ShellMessage::Rename => {
				if matches!(self.panel_system.focused_content(), Some(PanelContent::Assets)) {
					self.apply_assets_message(AssetBrowserMessage::StartRename)
				} else {
					Task::none()
				}
			}
		}
	}

	fn apply_transport(&mut self, transport: TransportMessage) {
		let fps = self.composition_fps();
		let duration = self.composition_duration();
		let time = self.current_model.preview.time;
		let last_frame = nade_core::timecode::frame_at(duration, fps).saturating_sub(1);

		match transport {
			TransportMessage::TogglePlay => {
				// 再生を始めたらインライン編集は終える（再生中のテキストは編集できない）
				if !self.current_model.preview.is_playing {
					self.end_inline_text_edit();
				}
				// ワークエリアの外や終端で再生したらワークエリアの先頭から
				let [start, end] = self.work_area();
				let last = nade_core::timecode::frame_at(end, fps).saturating_sub(1);
				let outside = time < start - 1e-4 || nade_core::timecode::frame_at(time, fps) >= last;
				if !self.current_model.preview.is_playing && outside {
					self.apply_core_msg(Msg::SetTime(start));
				}
				self.apply_core_msg(Msg::TogglePlay);
				self.last_play_tick = self.current_model.preview.is_playing.then_some(self.now);
				log::debug!("Toggling play/pause: {}", self.current_model.preview.is_playing);
			}
			TransportMessage::GoToStart => self.seek_to(0.0),
			TransportMessage::GoToEnd => {
				self.seek_to(nade_core::timecode::time_of_frame(last_frame, fps));
			}
			TransportMessage::StepBackward | TransportMessage::StepForward => {
				let frame = nade_core::timecode::frame_at(time, fps);
				let target = if matches!(transport, TransportMessage::StepForward) {
					(frame + 1).min(last_frame)
				} else {
					frame.saturating_sub(1)
				};
				self.seek_to(nade_core::timecode::time_of_frame(target, fps));
			}
			TransportMessage::ToggleLoop => {
				self.loop_playback = !self.loop_playback;
				let label = if self.loop_playback {
					"Loop playback on"
				} else {
					"Loop playback off"
				};
				self.show_toast(Icon::Loop, label);
			}
			TransportMessage::GoToLayerIn | TransportMessage::GoToLayerOut => {
				let Some(layer) = self.focused_layer() else {
					return;
				};
				let target = if matches!(transport, TransportMessage::GoToLayerIn) {
					layer.start_time()
				} else {
					// アウトポイントはレイヤー最後のフレーム
					(layer.end_time() - 1.0 / fps.max(1.0)).max(layer.start_time())
				};
				self.seek_to(target.clamp(0.0, duration));
			}
			TransportMessage::PreviousEditPoint | TransportMessage::NextEditPoint => {
				let points = self.edit_points();
				let target = if matches!(transport, TransportMessage::NextEditPoint) {
					points.into_iter().filter(|point| *point > time + 1e-4).reduce(f32::min)
				} else {
					points.into_iter().filter(|point| *point < time - 1e-4).reduce(f32::max)
				};
				if let Some(target) = target {
					let frame = nade_core::timecode::frame_at(target.clamp(0.0, duration), fps).min(last_frame);
					self.seek_to(nade_core::timecode::time_of_frame(frame, fps));
				}
			}
		}
	}

	/// The layer I / O and F9 act on: the first selected layer of the shown comp.
	fn focused_layer(&self) -> Option<&nade_domain::Instance> {
		let composition = self.active_composition?;
		let (_, instance) = self
			.selected_instances()
			.into_iter()
			.find(|(comp, _)| *comp == composition)?;
		self.project.composition(&composition)?.get(instance)
	}

	/// J / K stops: comp and work area bounds, layer in / out points of shown
	/// tracks and every keyframe.
	fn edit_points(&self) -> Vec<f32> {
		let Some(comp) = self.active_composition.and_then(|id| self.project.composition(&id)) else {
			return Vec::new();
		};
		let model = &self.timeline.model;
		let mut points = vec![0.0, comp.duration()];
		points.extend(comp.work_area());
		for layer in comp
			.all_objects()
			.filter(|layer| layer.track_index() >= model.tracks.len() || model.is_track_rendered(layer.track_index()))
		{
			points.extend([layer.start_time(), layer.end_time()]);
			points.extend(layer.key_times());
		}
		points
	}

	/// 再生がワークエリアの終端を越えたらループ or 停止
	fn wrap_playback(&mut self) {
		let [start, end] = self.work_area();
		let time = self.current_model.preview.time;
		if time < end {
			return;
		}
		if self.loop_playback {
			let length = (end - start).max(f32::EPSILON);
			self.apply_core_msg(Msg::SetTime(start + (time - start) % length));
		} else {
			self.apply_core_msg(Msg::TogglePlay);
			let fps = self.composition_fps();
			let last_frame = nade_core::timecode::frame_at(end, fps).saturating_sub(1);
			self.apply_core_msg(Msg::SetTime(nade_core::timecode::time_of_frame(last_frame, fps)));
		}
	}

	/// プロジェクトを読み込み、UI 状態を作り直す
	fn open_project(&mut self, path: PathBuf) {
		let project = match Project::open(&path) {
			Ok(project) => project,
			Err(error) => {
				log::error!("Failed to open {}: {error}", path.display());
				self.show_toast(Icon::Close, "Couldn’t open the project");
				return;
			}
		};
		if self.current_model.preview.is_playing {
			self.apply_core_msg(Msg::TogglePlay);
		}
		self.project = project;
		self.history.reset(&self.project);
		self.clipboard.clear();
		self.active_composition = None;
		self.project_pane = ProjectPaneState::default();
		self.asset_browser = AssetBrowserState::default();
		for folder in self.project.root_assets() {
			self.asset_browser.expanded_ids.insert(folder);
		}
		self.timeline.state.clear_selection();
		self.timeline.model.tracks.clear();
		self.current_model.preview.time = 0.0;

		match self.project.compositions().into_iter().min() {
			Some(composition) => {
				self.project_pane.expanded_ids.insert(composition);
				self.select_object(ObjectId::Composition(composition));
			}
			None => self.request_preview_refresh(),
		}
		self.show_toast(Icon::Open, format!("Opened “{}”", self.project.name()));
	}

	fn start_export(&mut self, path: PathBuf) {
		let Some(composition) = self
			.active_composition
			.and_then(|id| self.project.composition(&id))
			.cloned()
		else {
			return;
		};
		let track_rendered = (0..self.timeline.model.tracks.len())
			.map(|track| self.timeline.model.is_track_rendered(track))
			.collect();
		log::info!("Exporting “{}” to {}", composition.name(), path.display());
		// ネストしたコンポも描けるよう、全コンポのコピーを渡す
		let library = self
			.project
			.compositions()
			.iter()
			.filter_map(|id| self.project.composition(id).cloned())
			.collect();
		self.export = Some(ExportTask::start(composition, library, track_rendered, path));
		self.show_toast(Icon::Export, "Export started  ·  Esc to cancel");
	}

	/// 書き出しの完了を確認して通知する
	fn poll_export(&mut self) {
		let Some(result) = self.export.as_ref().and_then(ExportTask::take_result) else {
			return;
		};
		let Some(export) = self.export.take() else {
			return;
		};
		let name = export
			.path()
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default();
		match result {
			Ok(()) => {
				log::info!("Exported {}", export.path().display());
				self.show_toast(Icon::Check, format!("Exported “{name}”"));
			}
			Err(_) if export.is_cancelled() => self.show_toast(Icon::Close, "Export cancelled"),
			Err(error) => {
				log::error!("Export failed: {error}");
				self.show_toast(Icon::Close, "Export failed — see log");
			}
		}
	}

	/// 再生ヘッドを移動する。再生中なら音声を止め、少し待ってから新しい位置で鳴らし直す。
	fn seek_to(&mut self, time: f32) {
		self.apply_core_msg(Msg::SetTime(time));
		if self.current_model.preview.is_playing && self.audio.is_playing() {
			self.audio.stop();
			self.audio_started = None;
			self.audio_seek_at = Some(self.now);
		} else {
			self.audio_seek_at = None;
		}
	}

	/// 音声の再生位置。起動待ち（0.5 秒まで）とシーク直後は再生ヘッドを止めておく。
	fn audio_clock(&self) -> Option<f32> {
		if self.audio_seek_at.is_some() {
			return Some(self.current_model.preview.time);
		}
		if !self.audio.is_playing() || self.audio.has_ended() {
			return None;
		}
		match self.audio.clock() {
			Some(clock) => Some(clock),
			None if self
				.audio_started
				.is_some_and(|(started, _)| self.now.duration_since(started).as_secs_f32() < 0.5) =>
			{
				Some(self.current_model.preview.time)
			}
			None => None,
		}
	}

	/// 再生状態に合わせて音声を開始・停止し、シークされたら鳴らし直す
	fn sync_audio(&mut self) {
		if !self.current_model.preview.is_playing {
			if self.audio.is_playing() {
				self.audio.stop();
			}
			self.audio_started = None;
			self.audio_seek_at = None;
			return;
		}
		// ドラッグ中の連続シークをまとめ、最後の位置で一度だけ鳴らし直す
		if self
			.audio_seek_at
			.is_some_and(|seeked| self.now.duration_since(seeked) < AUDIO_SEEK_SETTLE)
		{
			return;
		}
		self.audio_seek_at = None;
		let time = self.current_model.preview.time;
		if let Some((started, from)) = self.audio_started {
			// 音声が鳴っていればその位置、まだサンプルが無ければ開始からの経過時間と比べる
			let elapsed = from + self.now.duration_since(started).as_secs_f32();
			let clock = self.audio.clock();
			let waiting = !self.audio.has_ended() && self.audio.is_playing() && clock.is_none();
			if waiting || (clock.unwrap_or(elapsed) - time).abs() <= 0.3 {
				return;
			}
		}
		let Some(comp) = self.active_composition.and_then(|id| self.project.composition(&id)) else {
			return;
		};
		let model = &self.timeline.model;
		let clips = nade_renderer::export_settings(
			comp,
			std::path::Path::new(""),
			[0.0, comp.duration()],
			|track| track >= model.tracks.len() || model.is_track_rendered(track),
			&self.project,
		)
		.audio;
		let until = comp.work_area()[1];
		self.audio_started = Some((self.now, time));
		self.audio.play(&clips, time, until);
	}

	fn composition_fps(&self) -> f32 {
		self.active_composition
			.and_then(|id| self.project.composition(&id))
			.map_or(30.0, |comp| comp.fps())
	}

	/// Work area of the shown composition (whole timeline without one).
	fn work_area(&self) -> [f32; 2] {
		self.active_composition
			.and_then(|id| self.project.composition(&id))
			.map_or([0.0, self.composition_duration()], |comp| comp.work_area())
	}

	fn composition_duration(&self) -> f32 {
		self.active_composition
			.and_then(|id| self.project.composition(&id))
			.map_or(10.0, |comp| comp.duration())
			.max(0.1)
	}

	fn active_composition_name(&self) -> Option<String> {
		self.active_composition
			.and_then(|id| self.project.composition(&id))
			.map(|comp| comp.name().to_string())
	}

	fn show_toast(&mut self, icon: Icon, text: impl Into<String>) {
		self.toast = Some(Toast::new(icon, text));
	}

	/// UI アニメーション（パネル・ピル・トースト）が進行中か
	fn is_ui_animating(&self) -> bool {
		self.timeline.state.is_scroll_animating()
			|| self.panel_system.is_animating()
			|| self.inspector_ui.is_animating(self.now)
			|| self.tool_pill.is_animating(self.now)
			|| self.toast.as_ref().is_some_and(|toast| toast.is_active(self.now))
			// 取り込み中の行のスピナーを回す
			|| !self.asset_browser.importing.is_empty()
	}

	// -------------------------------------------------------------------------
	// 編集コマンド
	// -------------------------------------------------------------------------

	fn apply_edit(&mut self, command: EditCommand) {
		match command {
			EditCommand::Undo => {
				if self.history.undo(&mut self.project) {
					self.after_history_change();
					self.show_toast(Icon::Undo, "Undo");
				} else {
					self.show_toast(Icon::Undo, "Nothing to undo");
				}
			}
			EditCommand::Redo => {
				if self.history.redo(&mut self.project) {
					self.after_history_change();
					self.show_toast(Icon::Redo, "Redo");
				} else {
					self.show_toast(Icon::Redo, "Nothing to redo");
				}
			}
			EditCommand::Split => self.split_at_playhead(),
			EditCommand::Duplicate => self.duplicate_selection(),
			EditCommand::Copy => {
				self.copy_selection();
			}
			EditCommand::Cut => {
				if self.copy_selection() {
					self.delete_selected_layers();
				}
			}
			EditCommand::Paste => self.paste_clipboard(),
			EditCommand::Delete => self.delete_selected_layers(),
			EditCommand::Precompose => self.precompose_selection(),
			EditCommand::WorkAreaStart | EditCommand::WorkAreaEnd => self.set_work_area_edge(command),
			EditCommand::MoveInPoint
			| EditCommand::MoveOutPoint
			| EditCommand::TrimInPoint
			| EditCommand::TrimOutPoint => self.retime_selection(command),
			EditCommand::EasyEase => self.easy_ease_selection(),
			EditCommand::ClearWorkArea => {
				if let Some(comp) = self.active_composition.and_then(|id| self.project.composition_mut(&id)) {
					comp.clear_work_area();
				}
			}
		}
	}

	fn apply_menu_message(&mut self, message: MenuMessage) -> Task<Message> {
		match message {
			MenuMessage::ToggleBar(kind) => {
				self.menu = match self.menu {
					Some(open) if open.kind == kind => None,
					_ => Some(OpenMenu {
						kind,
						position: menu::bar_menu_position(kind, TITLE_BAR_HEIGHT),
					}),
				};
			}
			MenuMessage::HoverBar(kind) => {
				if let Some(open) = self.menu
					&& open.kind != MenuKind::Context
					&& open.kind != kind
				{
					self.menu = Some(OpenMenu {
						kind,
						position: menu::bar_menu_position(kind, TITLE_BAR_HEIGHT),
					});
				}
			}
			MenuMessage::OpenContext(position) => {
				// メニューの外での右クリックは閉じるだけ
				if self.menu.take().is_none() {
					self.menu = Some(OpenMenu {
						kind: MenuKind::Context,
						position,
					});
				}
			}
			MenuMessage::Close => self.menu = None,
			MenuMessage::Run(message) => {
				self.menu = None;
				// インライン編集中はカット・コピー・ペーストがテキストに効き、レイヤー操作は無効
				return match self.inline_menu_action(*message) {
					Some(action) => self.update_inner(action),
					None => Task::none(),
				};
			}
			#[cfg(target_os = "macos")]
			MenuMessage::Native(id) => {
				self.menu = None;
				if let Some(action) = shell::native_menu::action(&id, |kind| self.menu_entries(kind)) {
					// ⌘D などのキー割り当てはメニュー経由で届くため、インライン編集中はここでも守る
					return match self.inline_menu_action(action) {
						Some(action) => self.update_inner(action),
						None => Task::none(),
					};
				}
			}
		}
		Task::none()
	}

	/// Items of a menu, enabled for the current selection.
	fn menu_entries(&self, kind: MenuKind) -> Vec<Entry> {
		let edit = Message::Edit;
		let shell = Message::Shell;
		let transport = Message::Transport;
		let preview = |message| Message::PanelSystem(PanelSystemMessage::AppMessage(AppPanelMessage::Preview(message)));
		let composition = self.active_composition.and_then(|id| self.project.composition(&id));
		let has_comp = composition.is_some();
		let layer = self.focused_layer();
		let selected = layer.is_some();
		let nested = layer.is_some_and(|layer| layer.content().as_composition().is_some());
		let parented = layer.is_some_and(|layer| layer.parent.is_some());
		// インライン編集中の貼り付けはシステムのクリップボードからテキストを入れる
		let can_paste = has_comp && (!self.clipboard.is_empty() || self.inline_text_edit.is_some());
		let work_area = composition.is_some_and(|comp| comp.has_work_area());
		let remove_parent = Message::PanelSystem(PanelSystemMessage::AppMessage(AppPanelMessage::Inspector(
			nade_inspector_panel::InspectorMessage::SetParent(None),
		)));
		let open_nested = Message::PanelSystem(PanelSystemMessage::AppMessage(AppPanelMessage::Inspector(
			nade_inspector_panel::InspectorMessage::OpenNestedComposition,
		)));

		match kind {
			MenuKind::File => {
				let mut entries = vec![
					Entry::item("New Composition", "", shell(ShellMessage::NewComposition)),
					Entry::Separator,
					Entry::item("Open Project…", "⌘O", shell(ShellMessage::OpenProject)),
					Entry::item("Save", "⌘S", shell(ShellMessage::SaveProject)),
					Entry::item("Save As…", "⇧⌘S", shell(ShellMessage::SaveProjectAs)),
					Entry::Separator,
				];
				entries.extend(menu::import_entries(has_comp, shell));
				entries.push(Entry::when(has_comp, "Export…", "⌘M", shell(ShellMessage::Export)));
				entries
			}
			MenuKind::Edit => vec![
				Entry::item("Undo", "⌘Z", edit(EditCommand::Undo)),
				Entry::item("Redo", "⇧⌘Z", edit(EditCommand::Redo)),
				Entry::Separator,
				Entry::when(selected, "Cut", "⌘X", edit(EditCommand::Cut)),
				Entry::when(selected, "Copy", "⌘C", edit(EditCommand::Copy)),
				Entry::when(can_paste, "Paste", "⌘V", edit(EditCommand::Paste)),
				Entry::when(selected, "Duplicate", "⌘D", edit(EditCommand::Duplicate)),
				Entry::when(has_comp, "Split Layer", "⇧⌘D", edit(EditCommand::Split)),
				Entry::when(selected, "Delete", "⌫", edit(EditCommand::Delete)),
				Entry::Separator,
				// 一覧を組み直すので、アセットブラウザにフォーカスがある時だけ調べる
				Entry::when(
					matches!(self.panel_system.focused_content(), Some(PanelContent::Assets))
						&& self.asset_browser.renamable_id(&self.project).is_some(),
					"Rename",
					"↩",
					shell(ShellMessage::Rename),
				),
			],
			MenuKind::Composition => vec![
				Entry::item("New Composition", "", shell(ShellMessage::NewComposition)),
				Entry::Separator,
				Entry::when(has_comp, "Set Work Area Start", "B", edit(EditCommand::WorkAreaStart)),
				Entry::when(has_comp, "Set Work Area End", "N", edit(EditCommand::WorkAreaEnd)),
				Entry::when(work_area, "Clear Work Area", "", edit(EditCommand::ClearWorkArea)),
				Entry::Separator,
				Entry::item("Go to Start", "Home", transport(TransportMessage::GoToStart)),
				Entry::item("Go to End", "End", transport(TransportMessage::GoToEnd)),
				Entry::item("Loop Playback", "", transport(TransportMessage::ToggleLoop)),
				Entry::Separator,
				Entry::when(has_comp, "Export…", "⌘M", shell(ShellMessage::Export)),
			],
			MenuKind::Layer => vec![
				Entry::when(has_comp, "New Text Layer", "", shell(ShellMessage::NewTextLayer)),
				Entry::when(has_comp, "New Solid", "⌘Y", shell(ShellMessage::NewSolid)),
				Entry::Separator,
				Entry::when(selected, "Pre-compose", "⇧⌘C", edit(EditCommand::Precompose)),
				Entry::when(nested, "Open Composition", "", open_nested),
				Entry::when(parented, "Remove Parent", "", remove_parent),
				Entry::Separator,
				Entry::when(selected, "In Point to Playhead", "[", edit(EditCommand::MoveInPoint)),
				Entry::when(selected, "Out Point to Playhead", "]", edit(EditCommand::MoveOutPoint)),
				Entry::when(selected, "Trim In Point", "⌥[", edit(EditCommand::TrimInPoint)),
				Entry::when(selected, "Trim Out Point", "⌥]", edit(EditCommand::TrimOutPoint)),
				Entry::Separator,
				Entry::when(
					selected,
					"Go to In Point",
					"I",
					transport(TransportMessage::GoToLayerIn),
				),
				Entry::when(
					selected,
					"Go to Out Point",
					"O",
					transport(TransportMessage::GoToLayerOut),
				),
				Entry::when(selected, "Easy Ease", "F9", edit(EditCommand::EasyEase)),
			],
			MenuKind::Effect => {
				let inspector =
					|message| Message::PanelSystem(PanelSystemMessage::AppMessage(AppPanelMessage::Inspector(message)));
				let has_effects = layer.is_some_and(|layer| {
					let selection = self.inline_text_selection(layer.id());
					!self.inspector_ui.effect_target.stack(layer, selection).is_empty()
				});
				let mut entries = vec![Entry::when(
					has_effects,
					"Remove All",
					"",
					inspector(InspectorMessage::RemoveAllEffects),
				)];
				// カテゴリごとに区切って並べる（AE の Effect メニューと同じ構成）
				for category in nade_domain::EffectCategory::ALL {
					entries.push(Entry::Separator);
					entries.extend(category.effects().map(|kind| {
						Entry::when(selected, kind.name(), "", inspector(InspectorMessage::AddEffect(kind)))
					}));
				}
				entries
			}
			MenuKind::View => vec![
				Entry::item("Zoom In", "", preview(PreviewMessage::ZoomBy(1.25))),
				Entry::item("Zoom Out", "", preview(PreviewMessage::ZoomBy(1.0 / 1.25))),
				Entry::item("Fit in Viewer", "", preview(PreviewMessage::FitView)),
				Entry::item("Actual Pixels", "", preview(PreviewMessage::ActualPixels)),
				Entry::Separator,
				Entry::item("Grid", "", preview(PreviewMessage::ToggleGrid)),
				Entry::item("Safe Areas", "", preview(PreviewMessage::ToggleSafeAreas)),
				Entry::Separator,
				Entry::item("Previous Keyframe", "J", transport(TransportMessage::PreviousEditPoint)),
				Entry::item("Next Keyframe", "K", transport(TransportMessage::NextEditPoint)),
			],
			MenuKind::Context if selected => {
				let mut entries = vec![
					Entry::item("Cut", "⌘X", edit(EditCommand::Cut)),
					Entry::item("Copy", "⌘C", edit(EditCommand::Copy)),
					Entry::when(can_paste, "Paste", "⌘V", edit(EditCommand::Paste)),
					Entry::item("Duplicate", "⌘D", edit(EditCommand::Duplicate)),
					Entry::item("Split Layer", "⇧⌘D", edit(EditCommand::Split)),
					Entry::item("Delete", "⌫", edit(EditCommand::Delete)),
					Entry::Separator,
					Entry::item("Pre-compose", "⇧⌘C", edit(EditCommand::Precompose)),
				];
				if nested {
					entries.push(Entry::item("Open Composition", "", open_nested));
				}
				if parented {
					entries.push(Entry::item("Remove Parent", "", remove_parent));
				}
				entries.extend([
					Entry::Separator,
					Entry::item("In Point to Playhead", "[", edit(EditCommand::MoveInPoint)),
					Entry::item("Out Point to Playhead", "]", edit(EditCommand::MoveOutPoint)),
					Entry::item("Easy Ease", "F9", edit(EditCommand::EasyEase)),
				]);
				entries
			}
			MenuKind::Context => vec![
				Entry::when(has_comp, "New Text Layer", "", shell(ShellMessage::NewTextLayer)),
				Entry::when(has_comp, "New Solid", "⌘Y", shell(ShellMessage::NewSolid)),
				Entry::item("Import Media…", "⌘I", shell(ShellMessage::ImportMedia)),
				Entry::when(can_paste, "Paste", "⌘V", edit(EditCommand::Paste)),
				Entry::Separator,
				Entry::when(has_comp, "Set Work Area Start", "B", edit(EditCommand::WorkAreaStart)),
				Entry::when(has_comp, "Set Work Area End", "N", edit(EditCommand::WorkAreaEnd)),
			],
		}
	}

	/// B / N
	fn set_work_area_edge(&mut self, command: EditCommand) {
		let time = self.current_model.preview.time;
		let fps = self.composition_fps();
		let Some(comp) = self.active_composition.and_then(|id| self.project.composition_mut(&id)) else {
			return;
		};
		if command == EditCommand::WorkAreaStart {
			comp.set_work_area_start(time);
		} else {
			// 終点は再生ヘッドのフレームを含める
			comp.set_work_area_end(time + 1.0 / fps.max(1.0));
		}
		let [start, end] = comp.work_area();
		self.show_toast(
			Icon::Loop,
			format!(
				"Work area {} – {}",
				nade_core::timecode::format(start, fps),
				nade_core::timecode::format(end, fps)
			),
		);
	}

	/// [ / ] / Alt+[ / Alt+]
	fn retime_selection(&mut self, command: EditCommand) {
		let Some(composition) = self.active_composition else {
			return;
		};
		let layers: Vec<InstanceId> = self
			.selected_instances()
			.into_iter()
			.filter(|(comp, _)| *comp == composition)
			.map(|(_, instance)| instance)
			.collect();
		if layers.is_empty() {
			self.show_toast(Icon::Close, "Select a layer first");
			return;
		}
		let time = self.current_model.preview.time;
		// アウトポイントは再生ヘッドのフレームの終わり
		let frame_end = time + 1.0 / self.composition_fps().max(1.0);
		let Some(comp) = self.project.composition_mut(&composition) else {
			return;
		};
		for id in &layers {
			let Some(layer) = comp.get_mut(*id) else {
				continue;
			};
			match command {
				EditCommand::MoveInPoint => layer.move_to(time),
				EditCommand::MoveOutPoint => layer.move_to(frame_end - layer.duration()),
				EditCommand::TrimInPoint => {
					layer.trim_in(time);
				}
				EditCommand::TrimOutPoint => {
					layer.trim_out(frame_end);
				}
				_ => {}
			}
		}
		self.finish_layer_edit(composition, layers.first().copied());
	}

	/// F9: the curve editor's selected key, else keys under the playhead of
	/// the selected layers, else all their keys.
	fn easy_ease_selection(&mut self) {
		let Some(composition) = self.active_composition else {
			return;
		};
		let layers: Vec<InstanceId> = self
			.selected_instances()
			.into_iter()
			.filter(|(comp, _)| *comp == composition)
			.map(|(_, instance)| instance)
			.collect();
		let time = self.current_model.preview.time;
		let (property, key) = (self.curve_editor.selected_property, self.curve_editor.selected_key);
		let Some(comp) = self.project.composition_mut(&composition) else {
			return;
		};
		let mut count = 0;
		if let (Some(key), [layer]) = (key, layers.as_slice())
			&& let Some(layer) = comp.get_mut(*layer)
			&& layer.animation.curve_mut(property).easy_ease(key)
		{
			count = 1;
		} else {
			for id in &layers {
				if let Some(layer) = comp.get_mut(*id) {
					count += layer.easy_ease(Some(time));
				}
			}
			if count == 0 {
				for id in &layers {
					if let Some(layer) = comp.get_mut(*id) {
						count += layer.easy_ease(None);
					}
				}
			}
		}
		if count == 0 {
			self.show_toast(Icon::Close, "No keyframes to ease");
			return;
		}
		self.request_preview_refresh();
		self.show_toast(
			Icon::InterpBezier,
			format!("Easy Ease on {count} key{}", if count == 1 { "" } else { "s" }),
		);
	}

	/// 選択レイヤーをプリコンポーズし、置き換わったコンポレイヤーを選択する
	fn precompose_selection(&mut self) {
		let Some(composition) = self.active_composition else {
			return;
		};
		let layers: Vec<InstanceId> = self
			.selected_instances()
			.into_iter()
			.filter(|(comp, _)| *comp == composition)
			.map(|(_, instance)| instance)
			.collect();
		if layers.is_empty() {
			self.show_toast(Icon::Close, "Select layers to pre-compose");
			return;
		}
		let existing: Vec<String> = self
			.project
			.compositions()
			.iter()
			.filter_map(|id| self.project.composition(id).map(|comp| comp.name().to_string()))
			.collect();
		let name = unique_numbered_name("Pre-comp", &existing);
		let time = self.current_model.preview.time;
		let Some((nested, layer)) = self.project.precompose(composition, &layers, name.clone(), time) else {
			return;
		};
		self.project_pane.expanded_ids.insert(nested);
		self.timeline.state.clear_selection();
		self.finish_layer_edit(composition, Some(layer));
		let count = layers.len();
		self.show_toast(
			Icon::Comp,
			format!(
				"Pre-composed {count} layer{} into “{name}”",
				if count == 1 { "" } else { "s" }
			),
		);
	}

	/// Undo / Redo 後に UI 側の派生状態を作り直す
	fn after_history_change(&mut self) {
		// 取り消し・やり直しで本文が入れ替わったので、変換中の文字は捨てる
		if let Some(edit) = &mut self.inline_text_edit {
			edit.clear_preedit();
		}
		// 開いていたコンポが消えたら（新規作成やプリコンポーズの取り消し）残っているコンポを開く
		let composition = match self.active_composition {
			Some(id) if self.project.composition(&id).is_some() => id,
			_ => match self.project.compositions().into_iter().min() {
				Some(id) => id,
				None => {
					self.active_composition = None;
					self.project_pane.selected_id = None;
					self.timeline.state.clear_selection();
					self.timeline.model.tracks.clear();
					self.request_preview_refresh();
					return;
				}
			},
		};
		// 消えたものを選択したままにしない
		let exists = |id: ObjectId| match id {
			ObjectId::Composition(id) => self.project.composition(&id).is_some(),
			ObjectId::Instance { composition, instance } => self
				.project
				.composition(&composition)
				.and_then(|comp| comp.get(instance))
				.is_some(),
		};
		if let Some(id) = self.project_pane.selected_id
			&& !exists(id)
		{
			self.project_pane.selected_id = Some(ObjectId::Composition(composition));
		}
		let selected = self.project_pane.selected_id;
		self.open_composition(composition);
		if let Some(id) = selected {
			self.sync_timeline_selection_from_object(id);
		}
		self.request_preview_refresh();
	}

	/// 選択中のレイヤー（タイムラインの複数選択を優先）
	fn selected_instances(&self) -> Vec<(CompositionId, InstanceId)> {
		let from_timeline: Vec<_> = self
			.timeline
			.state
			.selected_clip_ids()
			.into_iter()
			.filter_map(|(track_index, clip_id)| {
				let clip = self
					.timeline
					.model
					.tracks
					.get(track_index)?
					.clips
					.iter()
					.find(|clip| clip.id == clip_id)?;
				Some((clip.composition_id?, clip.instance_id?))
			})
			.collect();
		if !from_timeline.is_empty() {
			return from_timeline;
		}
		match self.project_pane.selected_id {
			Some(ObjectId::Instance { composition, instance }) => vec![(composition, instance)],
			_ => Vec::new(),
		}
	}

	/// 編集後にタイムラインを作り直し、`instance` を選択する
	fn finish_layer_edit(&mut self, composition: CompositionId, select: Option<InstanceId>) {
		self.open_composition(composition);
		self.project_pane.expanded_ids.insert(composition);
		match select {
			Some(instance) => self.select_object(ObjectId::Instance { composition, instance }),
			None => self.project_pane.selected_id = Some(ObjectId::Composition(composition)),
		}
		self.request_preview_refresh();
	}

	fn split_at_playhead(&mut self) {
		let Some(composition) = self.active_composition else {
			return;
		};
		let time = self.current_model.preview.time;
		let crossing = self
			.project
			.composition(&composition)
			.map(|comp| comp.instances_at(time))
			.unwrap_or_default();
		// 選択レイヤーのうち再生ヘッドを跨ぐもの。無ければ再生ヘッド下の全レイヤー
		let mut targets: Vec<InstanceId> = self
			.selected_instances()
			.into_iter()
			.filter(|(comp, instance)| *comp == composition && crossing.contains(instance))
			.map(|(_, instance)| instance)
			.collect();
		if targets.is_empty() {
			targets = crossing;
		}
		let Some(comp) = self.project.composition_mut(&composition) else {
			return;
		};
		let parts: Vec<InstanceId> = targets
			.into_iter()
			.filter_map(|instance| comp.split_instance(instance, time))
			.collect();
		if parts.is_empty() {
			self.show_toast(Icon::Scissors, "Nothing to split at the playhead");
			return;
		}
		let count = parts.len();
		self.finish_layer_edit(composition, parts.first().copied());
		let timecode = nade_core::timecode::format(time, self.composition_fps());
		self.show_toast(
			Icon::Scissors,
			if count == 1 {
				format!("Split at {timecode}")
			} else {
				format!("Split {count} layers at {timecode}")
			},
		);
	}

	fn duplicate_selection(&mut self) {
		let selected = self.selected_instances();
		let Some(&(composition, _)) = selected.first() else {
			return;
		};
		let Some(comp) = self.project.composition_mut(&composition) else {
			return;
		};
		let copies: Vec<InstanceId> = selected
			.iter()
			.filter(|(comp_id, _)| *comp_id == composition)
			.filter_map(|(_, instance)| comp.duplicate_instance(*instance))
			.collect();
		let count = copies.len();
		self.finish_layer_edit(composition, copies.last().copied());
		self.show_toast(
			Icon::Insert,
			if count == 1 {
				"Duplicated layer".to_string()
			} else {
				format!("Duplicated {count} layers")
			},
		);
	}

	/// 選択レイヤーをクリップボードへ。コピーしたら `true`。
	fn copy_selection(&mut self) -> bool {
		let copies: Vec<Instance> = self
			.selected_instances()
			.into_iter()
			.filter_map(|(composition, instance)| self.project.composition(&composition)?.get(instance).cloned())
			.collect();
		if copies.is_empty() {
			return false;
		}
		let count = copies.len();
		self.clipboard = copies;
		self.show_toast(
			Icon::Insert,
			if count == 1 {
				"Copied layer".to_string()
			} else {
				format!("Copied {count} layers")
			},
		);
		true
	}

	/// クリップボードのレイヤーを再生ヘッド位置へ貼り付ける
	fn paste_clipboard(&mut self) {
		let Some(composition) = self.active_composition else {
			return;
		};
		let Some(base) = self.clipboard.iter().map(Instance::start_time).reduce(f32::min) else {
			return;
		};
		let time = self.current_model.preview.time;
		let copies = self.clipboard.clone();
		let Some(comp) = self.project.composition_mut(&composition) else {
			return;
		};
		let mut last = None;
		for mut copy in copies {
			let track = copy.track_index();
			copy.move_to(time + copy.start_time() - base);
			last = Some(comp.insert_instance(copy, Some(track)));
		}
		let end = comp.content_end();
		if end > comp.duration() {
			comp.set_duration(end);
		}
		// コピー後の取り消しで平面アセットが消えていたら、貼り付けた平面に新しいアセットを作る
		self.project.repair_solid_layers();
		self.finish_layer_edit(composition, last);
		self.show_toast(Icon::Insert, "Pasted");
	}

	/// 選択中のレイヤーを削除（カーブエディタにフォーカスがある時はキー削除を優先）
	fn delete_selected_layers(&mut self) {
		if matches!(self.panel_system.focused_content(), Some(PanelContent::CurveEditor)) {
			return;
		}
		let selected = self.selected_instances();
		let Some(&(composition, _)) = selected.first() else {
			return;
		};
		let mut names = Vec::new();
		if let Some(comp) = self.project.composition_mut(&composition) {
			for (_, instance) in selected.iter().filter(|(comp_id, _)| *comp_id == composition) {
				if let Some(obj) = comp.get(*instance) {
					names.push(obj.name().to_string());
				}
				comp.remove(*instance);
			}
		}

		self.finish_layer_edit(composition, None);
		self.timeline.state.clear_selection();
		match names.as_slice() {
			[] => {}
			[name] => self.show_toast(Icon::Trash, format!("Deleted “{name}”")),
			_ => self.show_toast(Icon::Trash, format!("Deleted {} layers", names.len())),
		}
	}

	fn apply_timeline_message(&mut self, msg: TimelineMessage) {
		if let TimelineMessage::KeyframeDragged { clip_id, origin, time } = msg {
			self.drag_clip_keys(clip_id, origin, time);
			return;
		}
		let previous_selection = self.timeline.state.primary_selection();
		let current_time = self.current_model.preview.time;
		let timeline_update = self
			.timeline
			.state
			.apply_message(&mut self.timeline.model, msg, current_time);

		if let Some(time) = timeline_update.playhead_time {
			self.seek_to(time);
		}

		if let Some((from_index, to_index)) = self.timeline.state.take_reorder()
			&& from_index != to_index
			&& from_index < self.timeline.model.tracks.len()
			&& to_index < self.timeline.model.tracks.len()
		{
			let track = self.timeline.model.tracks.remove(from_index);
			self.timeline.model.tracks.insert(to_index, track);
			self.sync_instance_tracks_from_timeline();
			self.request_preview_refresh();
		}

		if timeline_update.clip_modified {
			self.sync_instances_from_timeline();
			if !self.timeline.state.is_dragging_clip() {
				self.materialize_timeline_duplicates();
			}
			self.request_preview_refresh();
		}

		if timeline_update.visibility_changed {
			self.request_preview_refresh();
		}

		if self.timeline.state.primary_selection() != previous_selection {
			self.sync_object_selection_from_timeline();
		}
	}

	fn apply_project_message(&mut self, msg: ProjectPaneMessage) {
		match self.project_pane.apply(&self.project, msg) {
			Some(ProjectPaneUpdate::SelectionChanged(id)) => self.apply_selection_consequences(id),
			Some(ProjectPaneUpdate::SelectionCleared) => self.timeline.state.clear_selection(),
			Some(ProjectPaneUpdate::NewComposition) => self.create_composition(),
			Some(ProjectPaneUpdate::AddObject) => self.add_object_under_selection(),
			None => {}
		}
	}

	fn select_object(&mut self, id: ObjectId) {
		self.history.break_coalescing();
		self.project_pane.selected_id.replace(id);
		self.apply_selection_consequences(id);
	}

	/// 選択をタイムライン・プレビュー・カーブエディタへ波及させる
	fn apply_selection_consequences(&mut self, id: ObjectId) {
		match id {
			ObjectId::Composition(composition_id) => {
				self.open_composition(composition_id);
				self.request_preview_refresh();
			}
			ObjectId::Instance { composition, instance } => {
				if self.active_composition != Some(composition) || !self.timeline_has_instance(composition, instance) {
					self.open_composition(composition);
				}
				self.sync_timeline_selection_from_object(id);
				self.focus_animated_channel(composition, instance);
			}
		}
	}

	/// `composition` をアプリ全体で開いているコンポにし、タイムラインとビューアを合わせる。
	/// 選択には触れない。
	fn open_composition(&mut self, composition: CompositionId) {
		self.active_composition = Some(composition);
		self.rebuild_timeline_for_composition(composition);
		self.sync_preview_size_from_composition(composition);
	}

	/// カーブエディタの表示チャンネルが空なら、アニメーションのある最初のチャンネルへ切り替える
	fn focus_animated_channel(&mut self, composition: CompositionId, instance: InstanceId) {
		let Some(obj) = self
			.project
			.composition(&composition)
			.and_then(|comp| comp.get(instance))
		else {
			return;
		};
		if obj.is_animated(self.curve_editor.selected_property) {
			return;
		}
		if let Some(property) = TransformProperty::ALL
			.into_iter()
			.find(|property| obj.is_animated(*property))
		{
			self.curve_editor.selected_property = property;
			self.curve_editor.selected_key = None;
		}
	}

	fn create_composition(&mut self) {
		let name = unique_composition_name(&self.project);
		let id = self.project.create_composition(name, 1920, 1080, 60.0);
		self.project_pane.expanded_ids.insert(id);
		self.select_object(ObjectId::Composition(id));
	}

	fn add_object_under_selection(&mut self) {
		self.add_text_layer_at(None);
	}

	/// テキストレイヤーを追加（位置指定はコンポ中心基準）
	fn add_text_layer_at(&mut self, position: Option<[f32; 2]>) {
		self.add_text_layer(position, None);
	}

	/// テキストレイヤーを追加する。`area` はエリアテキストのボックス寸法（コンポ px）。
	fn add_text_layer(&mut self, position: Option<[f32; 2]>, area: Option<[f32; 2]>) {
		let Some(composition_id) = self.active_composition else {
			log::debug!("Add object ignored: no composition open");
			return;
		};

		let name = unique_object_name(&self.project, composition_id);
		let node_id = self.project.create_node();
		let (instance_id, start_time, duration, track_index) = {
			let Some(comp) = self.project.composition_mut(&composition_id) else {
				return;
			};
			let instance = comp.add_instance_named(node_id, name.clone());
			instance.set_content(InstanceContent::text_default());
			if let Some([width, height]) = area
				&& let Some(document) = instance.content_mut().text_document_mut()
			{
				document.paragraph.box_mode = BoxMode::Area {
					width: width.max(1.0),
					height: height.max(1.0),
					overflow: OverflowMode::Visible,
				};
			}
			if let Some([x, y]) = position {
				instance.transform_mut().position = [x, y, 0.0];
			}
			(
				instance.id(),
				instance.start_time(),
				instance.duration(),
				instance.track_index(),
			)
		};

		self.add_instance_clip(composition_id, instance_id, &name, start_time, duration, track_index);
		self.project_pane.expanded_ids.insert(composition_id);
		self.select_object(ObjectId::Instance {
			composition: composition_id,
			instance: instance_id,
		});
		self.request_preview_refresh();
		self.show_toast(Icon::LayerText, format!("Added text layer “{name}”"));
	}

	/// プレビュー解像度をコンポジションに合わせる（低解像度アップスケールの格子を防ぐ）
	fn sync_preview_size_from_composition(&mut self, composition_id: CompositionId) {
		let Some(comp) = self.project.composition(&composition_id) else {
			return;
		};
		self.current_model.preview.width = comp.width();
		self.current_model.preview.height = comp.height();
		self.current_model.preview.fps = comp.fps();
	}

	fn rebuild_timeline_for_composition(&mut self, composition_id: CompositionId) {
		self.timeline.state.clear_selection();

		let clips: Vec<_> = self
			.project
			.composition(&composition_id)
			.map(|comp| {
				comp.all_objects()
					.map(|obj| {
						(
							obj.id(),
							obj.name().to_string(),
							obj.start_time(),
							obj.duration(),
							obj.track_index(),
						)
					})
					.collect()
			})
			.unwrap_or_default();

		let track_count = clips
			.iter()
			.map(|(_, _, _, _, track_index)| *track_index + 1)
			.max()
			.unwrap_or(1)
			.max(1);

		// トラックの表示・ソロ状態は作り直しても残す
		let flags: Vec<(bool, bool)> = self
			.timeline
			.model
			.tracks
			.iter()
			.map(|track| (track.visible, track.solo))
			.collect();
		self.timeline.model.tracks.clear();
		self.timeline.model.ensure_track_count(track_count);
		for (track, (visible, solo)) in self.timeline.model.tracks.iter_mut().zip(flags) {
			track.visible = visible;
			track.solo = solo;
		}

		for (instance_id, name, start_time, duration, track_index) in clips {
			self.add_instance_clip(composition_id, instance_id, &name, start_time, duration, track_index);
		}
	}

	fn add_instance_clip(
		&mut self,
		composition_id: CompositionId,
		instance_id: InstanceId,
		name: &str,
		start_time: f32,
		duration: f32,
		track_index: usize,
	) {
		self.timeline.model.ensure_track_count(track_index + 1);

		let clip_id = self.timeline.model.alloc_clip_id();
		if let Some(track) = self.timeline.model.tracks.get_mut(track_index) {
			track.add_clip(TimelineClip::from_instance(
				clip_id,
				name,
				start_time,
				duration,
				composition_id,
				instance_id,
			));
		}
	}

	/// タイムラインのクリップ位置をインスタンスへ書き戻す。
	///
	/// 左端だけが動いた（終端が変わらない）クリップはトリムとみなしてフッテージの
	/// 開始位置もずらす。尺のある素材は素材の範囲を越えないようクリップ側を戻す。
	/// Shift+ドラッグの複製クリップ（同じインスタンスを指す 2 本目）は無視する。
	fn sync_instances_from_timeline(&mut self) {
		const EPSILON: f32 = 1e-4;
		let mut seen = std::collections::HashSet::new();
		for (track_index, track) in self.timeline.model.tracks.iter_mut().enumerate() {
			for clip in &mut track.clips {
				let (Some(composition_id), Some(instance_id)) = (clip.composition_id, clip.instance_id) else {
					continue;
				};
				if !seen.insert((composition_id, instance_id)) {
					continue;
				}
				let Some(instance) = self
					.project
					.composition_mut(&composition_id)
					.and_then(|comp| comp.get_mut(instance_id))
				else {
					continue;
				};

				let trimmed_left = (clip.start_time - instance.start_time()).abs() > EPSILON
					&& (clip.end_time() - instance.end_time()).abs() <= EPSILON;
				let shift = clip.start_time - instance.start_time();
				let moved = shift.abs() > EPSILON && (clip.end_time() - instance.end_time() - shift).abs() <= EPSILON;
				if moved {
					// レイヤーを動かしたらキーフレームも一緒に動く（AE と同じ）
					instance.move_to(clip.start_time);
				}
				if trimmed_left {
					let offset = instance.source_offset + clip.start_time - instance.start_time();
					instance.source_offset = offset;
				}

				let source_length = instance
					.content()
					.is_timed_media()
					.then(|| instance.content().as_media().and_then(|source| source.info.duration))
					.flatten();
				if let Some(length) = source_length {
					if instance.source_offset < 0.0 {
						// 素材の先頭より前には伸ばせない
						clip.start_time -= instance.source_offset;
						clip.duration += instance.source_offset;
						instance.source_offset = 0.0;
					}
					clip.duration = clip.duration.min((length - instance.source_offset).max(EPSILON));
				}

				instance.set_start_time(clip.start_time);
				instance.set_duration(clip.duration);
				instance.set_track_index(track_index);
			}
		}
	}

	/// Shift+ドラッグで作られた複製クリップに専用のインスタンスを割り当てる。
	/// 複製があれば `true`（タイムラインは作り直される）。
	fn materialize_timeline_duplicates(&mut self) -> bool {
		let mut seen = std::collections::HashSet::new();
		let mut duplicates = Vec::new();
		for (track_index, track) in self.timeline.model.tracks.iter().enumerate() {
			for clip in &track.clips {
				let (Some(composition), Some(instance)) = (clip.composition_id, clip.instance_id) else {
					continue;
				};
				if !seen.insert((composition, instance)) {
					duplicates.push((composition, instance, track_index, clip.start_time));
				}
			}
		}
		let Some(&(composition, ..)) = duplicates.first() else {
			return false;
		};

		let mut last = None;
		for (composition, instance, track_index, start_time) in duplicates {
			let Some(comp) = self.project.composition_mut(&composition) else {
				continue;
			};
			let Some(mut copy) = comp.get(instance).cloned() else {
				continue;
			};
			copy.move_to(start_time);
			last = Some(comp.insert_instance(copy, Some(track_index)));
		}
		self.rebuild_timeline_for_composition(composition);
		if let Some(instance) = last {
			self.select_object(ObjectId::Instance { composition, instance });
		}
		true
	}

	fn sync_instance_tracks_from_timeline(&mut self) {
		for (track_index, track) in self.timeline.model.tracks.iter().enumerate() {
			for clip in &track.clips {
				let (Some(composition_id), Some(instance_id)) = (clip.composition_id, clip.instance_id) else {
					continue;
				};
				if let Some(instance) = self
					.project
					.composition_mut(&composition_id)
					.and_then(|comp| comp.get_mut(instance_id))
				{
					instance.set_track_index(track_index);
				}
			}
		}
	}

	fn sync_object_selection_from_timeline(&mut self) {
		let Some((track_index, clip_id)) = self.timeline.state.primary_selection() else {
			if matches!(self.project_pane.selected_id, Some(ObjectId::Instance { .. })) {
				self.project_pane.selected_id = None;
			}
			return;
		};

		let Some(clip) = self
			.timeline
			.model
			.tracks
			.get(track_index)
			.and_then(|track| track.clips.iter().find(|clip| clip.id == clip_id))
		else {
			return;
		};

		let (Some(composition), Some(instance)) = (clip.composition_id, clip.instance_id) else {
			return;
		};

		self.project_pane.expanded_ids.insert(composition);
		self.project_pane.selected_id = Some(ObjectId::Instance { composition, instance });
	}

	fn sync_timeline_selection_from_object(&mut self, id: ObjectId) {
		let ObjectId::Instance { composition, instance } = id else {
			self.timeline.state.clear_selection();
			return;
		};

		for (track_index, track) in self.timeline.model.tracks.iter().enumerate() {
			if let Some(clip) = track
				.clips
				.iter()
				.find(|clip| clip.composition_id == Some(composition) && clip.instance_id == Some(instance))
			{
				self.timeline.state.select_clip(track_index, clip.id);
				return;
			}
		}

		self.timeline.state.clear_selection();
	}

	fn timeline_has_instance(&self, composition: CompositionId, instance: InstanceId) -> bool {
		self.timeline.model.tracks.iter().any(|track| {
			track
				.clips
				.iter()
				.any(|clip| clip.composition_id == Some(composition) && clip.instance_id == Some(instance))
		})
	}

	fn selected_transform_animation(&self) -> Option<&TransformAnimation> {
		let ObjectId::Instance { composition, instance } = self.project_pane.selected_id? else {
			return None;
		};
		self.project
			.composition(&composition)?
			.get(instance)
			.map(|obj| &obj.animation)
	}

	fn request_preview_refresh(&mut self) {
		let time = self.current_model.preview.time;
		self.apply_core_msg(Msg::SetTime(time));
	}

	fn apply_curve_editor_message(&mut self, msg: CurveEditorMessage) {
		// キャンバスはフォーカスに関係なくキー入力を受け取るため、Delete は
		// カーブエディタにフォーカスがある時だけキー削除として扱う
		if matches!(
			msg,
			CurveEditorMessage::CanvasEvent(nade_curve_editor_panel::CurveCanvasEvent::DeletePressed)
		) && !matches!(self.panel_system.focused_content(), Some(PanelContent::CurveEditor))
		{
			return;
		}
		let Some(ObjectId::Instance { composition, instance }) = self.project_pane.selected_id else {
			return;
		};
		let current_time = self.current_model.preview.time;
		let Some(obj) = self
			.project
			.composition_mut(&composition)
			.and_then(|composition| composition.get_mut(instance))
		else {
			return;
		};
		let base = *obj.transform();
		let update = self
			.curve_editor
			.apply_message(&mut obj.animation, &base, msg, current_time);

		if let Some(time) = update.playhead_time {
			self.seek_to(time);
		} else if update.curve_changed {
			self.request_preview_refresh();
		}
	}

	fn apply_preview_message(&mut self, msg: PreviewMessage) {
		match self.viewer.apply(&mut self.current_model.preview, msg) {
			Some(ViewerRequest::RefreshPreview) => self.request_preview_refresh(),
			Some(ViewerRequest::Transport(transport)) => self.apply_transport(transport),
			Some(ViewerRequest::SelectLayer(Some(instance))) => {
				if let Some(composition) = self.active_composition {
					self.select_object(ObjectId::Instance { composition, instance });
				}
			}
			Some(ViewerRequest::SelectLayer(None)) => {
				if let Some(composition) = self.active_composition {
					self.project_pane.selected_id = Some(ObjectId::Composition(composition));
					self.timeline.state.clear_selection();
				}
			}
			Some(ViewerRequest::MoveLayer { delta }) => {
				self.edit_selected_property(TransformProperty::PositionX, |value| value + delta[0]);
				self.edit_selected_property(TransformProperty::PositionY, |value| value + delta[1]);
				self.request_preview_refresh();
			}
			Some(ViewerRequest::ScaleLayer { scale }) => {
				self.edit_selected_property(TransformProperty::ScaleX, |_| scale[0]);
				self.edit_selected_property(TransformProperty::ScaleY, |_| scale[1]);
				self.request_preview_refresh();
			}
			Some(ViewerRequest::MoveAnchor { anchor, position }) => {
				self.edit_selected_property(TransformProperty::AnchorX, |value| value + anchor[0]);
				self.edit_selected_property(TransformProperty::AnchorY, |value| value + anchor[1]);
				self.edit_selected_property(TransformProperty::PositionX, |value| value + position[0]);
				self.edit_selected_property(TransformProperty::PositionY, |value| value + position[1]);
				self.request_preview_refresh();
			}
			Some(ViewerRequest::RotateLayer { degrees }) => {
				self.edit_selected_property(TransformProperty::RotationZ, |value| value + degrees);
				self.request_preview_refresh();
			}
			Some(ViewerRequest::CreateText { position }) => {
				self.add_text_layer_at(Some(position));
				self.tool = Tool::Select;
				self.tool_pill.go_mut(Tool::Select.index() as f32, self.now);
				self.edit_new_text_layer();
			}
			Some(ViewerRequest::CreateAreaText {
				position,
				width,
				height,
			}) => {
				self.add_text_layer(Some(position), Some([width, height]));
				self.tool = Tool::Select;
				self.tool_pill.go_mut(Tool::Select.index() as f32, self.now);
				self.edit_new_text_layer();
			}
			Some(ViewerRequest::BeginTextEdit { id, local_pos }) => self.begin_inline_text_edit(id, Some(local_pos)),
			Some(ViewerRequest::EndTextEdit) => self.end_inline_text_edit(),
			Some(ViewerRequest::TextPointerDown {
				local_pos,
				extend_selection,
			}) => self.place_inline_caret(local_pos, extend_selection),
			Some(ViewerRequest::TextPointerDrag { local_pos }) => self.place_inline_caret(local_pos, true),
			Some(ViewerRequest::ResizeTextArea { width, height, offset }) => {
				self.resize_inline_text_area(width, height, offset);
			}
			None => {}
		}
	}

	/// 選択インスタンスのチャンネルを現在時刻で編集（アニメーション中ならキーを打つ）
	fn edit_selected_property(&mut self, property: TransformProperty, edit: impl Fn(f32) -> f32) {
		let Some(ObjectId::Instance { composition, instance }) = self.project_pane.selected_id else {
			return;
		};
		let time = self.current_model.preview.time;
		if let Some(obj) = self
			.project
			.composition_mut(&composition)
			.and_then(|comp| comp.get_mut(instance))
		{
			let value = edit(obj.property_at(property, time));
			obj.set_property_at(property, time, value);
		}
	}

	/// タイムラインのクリップごとのキーフレーム時刻（全チャンネルを統合）
	fn clip_keyframes(&self) -> std::collections::HashMap<usize, Vec<f32>> {
		self.timeline
			.model
			.tracks
			.iter()
			.flat_map(|track| track.clips.iter())
			.filter_map(|clip| {
				let instance = self
					.project
					.composition(&clip.composition_id?)?
					.get(clip.instance_id?)?;
				let mut times: Vec<f32> = instance.key_times().collect();
				if times.is_empty() {
					return None;
				}
				times.sort_by(f32::total_cmp);
				times.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
				Some((clip.id, times))
			})
			.collect()
	}

	/// Timeline keyframe drag: keys that sat at `origin` move to `time`. The
	/// key ids are pinned when the drag starts, so keys that get clamped by
	/// their neighbours keep following the pointer.
	fn drag_clip_keys(&mut self, clip_id: usize, origin: f32, time: f32) {
		let Some((composition, instance)) = self
			.timeline
			.model
			.tracks
			.iter()
			.flat_map(|track| track.clips.iter())
			.find(|clip| clip.id == clip_id)
			.and_then(|clip| Some((clip.composition_id?, clip.instance_id?)))
		else {
			return;
		};
		let Some(layer) = self
			.project
			.composition_mut(&composition)
			.and_then(|comp| comp.get_mut(instance))
		else {
			return;
		};
		let same_drag = self
			.key_drag
			.as_ref()
			.is_some_and(|drag| drag.clip_id == clip_id && drag.origin == origin);
		if !same_drag {
			let keys = layer.keys_at(origin);
			self.key_drag = Some(KeyDragSession { clip_id, origin, keys });
		}
		let Some(KeyDragSession { keys, .. }) = &self.key_drag else {
			return;
		};
		move_pinned_keys(layer, keys, time);
		if !same_drag {
			self.select_object(ObjectId::Instance { composition, instance });
		}
		self.request_preview_refresh();
	}

	/// 現在時刻で表示中のレイヤーのビューア上の境界（背面 → 前面）
	fn viewer_layers(&self) -> Vec<LayerBox> {
		let time = self.current_model.preview.time;
		let Some(comp) = self.active_composition.and_then(|id| self.project.composition(&id)) else {
			return Vec::new();
		};
		// 変換中の文字はボックスにも含める
		let composing = self.inline_preview_document();

		comp.objects_in_draw_order()
			.filter(|instance| time >= instance.start_time() && time < instance.end_time())
			.filter(|instance| self.timeline.model.is_track_rendered(instance.track_index()))
			.map(|instance| {
				let transform = instance.transform_at(time);
				let parent = comp.parent_matrix(instance.id(), time);
				let centered = |size: [f32; 2]| (size, [0.0, 0.0]);
				let is_area_text = instance
					.content()
					.as_text_document()
					.is_some_and(|document| matches!(document.paragraph.box_mode, BoxMode::Area { .. }));
				let is_text = instance.content().as_text_document().is_some();
				let (size, bounds_offset) = match instance.content() {
					InstanceContent::Text(document) => {
						let document = match &composing {
							Some((id, preview)) if *id == instance.id() => preview,
							_ => document,
						};
						let bounds = nade_renderer::measure_text_document(&document.evaluate(time));
						if bounds.is_empty() {
							centered([0.0, 0.0])
						} else {
							([bounds.width(), bounds.height()], bounds.center())
						}
					}
					InstanceContent::Solid(source) => centered(source.settings.size()),
					InstanceContent::Media(source) => centered(source.size()),
					InstanceContent::Composition(id) => centered(
						self.project
							.composition(id)
							.map_or([0.0, 0.0], |nested| [nested.width() as f32, nested.height() as f32]),
					),
					InstanceContent::Empty => centered([0.0, 0.0]),
				};
				LayerBox {
					id: instance.id(),
					matrix: parent.then_apply(transform.local_matrix()),
					parent,
					size,
					bounds_offset,
					anchor: [transform.anchor[0], transform.anchor[1]],
					scale: [transform.scale[0], transform.scale[1]],
					is_text,
					is_area_text,
				}
			})
			.collect()
	}

	fn viewer_props(&self) -> nade_viewer_panel::ViewerProps<'_> {
		let composition = self.active_composition.and_then(|id| self.project.composition(&id));
		let selected = match self.project_pane.selected_id {
			Some(ObjectId::Instance { instance, .. }) => Some(instance),
			_ => None,
		};
		nade_viewer_panel::ViewerProps {
			preview: &self.current_model.preview,
			composition: composition.map(|comp| nade_core::CompositionSummary {
				name: comp.name(),
				width: comp.width(),
				height: comp.height(),
				fps: comp.fps(),
				duration: comp.duration(),
			}),
			tool: self.tool,
			layers: self.viewer_layers(),
			selected,
			settings: self.viewer.settings,
			viewport_size: self.viewer.size,
			loop_playback: self.loop_playback,
			text_edit: self.inline_text_overlay(),
		}
	}

	fn apply_inspector_message(&mut self, msg: InspectorMessage) {
		let selected = self.selected_instance();
		// インスペクターの入力欄を使い始めたら、キャンバスは IME を求めない
		match inspector_text_focus(&msg) {
			Some(InspectorTextFocus::EndsInlineEdit) => self.end_inline_text_edit(),
			Some(InspectorTextFocus::SuspendsIme) => {
				if let Some(edit) = &mut self.inline_text_edit {
					edit.ime_suspended = true;
				}
			}
			None => {}
		}
		// キャレット移動・選択・改行・貼り付けのあとは別の取り消しステップ
		let breaks_typing = match &msg {
			InspectorMessage::Text(nade_inspector_panel::TextEdit::EditorAction(action)) => {
				editor_action_breaks_typing(action)
			}
			_ => false,
		};
		if breaks_typing {
			self.history.break_coalescing();
		}
		let Some(msg) = self.inspector_ui.apply(msg, self.now, selected) else {
			return;
		};
		// 本文・名前の連続した入力は 1 つの取り消しステップにまとめる
		let coalesce = match &msg {
			InspectorMessage::Text(nade_inspector_panel::TextEdit::SetText(_)) if !breaks_typing => {
				Some(CoalesceKind::Typing)
			}
			InspectorMessage::Rename(_) => Some(CoalesceKind::Rename),
			_ => None,
		};
		if let (Some(kind), Some(ObjectId::Instance { composition, instance })) =
			(coalesce, self.project_pane.selected_id)
		{
			self.pending_coalesce = Some(CoalesceKey {
				composition,
				instance,
				kind,
			});
		}

		match msg {
			InspectorMessage::SetChannel { .. }
			| InspectorMessage::ToggleKeyframe(_)
			| InspectorMessage::JumpToKey { .. }
			| InspectorMessage::ResetTransform
			| InspectorMessage::Rename(_)
			| InspectorMessage::Text(_)
			| InspectorMessage::SetFillChannel { .. }
			| InspectorMessage::SetFillRgb(_)
			| InspectorMessage::HexSubmitted
			| InspectorMessage::SetSolidSize { .. }
			| InspectorMessage::FitToComposition
			| InspectorMessage::SetBlendMode(_)
			| InspectorMessage::AddEffect(_)
			| InspectorMessage::RemoveAllEffects
			| InspectorMessage::Effect { .. } => self.edit_selected_layer(msg),
			InspectorMessage::SetCompositionDuration(_)
			| InspectorMessage::FitCompositionToLayers
			| InspectorMessage::SetCompositionBackground(_) => self.apply_composition_setting(msg),
			InspectorMessage::SetParent(parent) => self.set_selected_parent(parent),
			InspectorMessage::OpenNestedComposition => self.open_nested_composition(),
			InspectorMessage::NestInto(outer) => self.nest_shown_composition(outer),
			// パネル UI のメッセージは上で状態が処理済み。
			InspectorMessage::ToggleSection(_)
			| InspectorMessage::ToggleScaleLink
			| InspectorMessage::HexEdited(_)
			| InspectorMessage::SetEffectTarget(_) => {}
		}
	}

	/// The selected layer, if a layer (not a composition) is selected.
	fn selected_instance(&self) -> Option<InstanceId> {
		match self.project_pane.selected_id {
			Some(ObjectId::Instance { instance, .. }) => Some(instance),
			_ => None,
		}
	}

	/// インスペクターの本文エディタを選択中のテキストレイヤーに合わせる。
	/// レイヤーか本文が変わった時だけ読み直すので、入力中のカーソル位置は保たれる。
	fn sync_inspector_text_editor(&mut self) {
		let time = self.current_model.preview.time;
		let selected_text = match self.project_pane.selected_id {
			Some(ObjectId::Instance { composition, instance }) => self
				.project
				.composition(&composition)
				.and_then(|comp| comp.get(instance))
				.and_then(|obj| obj.content().as_text_document())
				.map(|document| (instance, editor_text(document, time))),
			_ => None,
		};
		match selected_text {
			Some((instance, text)) => self.inspector_ui.sync_text_editor(Some(instance), &text),
			None => self.inspector_ui.sync_text_editor(None, ""),
		}
	}

	/// 選択レイヤーへのインスペクター編集: パネルがドメイン書き込みを適用し、
	/// シェルが結果を各パネルへ波及させる。
	fn edit_selected_layer(&mut self, msg: InspectorMessage) {
		let Some(ObjectId::Instance { composition, instance }) = self.project_pane.selected_id else {
			return;
		};
		let ctx = EditContext {
			time: self.current_model.preview.time,
			fps: self.composition_fps(),
			scale_linked: self.inspector_ui.scale_linked,
			hex_draft: self.inspector_ui.hex_draft.take(),
			frame: self
				.project
				.composition(&composition)
				.map_or([1920.0, 1080.0], |comp| [comp.width() as f32, comp.height() as f32]),
			text_selection: self.inline_text_selection(instance),
			effect_target: self.inspector_ui.effect_target,
		};
		let Some(obj) = self
			.project
			.composition_mut(&composition)
			.and_then(|comp| comp.get_mut(instance))
		else {
			return;
		};
		let solid_before = obj.content().as_solid().copied();
		let outcome = apply_layer_edit(obj, msg, &ctx);
		let solid_after = obj.content().as_solid().copied();

		// 平面の設定はアセットのもの: 同じ平面を使う全レイヤーへ反映する
		if let Some(after) = solid_after
			&& solid_before != Some(after)
			&& let Some(asset) = after.asset
		{
			self.project.set_solid_settings(asset, after.settings);
		}

		if let Some(name) = outcome.renamed {
			for clip in self
				.timeline
				.model
				.tracks
				.iter_mut()
				.flat_map(|track| track.clips.iter_mut())
			{
				if clip.instance_id == Some(instance) && clip.composition_id == Some(composition) {
					clip.name = name.clone();
				}
			}
		}
		if let Some(effect) = outcome.added_effect {
			self.inspector_ui.expand_effect(instance, effect);
			if !self.inspector_ui.is_open(nade_inspector_panel::Section::Effects) {
				self.inspector_ui
					.toggle(nade_inspector_panel::Section::Effects, self.now);
			}
		}
		if let Some(animator) = outcome.added_animator {
			self.inspector_ui.expand_animator(instance, animator);
		}
		if let Some((icon, text)) = outcome.toast {
			self.show_toast(icon, text);
		}
		match outcome.jump {
			Some(time) => self.seek_to(time),
			None => self.request_preview_refresh(),
		}
	}

	// -------------------------------------------------------------------------
	// インライン テキスト編集
	// -------------------------------------------------------------------------

	/// Runs `f` on the inline edit and the document it edits.
	fn with_inline_text<R>(
		&mut self,
		f: impl FnOnce(&mut InlineTextEdit, &mut nade_typography::TextDocument) -> R,
	) -> Option<R> {
		let edit = self.inline_text_edit.as_mut()?;
		let document = self
			.project
			.composition_mut(&edit.composition)?
			.get_mut(edit.instance)?
			.content_mut()
			.text_document_mut()?;
		Some(f(edit, document))
	}

	fn inline_text_document_mut(&mut self) -> Option<&mut nade_typography::TextDocument> {
		let edit = self.inline_text_edit.as_ref()?;
		self.project
			.composition_mut(&edit.composition)?
			.get_mut(edit.instance)?
			.content_mut()
			.text_document_mut()
	}

	fn inline_text_document(&self) -> Option<&nade_typography::TextDocument> {
		let edit = self.inline_text_edit.as_ref()?;
		self.project
			.composition(&edit.composition)?
			.get(edit.instance)?
			.content()
			.as_text_document()
	}

	/// The edited document with the IME composition inserted, while composing.
	fn inline_preview_document(&self) -> Option<(InstanceId, nade_typography::TextDocument)> {
		let edit = self.inline_text_edit.as_ref()?;
		let preview = edit.preview_document(self.inline_text_document()?)?;
		Some((edit.instance, preview))
	}

	/// Caret, selection and composition geometry for the viewer.
	fn inline_text_overlay(&self) -> Option<nade_viewer_panel::InlineTextOverlay> {
		let edit = self.inline_text_edit.as_ref()?;
		let document = self.inline_text_document()?;
		let is_area = matches!(document.paragraph.box_mode, BoxMode::Area { .. });
		Some(edit.overlay(
			document,
			self.current_model.preview.time,
			is_area,
			self.viewer_focused(),
		))
	}

	/// Whether the viewer (the canvas the inline text lives on) has the panel focus.
	fn viewer_focused(&self) -> bool {
		self.panel_system.focused_content() == Some(PanelContent::MainPreview)
	}

	/// Gives the viewer the panel focus, so the canvas text asks for the IME again.
	fn focus_viewer(&mut self) {
		self.panel_system.focus_content(PanelContent::MainPreview);
	}

	/// Selected text of `instance` while it is edited inline (for the inspector).
	fn inline_text_selection(&self, instance: InstanceId) -> Option<std::ops::Range<usize>> {
		self.inline_text_edit
			.as_ref()
			.filter(|edit| edit.instance == instance && edit.has_selection())
			.map(InlineTextEdit::selection)
	}

	/// Starts editing text layer `instance` of the open composition, with the caret at
	/// `local_pos` (layer space) or at the end of the text.
	fn begin_inline_text_edit(&mut self, instance: InstanceId, local_pos: Option<[f32; 2]>) {
		let Some(composition) = self.active_composition else {
			return;
		};
		let time = self.current_model.preview.time;
		let Some(document) = self
			.project
			.composition(&composition)
			.and_then(|comp| comp.get(instance))
			.and_then(|layer| layer.content().as_text_document())
		else {
			return;
		};
		if !document.source_text.keys.is_empty() {
			self.show_toast(Icon::ToolText, "Source Text is keyframed — edit it in Properties");
			return;
		}
		let caret = local_pos.map_or(Caret::downstream(document.text.len()), |local| {
			layout_document(document, time).hit_test_caret(local)
		});
		let target = ObjectId::Instance { composition, instance };
		if self.project_pane.selected_id != Some(target) {
			self.select_object(target);
		}
		if self.current_model.preview.is_playing {
			self.apply_transport(TransportMessage::TogglePlay);
		}
		self.inline_text_edit = Some(InlineTextEdit::new(composition, instance, caret));
		// メニュー・ショートカットから始めても、すぐにキャンバスで IME を使えるように
		self.focus_viewer();
	}

	/// Edits the text layer just placed with the type tool, its placeholder text selected so
	/// typing replaces it.
	fn edit_new_text_layer(&mut self) {
		let Some(ObjectId::Instance { instance, .. }) = self.project_pane.selected_id else {
			return;
		};
		self.begin_inline_text_edit(instance, None);
		if let Some(edit) = &mut self.inline_text_edit {
			edit.anchor = 0;
		}
	}

	fn end_inline_text_edit(&mut self) {
		let Some(edit) = self.inline_text_edit.take() else {
			return;
		};
		self.history.break_coalescing();
		if !edit.preedit.is_empty() {
			// 変換中の文字はプレビューから消す
			self.request_preview_refresh();
		}
	}

	/// Press / drag on the edited text: caret to the hit position (`extend`: keep the anchor).
	fn place_inline_caret(&mut self, local_pos: [f32; 2], extend: bool) {
		let time = self.current_model.preview.time;
		let placed = self.with_inline_text(|edit, document| {
			edit.ime_suspended = false;
			if edit.preedit.is_empty() {
				let caret = layout_document(document, time).hit_test_caret(local_pos);
				edit.place_caret(caret, extend);
			}
		});
		if placed.is_some() {
			self.history.break_coalescing();
		}
	}

	/// Area box handle drag while editing: new box size, layer moved by `offset` (parent
	/// space) so the opposite edge stays.
	fn resize_inline_text_area(&mut self, width: f32, height: f32, offset: [f32; 2]) {
		let resized = self
			.with_inline_text(|_, document| {
				let BoxMode::Area { overflow, .. } = document.paragraph.box_mode else {
					return false;
				};
				document.paragraph.box_mode = BoxMode::Area {
					width: width.max(1.0),
					height: height.max(1.0),
					overflow,
				};
				true
			})
			.unwrap_or(false);
		if !resized {
			return;
		}
		if offset != [0.0, 0.0] {
			self.edit_selected_property(TransformProperty::PositionX, |value| value + offset[0]);
			self.edit_selected_property(TransformProperty::PositionY, |value| value + offset[1]);
		}
		self.request_preview_refresh();
	}

	/// Ends inline editing once its layer is gone (deleted, undone), no longer selected, its
	/// composition closed, a non-text tool picked, its Source Text keyed, the playhead outside
	/// the layer or playback started; otherwise keeps the caret on the text.
	fn sync_inline_text_edit(&mut self) {
		let Some(edit) = &self.inline_text_edit else {
			return;
		};
		let selected = self.project_pane.selected_id
			== Some(ObjectId::Instance {
				composition: edit.composition,
				instance: edit.instance,
			});
		let valid = selected
			&& self.active_composition == Some(edit.composition)
			&& matches!(self.tool, Tool::Select | Tool::Text);
		let preview = &self.current_model.preview;
		let text = valid
			.then(|| {
				let layer = self.project.composition(&edit.composition)?.get(edit.instance)?;
				inline_text_editable(layer, preview.time, preview.is_playing)
					.then(|| layer.content().as_text_document().map(|document| document.text.clone()))?
			})
			.flatten();
		match (text, &mut self.inline_text_edit) {
			(Some(text), Some(edit)) => edit.clamp_to(&text),
			_ => self.end_inline_text_edit(),
		}
	}

	/// A key press nothing else handled: inline text input while editing, else a shortcut.
	fn handle_key_press(&mut self, input: KeyInput) -> Task<Message> {
		let time = self.current_model.preview.time;
		let outcome = self.with_inline_text(|edit, document| {
			// アフィニティだけの移動 (1 文字の RTL 境界など) もキャレット移動として数える
			let caret = (edit.caret(), edit.anchor);
			let outcome = edit.handle_key(document, |document| layout_document(document, time), &input);
			if outcome != KeyOutcome::Shortcut {
				// エディタが処理したキー = 他の入力欄ではなくキャンバスのテキストを打っている
				// (ショートカットは focus_viewer と同じく IME の中断を解かない)
				edit.ime_suspended = false;
			}
			(outcome, caret != (edit.caret(), edit.anchor))
		});
		let moved = outcome.as_ref().is_some_and(|(_, moved)| *moved);
		if outcome
			.as_ref()
			.is_some_and(|(outcome, _)| *outcome != KeyOutcome::Shortcut)
		{
			// ボタンなどを押した後に打ち直したら、キャンバスの IME を取り戻す
			self.focus_viewer();
		}
		match outcome.map(|(outcome, _)| outcome) {
			None | Some(KeyOutcome::Shortcut) => match shortcut(&input.key, input.modifiers) {
				Some(message) => self.update_inner(message),
				None => Task::none(),
			},
			Some(KeyOutcome::Handled { changed }) => {
				if changed {
					match coalesce_kind(&input) {
						Some(kind) => self.coalesce_inline_edit(kind),
						None => self.history.break_coalescing(),
					}
					self.request_preview_refresh();
				} else if moved {
					// キャレットを動かしたら、次の入力は別の取り消しステップ
					self.history.break_coalescing();
				}
				Task::none()
			}
			Some(KeyOutcome::Finish) => {
				self.end_inline_text_edit();
				Task::none()
			}
			Some(KeyOutcome::Copy { text, cut }) => {
				if cut {
					self.request_preview_refresh();
				}
				iced::clipboard::write(text)
			}
			Some(KeyOutcome::Paste) => iced::clipboard::read().map(Message::InlineTextPaste),
		}
	}

	/// IME composition / commit for the edited text, only while the canvas owns the IME (the
	/// viewer is focused and no other field suspended it): stray events from elsewhere never
	/// touch the canvas selection, and never resume a suspended session.
	fn handle_input_method(&mut self, event: &iced::advanced::input_method::Event) {
		let viewer_focused = self.viewer_focused();
		let Some((changed, refresh)) = self
			.with_inline_text(|edit, document| edit.route_input_method(document, event, viewer_focused))
			.flatten()
		else {
			return;
		};
		if changed {
			self.coalesce_inline_edit(CoalesceKind::Typing);
		}
		if refresh {
			self.request_preview_refresh();
		}
	}

	/// Merges this update's inline text change into the previous undo step while typing /
	/// kerning continues (see [`History::checkpoint_coalesced`]).
	fn coalesce_inline_edit(&mut self, kind: CoalesceKind) {
		if let Some(edit) = &self.inline_text_edit {
			self.pending_coalesce = Some(CoalesceKey {
				composition: edit.composition,
				instance: edit.instance,
				kind,
			});
		}
	}

	/// A native menu action while editing inline: Cut / Copy / Paste act on the text, layer
	/// operations (whose ⌘ key equivalents the menu catches before the window sees them) are
	/// dropped, the rest (undo, save, …) pass.
	fn inline_menu_action(&self, action: Message) -> Option<Message> {
		if self.inline_text_edit.is_none() {
			return Some(action);
		}
		let key = match action {
			Message::Edit(EditCommand::Cut) => "x",
			Message::Edit(EditCommand::Copy) => "c",
			Message::Edit(EditCommand::Paste) => "v",
			Message::Edit(
				EditCommand::Duplicate
				| EditCommand::Split
				| EditCommand::Delete
				| EditCommand::Precompose
				| EditCommand::EasyEase,
			)
			| Message::Shell(ShellMessage::NewSolid | ShellMessage::NewTextLayer) => return None,
			action => return Some(action),
		};
		Some(Message::KeyPressed(KeyInput {
			key: keyboard::Key::Character(key.into()),
			modifiers: keyboard::Modifiers::COMMAND,
			text: None,
		}))
	}

	/// Parent picker: re-parent the selected layer keeping it in place.
	fn set_selected_parent(&mut self, parent: Option<InstanceId>) {
		let Some(ObjectId::Instance { composition, instance }) = self.project_pane.selected_id else {
			return;
		};
		let time = self.current_model.preview.time;
		let Some(comp) = self.project.composition_mut(&composition) else {
			return;
		};
		if !comp.set_parent(instance, parent, time) {
			self.show_toast(Icon::Close, "That parent would create a loop");
			return;
		}
		let name = parent.and_then(|id| comp.get(id)).map(|layer| layer.name().to_string());
		self.show_toast(
			Icon::Link,
			match name {
				Some(name) => format!("Parented to “{name}”"),
				None => "Parent removed".to_string(),
			},
		);
		self.request_preview_refresh();
	}

	/// Add the shown composition as the top layer of `outer`, then open `outer`
	/// with the new layer selected.
	fn nest_shown_composition(&mut self, outer: CompositionId) {
		let Some(inner) = self.active_composition else {
			return;
		};
		if !self.project.can_nest(outer, inner) {
			self.show_toast(Icon::Close, "That would nest the composition in itself");
			return;
		}
		let Some((name, duration)) = self
			.project
			.composition(&inner)
			.map(|comp| (comp.name().to_string(), comp.duration()))
		else {
			return;
		};
		let node = self.project.create_node();
		let Some(comp) = self.project.composition_mut(&outer) else {
			return;
		};
		comp.insert_track(0);
		let mut layer = nade_domain::Instance::new(InstanceId::new(0), node, &name, 0.0, duration);
		layer.set_content(InstanceContent::Composition(inner));
		let layer = comp.insert_instance(layer, Some(0));
		comp.compact_tracks();
		let outer_name = comp.name().to_string();
		self.finish_layer_edit(outer, Some(layer));
		self.show_toast(Icon::Comp, format!("Added “{name}” to “{outer_name}”"));
	}

	/// Show the composition the selected comp layer plays (AE: double-click).
	fn open_nested_composition(&mut self) {
		if let Some(id @ ObjectId::Instance { .. }) = self.project_pane.selected_id {
			let target = self.project_pane.open(&self.project, id);
			self.apply_selection_consequences(target);
		}
	}

	fn apply_composition_setting(&mut self, msg: InspectorMessage) {
		let Some(comp) = self.active_composition.and_then(|id| self.project.composition_mut(&id)) else {
			return;
		};
		match msg {
			InspectorMessage::SetCompositionDuration(seconds) => comp.set_duration(seconds),
			InspectorMessage::FitCompositionToLayers => {
				let end = comp.content_end();
				if end > 0.0 {
					comp.set_duration(end);
				}
			}
			InspectorMessage::SetCompositionBackground([r, g, b]) => comp.set_background([r, g, b, 1.0]),
			_ => return,
		}
		// 尺を縮めたら再生ヘッドを範囲内に戻す
		let duration = self.composition_duration();
		if self.current_model.preview.time > duration {
			self.seek_to(duration);
		} else {
			self.request_preview_refresh();
		}
	}

	fn inspector_target(&self) -> nade_inspector_panel::InspectorTarget<'_> {
		use nade_inspector_panel::{InspectorTarget, LayerTarget};

		match self.project_pane.selected_id {
			Some(ObjectId::Instance { composition, instance }) => {
				let Some(obj) = self
					.project
					.composition(&composition)
					.and_then(|comp| comp.get(instance))
				else {
					return InspectorTarget::Empty;
				};
				let comp = self.project.composition(&composition).expect("layer found above");
				let mut candidates: Vec<&nade_domain::Instance> = comp
					.all_objects()
					.filter(|other| comp.can_parent(instance, other.id()))
					.collect();
				candidates.sort_by_key(|other| (other.track_index(), other.id()));
				let parents = std::iter::once(nade_inspector_panel::ParentChoice::none())
					.chain(candidates.into_iter().map(|other| nade_inspector_panel::ParentChoice {
						id: Some(other.id()),
						name: format!("{}. {}", other.track_index() + 1, other.name()),
					}))
					.collect();
				let nested = obj
					.content()
					.as_composition()
					.and_then(|id| self.project.composition(&id))
					.map(|nested| nested.name());
				let solid = obj.content().as_solid().and_then(|source| source.asset).and_then(|id| {
					let asset = self.project.asset(id)?;
					Some(nade_inspector_panel::SolidAsset {
						name: &asset.name,
						layers: self.project.solid_usage(id),
					})
				});
				InspectorTarget::Layer(LayerTarget {
					instance: obj,
					time: self.current_model.preview.time,
					label: nade_constants::style::label_color(obj.track_index()),
					fps: self.composition_fps(),
					parents,
					nested,
					solid,
					text_selection: self.inline_text_selection(instance),
				})
			}
			// 選択が無くても、開いているコンポの設定を出す
			Some(ObjectId::Composition(_)) | None => {
				let Some(id) = self.active_composition else {
					return InspectorTarget::Empty;
				};
				let Some(comp) = self.project.composition(&id) else {
					return InspectorTarget::Empty;
				};
				InspectorTarget::Composition {
					summary: nade_core::CompositionSummary {
						name: comp.name(),
						width: comp.width(),
						height: comp.height(),
						fps: comp.fps(),
						duration: comp.duration(),
					},
					layers: comp.len(),
					background: comp.background(),
					nest_targets: {
						let mut targets: Vec<_> = self
							.project
							.compositions()
							.into_iter()
							.filter(|outer| *outer != id && self.project.can_nest(*outer, id))
							.filter_map(|outer| {
								let name = self.project.composition(&outer)?.name().to_string();
								Some(nade_inspector_panel::CompositionChoice { id: outer, name })
							})
							.collect();
						targets.sort_by_key(|choice| choice.id.value());
						targets
					},
				}
			}
		}
	}

	fn apply_assets_message(&mut self, msg: AssetBrowserMessage) -> Task<Message> {
		// メディアの行を押したら、そのままタイムラインへドラッグできるよう構えておく
		if let AssetBrowserMessage::Select(id) = msg
			&& self.project.asset(id).is_some_and(|asset| asset.kind().is_footage())
		{
			let origin = last_cursor();
			self.asset_drag = Some(AssetDrag {
				asset: id,
				origin,
				position: origin,
				active: false,
			});
			set_pointer_tracking(true);
		}
		let requests = self.asset_browser.apply(&self.project, msg);
		self.run_asset_requests(requests)
	}

	/// Performs the app-level work the asset browser asked for, in order.
	fn run_asset_requests(&mut self, requests: impl IntoIterator<Item = AssetBrowserRequest>) -> Task<Message> {
		let tasks: Vec<Task<Message>> = requests
			.into_iter()
			.map(|request| match request {
				AssetBrowserRequest::ImportMedia => Self::pick_media_file(),
				AssetBrowserRequest::NewFolder => {
					self.create_asset_folder();
					Task::none()
				}
				AssetBrowserRequest::AddToTimeline => {
					self.add_selected_asset_to_timeline();
					Task::none()
				}
				AssetBrowserRequest::FocusRename => {
					let id = nade_asset_browser::rename_input_id();
					iced::widget::operation::focus(id.clone()).chain(iced::widget::operation::select_all(id))
				}
				AssetBrowserRequest::Rename { id, name } => {
					if let Some(asset) = self.project.asset_mut(id) {
						asset.name = name;
					}
					Task::none()
				}
			})
			.collect();
		Task::batch(tasks)
	}

	fn pick_media_file() -> Task<Message> {
		Task::perform(
			async {
				let Some(handles) = rfd::AsyncFileDialog::new()
					.set_title("Import Media")
					.add_filter(
						"Media",
						&[
							"png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "mov", "mp4", "mkv", "avi",
							"webm", "m4v", "mp3", "wav", "flac", "aac", "ogg", "m4a",
						],
					)
					.pick_files()
					.await
				else {
					return Vec::new();
				};
				handles.into_iter().map(|handle| handle.path().to_path_buf()).collect()
			},
			Message::MediaPicked,
		)
	}

	/// Shows the file as an importing row right away and probes it in the
	/// background; [`Message::MediaProbed`] finishes the import.
	fn start_import(&mut self, path: PathBuf) -> Task<Message> {
		let Some(ticket) = self.asset_browser.begin_import(&self.project, &path, self.now) else {
			self.show_toast(Icon::Close, "Unsupported file type");
			return Task::none();
		};
		// ffprobe はブロッキングなので UI スレッドの外で回す
		Task::perform(
			async move {
				let info = nade_media::probe(&path).map_err(|error| format!("{error:#}"));
				(path, info)
			},
			move |(path, info)| Message::MediaProbed(ticket, path, info),
		)
	}

	fn import_media_path(&mut self, path: PathBuf, info: Result<MediaInfo, String>, parent: Option<AssetId>) {
		let name = path
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_default();
		let info = match info {
			Ok(info) => info,
			Err(error) => {
				log::warn!("Failed to read media {}: {error}", path.display());
				self.show_toast(Icon::Close, format!("Couldn’t read “{name}”"));
				return;
			}
		};
		match self.project.import_media(&path, parent) {
			Some(id) => {
				if let Some(asset) = self.project.asset_mut(id) {
					asset.media_info = Some(info);
				}
				if let Some(parent_id) = parent {
					self.asset_browser.expanded_ids.insert(parent_id);
				}
				self.asset_browser.selected_id = Some(id);
				log::info!("Imported media: {} ({info:?})", path.display());
				self.show_toast(Icon::Import, format!("Imported “{name}”"));
			}
			None => {
				log::warn!("Unsupported media type: {}", path.display());
				self.show_toast(Icon::Close, "Unsupported media type");
			}
		}
	}

	fn create_asset_folder(&mut self) {
		let parent = self.asset_browser.import_parent(&self.project);
		let name = unique_asset_folder_name(&self.project, parent);
		let id = self.project.create_folder(name, parent);
		if let Some(parent_id) = parent {
			self.asset_browser.expanded_ids.insert(parent_id);
		}
		self.asset_browser.selected_id = Some(id);
		self.asset_browser.expanded_ids.insert(id);
	}

	/// Placement of the dragged asset under the pointer: the track there when
	/// it is free for the clip's span, otherwise a new track opened there.
	fn asset_drop(&self, drag: &AssetDrag) -> Option<AssetDrop> {
		let slot = self.timeline.state.drop_slot(&self.timeline.model)?;
		let composition = self.active_composition.and_then(|id| self.project.composition(&id))?;
		let fps = self.composition_fps().max(1.0);
		let start = (slot.time * fps).round() / fps;
		let duration = self.asset_clip_duration(drag.asset, start)?;
		// 最後のトラックより下は、そのまま新しいトラックになる
		let insert =
			slot.lane < self.timeline.model.tracks.len() && !composition.is_track_free_at(slot.lane, start, duration);
		Some(AssetDrop {
			start,
			duration,
			placement: TrackPlacement {
				track: slot.lane,
				insert,
			},
		})
	}

	/// Ends an asset press: a drag released over the timeline inserts the asset.
	fn finish_asset_drag(&mut self) {
		set_pointer_tracking(false);
		let Some(drag) = self.asset_drag.take() else {
			return;
		};
		if !drag.active {
			return;
		}
		if let Some(drop) = self.asset_drop(&drag) {
			self.add_asset_to_timeline(drag.asset, drop.start, Some(drop.placement));
		}
	}

	fn cancel_asset_drag(&mut self) {
		set_pointer_tracking(false);
		self.asset_drag = None;
	}

	fn add_selected_asset_to_timeline(&mut self) {
		if let Some(id) = self.asset_browser.selected_id {
			self.add_asset_to_timeline(id, self.current_model.preview.time, None);
		}
	}

	/// Media kind and clip length of a media asset placed on the timeline.
	fn asset_clip(&self, id: AssetId) -> Option<(MediaKind, f32)> {
		let asset = self.project.asset(id)?;
		let info = asset.media_info?;
		let kind = match asset.kind() {
			AssetType::Image => MediaKind::Image,
			// 動画の音声のみ・映像のみのファイルにも対応する
			AssetType::Video if !info.has_video => MediaKind::Audio,
			AssetType::Video => MediaKind::Video,
			AssetType::Audio => MediaKind::Audio,
			_ => return None,
		};
		let duration = match kind {
			MediaKind::Image => 5.0,
			MediaKind::Video | MediaKind::Audio => info.duration.unwrap_or(5.0),
		}
		.max(1.0 / self.composition_fps().max(1.0));
		Some((kind, duration))
	}

	/// Clip length of a footage asset placed on the timeline at `start`. A solid runs from
	/// `start` to the end of the open composition, so placing it never lengthens the composition.
	fn asset_clip_duration(&self, id: AssetId, start: f32) -> Option<f32> {
		match self.project.asset(id)?.kind() {
			AssetType::Solid => {
				let composition = self.active_composition.and_then(|id| self.project.composition(&id))?;
				Some((composition.duration() - start).max(1.0 / self.composition_fps().max(1.0)))
			}
			_ => self.asset_clip(id).map(|(_, duration)| duration),
		}
	}

	/// Adds a footage asset (media or solid) as a layer starting at `start_time`.
	///
	/// `placement` puts it on a given track (opening a new one there first
	/// when asked); without it the first free track is used.
	fn add_asset_to_timeline(&mut self, id: AssetId, start_time: f32, placement: Option<TrackPlacement>) {
		let Some(asset) = self.project.asset(id) else {
			return;
		};
		if !asset.kind().is_footage() {
			log::debug!("Add to timeline ignored for non-footage asset");
			return;
		}
		let name = asset.name.clone();
		let Some(composition_id) = self.active_composition else {
			self.show_toast(Icon::Close, "Open a composition first");
			return;
		};
		let (content, duration) = if asset.kind() == AssetType::Solid {
			let (Some(content), Some(duration)) =
				(self.project.solid_content(id), self.asset_clip_duration(id, start_time))
			else {
				self.show_toast(Icon::Close, format!("“{name}” has no solid settings"));
				return;
			};
			(content, duration)
		} else {
			let (Some(path), Some(info), Some((kind, duration))) =
				(asset.source_path.clone(), asset.media_info, self.asset_clip(id))
			else {
				self.show_toast(Icon::Close, format!("“{name}” has no media file"));
				return;
			};
			let source = MediaSource {
				asset: id,
				kind,
				path,
				info,
			};
			(InstanceContent::Media(source), duration)
		};

		let node_id = self.project.create_node();
		let Some(comp) = self.project.composition_mut(&composition_id) else {
			return;
		};
		let (comp_width, comp_height) = (comp.width() as f32, comp.height() as f32);
		let instance = match placement {
			Some(placement) => {
				if placement.insert {
					comp.insert_track(placement.track);
				}
				comp.add_instance_on_track(node_id, name.clone(), start_time, duration, placement.track)
			}
			None => comp.add_instance_at(node_id, name.clone(), start_time, duration),
		};
		// コンポより大きい素材はフレームに収まるよう縮小する（平面は設定した大きさのまま置く）
		if let Some(source) = content.as_media() {
			let [width, height] = source.size();
			if width > 0.0 && height > 0.0 {
				let fit = (comp_width / width).min(comp_height / height).min(1.0);
				instance.transform.scale = [fit, fit, 1.0];
			}
		}
		instance.set_content(content);
		let instance_id = instance.id();
		// 素材がコンポの尺を越えるなら尺を伸ばす
		let end = start_time + duration;
		if end > comp.duration() {
			comp.set_duration(end);
		}

		self.rebuild_timeline_for_composition(composition_id);
		self.project_pane.expanded_ids.insert(composition_id);
		self.select_object(ObjectId::Instance {
			composition: composition_id,
			instance: instance_id,
		});
		self.request_preview_refresh();
		log::info!("Added `{name}` to timeline at {start_time:.2}s");
		self.show_toast(Icon::Insert, format!("Added “{name}” to the timeline"));
	}

	// -------------------------------------------------------------------------
	// 字幕取り込み
	// -------------------------------------------------------------------------

	/// 字幕ファイルを選ぶ（`as_clips` ならキューごとのクリップとして取り込む）。
	fn pick_subtitle_file(as_clips: bool) -> Task<Message> {
		Task::perform(
			async move {
				rfd::AsyncFileDialog::new()
					.set_title(if as_clips {
						"Import Subtitles as Clips"
					} else {
						"Import Subtitles"
					})
					.add_filter("SubRip Subtitles", &["srt"])
					.pick_file()
					.await
					.map(|handle| handle.path().to_path_buf())
			},
			move |path| Message::SrtPicked { as_clips, path },
		)
	}

	/// Reads `path` and imports its cues into the open composition.
	///
	/// The whole import is one undo step; the new layer (or the first new clip) is selected
	/// afterwards.
	fn import_subtitles(&mut self, path: PathBuf, as_clips: bool) {
		let Some(composition_id) = self.active_composition else {
			self.show_toast(Icon::Close, "Open a composition first");
			return;
		};
		let cues = match std::fs::read_to_string(&path) {
			Ok(text) => nade_typography::parse_srt(&text),
			Err(error) => {
				log::error!("Subtitle import failed for {}: {error}", path.display());
				self.show_toast(Icon::Close, "Could not read the subtitle file");
				return;
			}
		};
		if cues.is_empty() {
			self.show_toast(Icon::Close, "No subtitle cues found");
			return;
		}

		// 取り込み全体で 1 ステップの取り消しになるよう、レイヤーを追加する前に記録する
		self.history.checkpoint(&self.project);
		let imported = if as_clips {
			import_srt_as_clips(&mut self.project, composition_id, &cues)
		} else {
			import_srt_as_track(&mut self.project, composition_id, &cues)
		};
		let Some(imported) = imported else {
			self.show_toast(Icon::Close, "No subtitle cues found");
			return;
		};

		self.rebuild_timeline_for_composition(composition_id);
		self.project_pane.expanded_ids.insert(composition_id);
		self.select_object(ObjectId::Instance {
			composition: composition_id,
			instance: imported.first,
		});
		self.request_preview_refresh();
		log::info!(
			"Imported {} subtitle cue(s) from {} as {}",
			imported.count,
			path.display(),
			if as_clips { "clips" } else { "one layer" }
		);
		self.show_toast(
			Icon::Insert,
			format!(
				"Imported {} subtitle cue{}",
				imported.count,
				if imported.count == 1 { "" } else { "s" }
			),
		);
	}

	/// コンポジションと同じ大きさの平面レイヤーを追加する
	fn add_solid_layer(&mut self) {
		let Some(composition_id) = self.active_composition else {
			self.show_toast(Icon::Close, "Open a composition first");
			return;
		};
		let Some(comp) = self.project.composition(&composition_id) else {
			return;
		};
		let color = nade_constants::style::label_color(comp.len());
		let settings = SolidSettings::new(
			comp.width() as f32,
			comp.height() as f32,
			[color.r, color.g, color.b, 1.0],
		);
		let duration = comp.duration();
		// 平面はプロジェクトの「Solids」フォルダのアセットになり、レイヤーはそれを再生する
		let name = self.project.next_solid_name();
		let asset = self.project.create_solid(name.clone(), settings);
		let Some(content) = self.project.solid_content(asset) else {
			return;
		};
		let node_id = self.project.create_node();
		let Some(comp) = self.project.composition_mut(&composition_id) else {
			return;
		};
		let instance = comp.add_instance_at(node_id, name.clone(), 0.0, duration);
		instance.set_content(content);
		let instance_id = instance.id();

		self.rebuild_timeline_for_composition(composition_id);
		self.project_pane.expanded_ids.insert(composition_id);
		self.select_object(ObjectId::Instance {
			composition: composition_id,
			instance: instance_id,
		});
		self.request_preview_refresh();
		self.show_toast(Icon::LayerSolid, format!("Added solid “{name}”"));
	}

	pub(super) fn view(&self) -> Element<'_, Message> {
		let panel_view = self.panel_system.view(|_, content| self.view_panel_content(content));

		let composition = self.active_composition.and_then(|id| self.project.composition(&id));

		let mut chrome = column![];
		if TITLE_BAR_HEIGHT > 0.0 {
			chrome = chrome.push(shell::title_bar::view(
				self.project.name(),
				composition.map(|comp| comp.name()),
				self.menu
					.map(|open| open.kind)
					.filter(|kind| *kind != MenuKind::Context),
			));
		}

		let breathing = self.now.saturating_duration_since(self.started).as_secs_f32() * std::f32::consts::TAU * 0.6;
		let pulse = breathing.sin() * 0.5 + 0.5;

		let chrome = chrome
			.push(shell::toolbar::view(shell::toolbar::ToolbarState {
				tool: self.tool,
				tool_pill: self.tool_pill.interpolate_with(|value| value, self.now),
			}))
			.push(
				container(panel_view.map(Message::PanelSystem))
					.padding([0.0, SHELL_GUTTER])
					.width(Length::Fill)
					.height(Length::Fill),
			)
			.push(shell::status_bar::view(shell::status_bar::StatusInfo {
				playing: self.current_model.preview.is_playing,
				export: self.export.as_ref().map(ExportTask::progress),
				pulse,
				render_fps: self.render_fps,
				composition: composition.map(|comp| nade_core::CompositionSummary {
					name: comp.name(),
					width: comp.width(),
					height: comp.height(),
					fps: comp.fps(),
					duration: comp.duration(),
				}),
			}));

		let base = container(chrome)
			.width(Length::Fill)
			.height(Length::Fill)
			.style(nade_constants::widgets::window);

		let mut layers = stack![base].width(Length::Fill).height(Length::Fill);
		if let Some(toast) = self.toast.as_ref().filter(|toast| toast.is_active(self.now)) {
			layers = layers.push(shell::toast::view(toast, self.now, STATUS_BAR_HEIGHT + 18.0));
		}
		if let Some(drag) = self.asset_drag.filter(|drag| drag.active)
			&& let Some(asset) = self.project.asset(drag.asset)
		{
			// ポインタの右下に、掴んでいる行を浮かべる
			layers = layers.push(
				container(nade_asset_browser::drag_ghost(&asset.name, asset.kind()))
					.padding(iced::Padding {
						top: drag.position.y + 6.0,
						left: drag.position.x + 10.0,
						..iced::Padding::ZERO
					})
					.width(Length::Fill)
					.height(Length::Fill),
			);
		}
		if let Some(open) = self.menu {
			let entries = self.menu_entries(open.kind);
			let position = menu::clamp_position(open.position, menu::panel_size(&entries), self.window_size);
			layers = layers.push(menu::overlay(entries, position));
		}
		layers.into()
	}

	fn view_panel_content<'a>(
		&'a self,
		content: &PanelContent,
	) -> Element<'a, PanelSystemMessage<PanelContent, AppPanelMessage>> {
		match content {
			PanelContent::Timeline => panels::timeline::view(panels::timeline::TimelineProps {
				state: &self.timeline.state,
				model: &self.timeline.model,
				current_time: self.current_model.preview.time,
				fps: self.composition_fps(),
				duration: self.composition_duration(),
				keyframes: self.clip_keyframes(),
				work_area: self.work_area(),
				drop_preview: self
					.asset_drag
					.filter(|drag| drag.active)
					.and_then(|drag| self.asset_drop(&drag))
					.map(|drop| DropPreview {
						lane: drop.placement.track,
						start: drop.start,
						duration: drop.duration,
						insert: drop.placement.insert,
					}),
			}),
			PanelContent::CurveEditor => panels::curve_editor::view(
				&self.curve_editor,
				self.selected_transform_animation(),
				self.current_model.preview.time,
			),
			PanelContent::MainPreview => panels::preview::view(self.viewer_props()),
			PanelContent::Inspector => panels::inspector::view(self.inspector_target(), &self.inspector_ui, self.now),
			PanelContent::Project => panels::browser::view(&self.project, &self.project_pane),
			PanelContent::Assets => panels::assets::view(&self.project, &self.asset_browser, self.now),
		}
	}

	pub(super) fn subscription(&self) -> Subscription<Message> {
		let render_subscription = Subscription::run_with(
			RenderConnection(self.render_rx.clone(), self.render_shutdown_rx.clone()),
			build_render_stream,
		);

		let events = iced::event::listen_with(on_window_event);

		// Only subscribe while something needs time-based updates; idle has no timer.
		let needs_tick = self.current_model.preview.is_playing || self.is_ui_animating() || self.export.is_some();
		#[cfg(debug_assertions)]
		let needs_tick = needs_tick || self.capture.as_ref().is_some_and(|capture| capture.is_pending());
		let tick = if needs_tick {
			iced::time::every(std::time::Duration::from_millis(16)).map(|_| Message::Tick)
		} else {
			Subscription::none()
		};
		let close = iced::window::close_requests().map(Message::CloseRequested);
		#[cfg(target_os = "macos")]
		let native_menu = Subscription::run(shell::native_menu::events);
		#[cfg(not(target_os = "macos"))]
		let native_menu = Subscription::none();

		Subscription::batch([render_subscription, events, tick, close, native_menu])
	}
}

/// Text the inspector editor shows for `document` at `time`: a source text key holds the
/// text from its time on, so the editor always shows what the layer renders.
fn editor_text(document: &nade_typography::TextDocument, time: f32) -> String {
	document
		.source_text
		.evaluate_at(time, &document.text, &document.spans)
		.0
		.to_string()
}

// =============================================================================
// 字幕取り込み
// =============================================================================

/// Lower third of the frame: imported subtitles sit this far below its center (36 % of the
/// composition height).
const SUBTITLE_POSITION_Y: f32 = 0.36;
/// Safe-area width of the subtitle box (84 % of the frame).
const SUBTITLE_BOX_WIDTH: f32 = 0.84;
/// Safe-area height of the subtitle box (22 % of the frame, about two lines).
const SUBTITLE_BOX_HEIGHT: f32 = 0.22;
/// Smallest subtitle box sides, so tiny compositions still get a usable box.
const MIN_SUBTITLE_BOX: [f32; 2] = [100.0, 60.0];

/// What an SRT import added to a composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SubtitleImport {
	/// Layer to select afterwards (the only layer in track mode, the first clip otherwise).
	first: InstanceId,
	/// Number of imported cues.
	count: usize,
}

/// Where imported subtitles sit: centered horizontally, in the lower third.
fn subtitle_position(comp: &Composition) -> [f32; 3] {
	[0.0, comp.height() as f32 * SUBTITLE_POSITION_Y, 0.0]
}

/// The box imported subtitles wrap in: safe-area wide, tall enough for two lines, with the
/// overflow left visible so a long cue is never clipped.
fn subtitle_box_mode(comp: &Composition) -> BoxMode {
	BoxMode::Area {
		width: (comp.width() as f32 * SUBTITLE_BOX_WIDTH).max(MIN_SUBTITLE_BOX[0]),
		height: (comp.height() as f32 * SUBTITLE_BOX_HEIGHT).max(MIN_SUBTITLE_BOX[1]),
		overflow: OverflowMode::Visible,
	}
}

/// Imports `cues` as one text layer: its Source Text holds every cue as a Hold key and the
/// gaps stay blank.
///
/// The layer gets the importer's subtitle look, is placed in the lower third and opens a
/// new front-most track, so the subtitles sit above the picture.
fn import_srt_as_track(
	project: &mut Project,
	composition_id: CompositionId,
	cues: &[SubtitleCue],
) -> Option<SubtitleImport> {
	let (start, duration, mut document) = cues_to_source_text_document(cues)?;
	let node_id = project.create_node();
	let comp = project.composition_mut(&composition_id)?;
	let position = subtitle_position(comp);
	document.paragraph.box_mode = subtitle_box_mode(comp);
	let name = unique_layer_name(comp, "Subtitles");
	comp.insert_track(0);
	let instance = comp.add_instance_on_track(node_id, name, start, duration, 0);
	instance.transform_mut().position = position;
	instance.set_content(InstanceContent::from_text_document(document));
	let first = instance.id();
	if start + duration > comp.duration() {
		comp.set_duration(start + duration);
	}
	Some(SubtitleImport {
		first,
		count: cues.len(),
	})
}

/// Imports `cues` as one text clip per cue, all on one shared subtitle track (cues that
/// overlap in time spill onto the next free track instead of covering each other).
fn import_srt_as_clips(
	project: &mut Project,
	composition_id: CompositionId,
	cues: &[SubtitleCue],
) -> Option<SubtitleImport> {
	let clips = cues_to_clips(cues);
	if clips.is_empty() {
		return None;
	}
	let node_ids: Vec<NodeId> = clips.iter().map(|_| project.create_node()).collect();
	let comp = project.composition_mut(&composition_id)?;
	let position = subtitle_position(comp);
	let box_mode = subtitle_box_mode(comp);
	let mut existing: Vec<String> = comp.all_objects().map(|layer| layer.name().to_string()).collect();
	comp.insert_track(0);
	let mut first = None;
	let mut end: f32 = 0.0;
	for (clip, node_id) in clips.iter().zip(node_ids) {
		let name = unique_numbered_name(&clip.name, &existing);
		existing.push(name.clone());
		let mut document = clip.document.clone();
		document.paragraph.box_mode = box_mode;
		let instance = comp.add_instance_on_track(node_id, name, clip.start_time, clip.duration, 0);
		instance.transform_mut().position = position;
		instance.set_content(InstanceContent::from_text_document(document));
		first.get_or_insert(instance.id());
		end = end.max(clip.start_time + clip.duration);
	}
	let first = first?;
	if end > comp.duration() {
		comp.set_duration(end);
	}
	Some(SubtitleImport {
		first,
		count: clips.len(),
	})
}

/// `base`, numbered so it does not clash with the layers already in `comp`.
fn unique_layer_name(comp: &Composition, base: &str) -> String {
	let existing: Vec<String> = comp.all_objects().map(|layer| layer.name().to_string()).collect();
	unique_numbered_name(base, &existing)
}

/// `#RRGGBB` / `RRGGBB` / `#RGB` → linear 0..1 RGB.
/// Apply an inspector edit to effect `id` of `layer`. Returns the toast to
/// show and the time to jump to, if any.
fn unique_composition_name(project: &Project) -> String {
	let existing: Vec<String> = project
		.compositions()
		.iter()
		.filter_map(|id| project.composition(id).map(|comp| comp.name().to_string()))
		.collect();

	unique_numbered_name("Composition", &existing)
}

fn unique_object_name(project: &Project, composition_id: CompositionId) -> String {
	let existing: Vec<String> = project
		.composition(&composition_id)
		.map(|comp| comp.all_objects().map(|obj| obj.name().to_string()).collect())
		.unwrap_or_default();

	unique_numbered_name("Text", &existing)
}

fn unique_asset_folder_name(project: &Project, parent: Option<AssetId>) -> String {
	let existing: Vec<String> = project
		.assets()
		.iter()
		.filter_map(|id| project.asset(*id))
		.filter(|asset| asset.parent == parent && asset.kind() == AssetType::Folder)
		.map(|asset| asset.name.clone())
		.collect();

	unique_numbered_name("New Folder", &existing)
}

fn unique_numbered_name(base: &str, existing: &[String]) -> String {
	if !existing.iter().any(|name| name == base) {
		return base.to_string();
	}

	for index in 2.. {
		let candidate = format!("{base} {index}");
		if !existing.iter().any(|name| name == &candidate) {
			return candidate;
		}
	}

	unreachable!()
}

#[cfg(test)]
mod tests {
	use super::{
		EditCommand, Message, TransportMessage, import_srt_as_clips, import_srt_as_track, on_window_event, shortcut,
		subtitle_box_mode, subtitle_position,
	};
	use crate::history::History;
	use iced::keyboard::{Key, Modifiers};
	use nade_core::CompositionId;
	use nade_domain::{Instance, Project};
	use nade_typography::{BoxMode, OverflowMode, SubtitleCue, parse_srt};

	fn key_event(key: &str, modifiers: Modifiers) -> iced::Event {
		iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
			key: Key::Character(key.into()),
			modified_key: Key::Character(key.into()),
			physical_key: iced::keyboard::key::Physical::Unidentified(iced::keyboard::key::NativeCode::Unidentified),
			location: iced::keyboard::Location::Standard,
			modifiers,
			text: Some(key.into()),
			repeat: false,
		})
	}

	/// Uncaptured keys reach `update` as raw input (it decides between inline text editing and
	/// shortcuts); keys a widget captured never do. IME events follow the same rule.
	#[test]
	fn key_presses_are_routed_through_update() {
		let window = iced::window::Id::unique();
		match on_window_event(key_event("v", Modifiers::empty()), iced::event::Status::Ignored, window) {
			Some(Message::KeyPressed(input)) => {
				assert_eq!(input.key, Key::Character("v".into()));
				assert_eq!(input.text.as_deref(), Some("v"));
			}
			other => panic!("expected KeyPressed, got {other:?}"),
		}
		assert!(
			on_window_event(
				key_event("v", Modifiers::empty()),
				iced::event::Status::Captured,
				window
			)
			.is_none()
		);
		assert!(matches!(
			on_window_event(
				iced::Event::InputMethod(iced::advanced::input_method::Event::Commit("あ".into())),
				iced::event::Status::Ignored,
				window
			),
			Some(Message::InputMethod(_))
		));
	}

	/// IME events a focused widget (an Inspector text field) captured never reach the canvas
	/// text, so a commit is never inserted twice.
	#[test]
	fn captured_input_method_events_are_ignored() {
		use iced::advanced::input_method::Event as Ime;
		let window = iced::window::Id::unique();
		for event in [
			Ime::Opened,
			Ime::Preedit("か".into(), Some(0..3)),
			Ime::Commit("あ".into()),
			Ime::Closed,
		] {
			assert!(
				on_window_event(
					iced::Event::InputMethod(event.clone()),
					iced::event::Status::Captured,
					window
				)
				.is_none(),
				"{event:?}"
			);
			assert!(matches!(
				on_window_event(iced::Event::InputMethod(event), iced::event::Status::Ignored, window),
				Some(Message::InputMethod(_))
			));
		}
	}

	/// Inline editing ends once the Source Text is keyed, the playhead leaves the layer or
	/// playback starts.
	#[test]
	fn inline_text_editing_needs_a_static_visible_paused_layer() {
		use super::inline_text_editable;
		use nade_core::{InstanceId, NodeId};
		use nade_domain::InstanceContent;

		let mut layer = Instance::new(InstanceId::new(0), NodeId::new(0), "Title", 1.0, 4.0);
		layer.set_content(InstanceContent::text("Hi"));
		assert!(inline_text_editable(&layer, 1.0, false));
		assert!(inline_text_editable(&layer, 4.9, false));

		// Playback.
		assert!(!inline_text_editable(&layer, 2.0, true));
		// Outside the layer's time span.
		assert!(!inline_text_editable(&layer, 0.5, false));
		assert!(!inline_text_editable(&layer, 5.0, false));
		// Keyed Source Text.
		layer
			.content_mut()
			.text_document_mut()
			.expect("text layer")
			.source_text
			.add_key(2.0, "Bye", Vec::new());
		assert!(!inline_text_editable(&layer, 2.0, false));
		// Not a text layer.
		let solid = Instance::new(InstanceId::new(1), NodeId::new(0), "Solid", 0.0, 4.0);
		assert!(!inline_text_editable(&solid, 1.0, false));
	}

	/// Typing into Inspector fields stops the canvas from asking for the IME: fields that
	/// replace the canvas session end it, fields that act on its selection only pause the IME.
	#[test]
	fn inspector_text_fields_release_the_canvas_ime() {
		use super::{InspectorTextFocus, inspector_text_focus};
		use nade_inspector_panel::{InspectorMessage, TextEdit};

		let ends = Some(InspectorTextFocus::EndsInlineEdit);
		let suspends = Some(InspectorTextFocus::SuspendsIme);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::EditorAction(
				iced::widget::text_editor::Action::SelectAll
			))),
			ends
		);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::EditorAction(
				iced::widget::text_editor::Action::Scroll { lines: 1 }
			))),
			None,
			"scrolling over the editor does not focus it"
		);
		assert_eq!(inspector_text_focus(&InspectorMessage::Rename("A".into())), ends);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::SetFontSearch("rub".into()))),
			suspends
		);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::HexEdited("ff".into())),
			suspends
		);
		assert_eq!(
			inspector_text_focus(&InspectorMessage::Text(TextEdit::SetFontSize(12.0))),
			None
		);
	}

	/// Caret moves and selections in the Properties content editor end a typing burst; line
	/// breaks and pastes are steps of their own; typed characters and deletions continue it.
	#[test]
	fn inspector_editor_actions_break_typing_bursts() {
		use super::editor_action_breaks_typing;
		use iced::widget::text_editor::{Action, Edit, Motion};
		use std::sync::Arc;

		let point = iced::Point::ORIGIN;
		for action in [
			Action::Move(Motion::Left),
			Action::Select(Motion::WordRight),
			Action::Click(point),
			Action::Drag(point),
			Action::SelectWord,
			Action::SelectLine,
			Action::SelectAll,
			Action::Edit(Edit::Enter),
			Action::Edit(Edit::Paste(Arc::new("pasted".to_string()))),
		] {
			assert!(editor_action_breaks_typing(&action), "{action:?}");
		}
		for action in [
			Action::Edit(Edit::Insert('a')),
			Action::Edit(Edit::Backspace),
			Action::Edit(Edit::Delete),
			Action::Scroll { lines: 1 },
		] {
			assert!(!editor_action_breaks_typing(&action), "{action:?}");
		}
	}

	fn press(key: &str, modifiers: Modifiers) -> Option<Message> {
		shortcut(&Key::Character(key.into()), modifiers)
	}

	/// A timeline key drag pins every key at the origin, so text property, source text and
	/// animator keys move with the transform keys.
	#[test]
	fn timeline_key_drag_moves_text_keys() {
		use super::move_pinned_keys;
		use nade_core::{InstanceId, NodeId};
		use nade_domain::{Instance, InstanceContent, InstanceKey, TransformProperty};
		use nade_typography::{TextAnimatorPreset, TextDocument};

		let mut layer = Instance::new(InstanceId::new(0), NodeId::new(0), "Title", 0.0, 5.0);
		let mut document = TextDocument::new("Hi");
		document.animation.font_size.add_key(1.0, 24.0);
		document.animation.font_size.add_key(3.0, 48.0);
		document.source_text.add_key(1.0, "Hello", Vec::new());
		let mut animator = TextAnimatorPreset::FadeUp.build(0);
		animator.shift_times(1.0);
		document.add_animator(animator);
		layer.set_content(InstanceContent::from_text_document(document));
		layer.toggle_key_at(TransformProperty::Opacity, 1.0);

		let pinned = layer.keys_at(1.0);
		let text_keys = pinned.iter().filter(|key| matches!(key, InstanceKey::Text(_))).count();
		assert_eq!(text_keys, 3, "font size, source text and animator key");
		assert!(pinned.iter().any(|key| matches!(
			key,
			InstanceKey::Transform {
				property: TransformProperty::Opacity,
				..
			}
		)));

		// Like the timeline drag: the pinned handles follow the pointer.
		for time in [1.5, 1.25] {
			move_pinned_keys(&mut layer, &pinned, time);
		}

		let mut times: Vec<f32> = layer.key_times().collect();
		times.sort_by(f32::total_cmp);
		times.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
		assert_eq!(times, vec![1.25, 2.0, 3.0]);

		let document = layer.content().as_text_document().expect("text layer");
		assert_eq!(document.source_text.keys[0].time, 1.25);
		assert_eq!(document.source_text.keys[0].text, "Hello");
		assert_eq!(document.animation.font_size.keys()[0].time, 1.25);
		assert_eq!(document.animators[0].selector.offset_curve.keys()[0].time, 1.25);
		assert_eq!(layer.animation.curve(TransformProperty::Opacity).keys()[0].time, 1.25);
		// Moving keys never changes their values.
		assert_eq!(document.animation.font_size.keys()[0].value, 24.0);
	}

	#[test]
	fn after_effects_shortcuts() {
		let edit = |key, modifiers| match press(key, modifiers) {
			Some(Message::Edit(command)) => Some(command),
			_ => None,
		};
		assert_eq!(edit("b", Modifiers::empty()), Some(EditCommand::WorkAreaStart));
		assert_eq!(edit("n", Modifiers::empty()), Some(EditCommand::WorkAreaEnd));
		assert_eq!(edit("[", Modifiers::empty()), Some(EditCommand::MoveInPoint));
		assert_eq!(edit("]", Modifiers::ALT), Some(EditCommand::TrimOutPoint));
		assert_eq!(
			edit("c", Modifiers::COMMAND | Modifiers::SHIFT),
			Some(EditCommand::Precompose)
		);
		assert!(matches!(
			press("k", Modifiers::empty()),
			Some(Message::Transport(TransportMessage::NextEditPoint))
		));
		assert!(matches!(
			press("y", Modifiers::empty()),
			Some(Message::Shell(crate::message::ShellMessage::SelectTool(
				nade_viewer_panel::Tool::Anchor
			)))
		));
	}

	// ---- SRT subtitle import -----------------------------------------------------------

	fn subtitle_project() -> (Project, CompositionId) {
		let mut project = Project::default();
		let id = project.create_composition("Main", 1920, 1080, 30.0);
		(project, id)
	}

	/// Two cues with a gap between them; the first one carries an inline bold tag.
	fn subtitle_cues() -> Vec<SubtitleCue> {
		parse_srt(
			"1\n00:00:01,000 --> 00:00:03,000\n<b>First</b>\n\n\
			 2\n00:00:05,000 --> 00:00:06,000\nSecond line\n",
		)
	}

	fn layer(project: &Project, id: CompositionId, instance: nade_core::InstanceId) -> &Instance {
		project
			.composition(&id)
			.expect("composition")
			.get(instance)
			.expect("layer")
	}

	/// The source text of `layer` at `time`.
	fn cue_text(layer: &Instance, time: f32) -> String {
		let document = layer.content().as_text_document().expect("text layer");
		document
			.source_text
			.evaluate_at(time, &document.text, &document.spans)
			.0
			.to_string()
	}

	/// Track mode: one layer, lower third, safe-area box, cues held by the Source Text.
	#[test]
	fn import_srt_as_track_builds_one_lower_third_layer() {
		let (mut project, id) = subtitle_project();
		let cues = subtitle_cues();
		assert_eq!(cues.len(), 2);

		let imported = import_srt_as_track(&mut project, id, &cues).expect("import");
		assert_eq!(imported.count, 2);

		let comp = project.composition(&id).expect("composition");
		assert_eq!(comp.len(), 1, "every cue lives in one layer");
		let instance = layer(&project, id, imported.first);
		assert_eq!(instance.track_index(), 0, "the subtitles get their own front track");
		assert_eq!(instance.start_time(), 1.0);
		assert_eq!(instance.duration(), 5.0);
		assert_eq!(instance.name(), "Subtitles");
		assert_eq!(instance.transform().position, subtitle_position(comp));
		// 36 % below the center: the lower third of a 1080p frame.
		assert_eq!(instance.transform().position, [0.0, 1080.0 * 0.36, 0.0]);

		let document = instance.content().as_text_document().expect("text layer");
		assert_eq!(
			document.paragraph.box_mode,
			BoxMode::Area {
				width: 1920.0 * 0.84,
				height: 1080.0 * 0.22,
				overflow: OverflowMode::Visible,
			},
			"long cues wrap inside the safe area without clipping"
		);
		assert_eq!(document.paragraph.box_mode, subtitle_box_mode(comp));
		// Clean Subtitle look.
		assert_eq!(document.default_style.font_size, 42.0);
		assert!(document.appearance.background.enabled);
		assert_eq!(document.text, "");

		// The cues hold and the gaps stay blank.
		assert_eq!(cue_text(instance, 1.5), "First");
		assert_eq!(cue_text(instance, 3.5), "");
		assert_eq!(cue_text(instance, 5.5), "Second line");
		assert_eq!(cue_text(instance, 7.0), "");
		// Inline tags became spans of the first cue.
		assert_eq!(document.source_text.keys[0].spans, cues[0].spans);
	}

	/// Clip mode: one text clip per cue, all on the shared subtitle track.
	#[test]
	fn import_srt_as_clips_places_every_cue_on_the_subtitle_track() {
		let (mut project, id) = subtitle_project();
		let cues = subtitle_cues();

		let imported = import_srt_as_clips(&mut project, id, &cues).expect("import");
		assert_eq!(imported.count, 2);

		let comp = project.composition(&id).expect("composition");
		assert_eq!(comp.len(), 2);
		let mut layers: Vec<&Instance> = comp.all_objects().collect();
		layers.sort_by(|a, b| a.start_time().total_cmp(&b.start_time()));

		assert_eq!(layers[0].id(), imported.first, "the first cue is selected");
		assert_eq!(
			layers.iter().map(|layer| layer.track_index()).collect::<Vec<_>>(),
			vec![0, 0],
			"non-overlapping cues share one track"
		);
		assert_eq!(layers[0].start_time(), 1.0);
		assert_eq!(layers[0].duration(), 2.0);
		assert_eq!(layers[0].name(), "First");
		assert_eq!(layers[1].start_time(), 5.0);
		assert_eq!(layers[1].duration(), 1.0);
		assert_eq!(layers[1].name(), "Second line");

		for instance in &layers {
			assert_eq!(instance.transform().position, subtitle_position(comp));
			let document = instance.content().as_text_document().expect("text layer");
			assert_eq!(document.paragraph.box_mode, subtitle_box_mode(comp));
			assert_eq!(document.default_style.font_size, 42.0);
		}
		assert_eq!(layers[0].content().as_text_document().expect("text").text, cues[0].text);
		assert_eq!(
			layers[1].content().as_text_document().expect("text").text,
			"Second line"
		);
	}

	/// Overlapping cues never cover each other: the later one moves to the next free track.
	#[test]
	fn overlapping_subtitle_clips_spill_onto_the_next_track() {
		let (mut project, id) = subtitle_project();
		let cues = parse_srt(
			"1\n00:00:01,000 --> 00:00:04,000\nA\n\n\
			 2\n00:00:02,000 --> 00:00:05,000\nB\n",
		);

		import_srt_as_clips(&mut project, id, &cues).expect("import");

		let comp = project.composition(&id).expect("composition");
		let mut tracks: Vec<usize> = comp.all_objects().map(|layer| layer.track_index()).collect();
		tracks.sort_unstable();
		assert_eq!(tracks, vec![0, 1]);
	}

	/// An import is a single undo step: Cmd+Z removes the whole subtitle layer / all clips.
	#[test]
	fn subtitle_imports_undo_in_one_step() {
		let cues = subtitle_cues();
		for as_clips in [false, true] {
			let (mut project, id) = subtitle_project();
			let mut history = History::new(&project);
			assert!(!history.checkpoint(&project), "a fresh project has no step");

			// What the app does: checkpoint before the layers are added, then one message.
			assert!(!history.checkpoint(&project));
			let imported = if as_clips {
				import_srt_as_clips(&mut project, id, &cues)
			} else {
				import_srt_as_track(&mut project, id, &cues)
			};
			assert!(imported.is_some());
			let layers = project.composition(&id).expect("composition").len();
			assert_eq!(layers, if as_clips { 2 } else { 1 });
			// The end-of-message checkpoint records the pre-import state as the undo step.
			assert!(history.checkpoint(&project));

			assert!(history.undo(&mut project), "clips={as_clips}");
			assert_eq!(project.composition(&id).expect("composition").len(), 0);
			assert!(history.redo(&mut project));
			assert_eq!(project.composition(&id).expect("composition").len(), layers);
		}
	}

	/// Empty input imports nothing instead of leaving an empty layer behind.
	#[test]
	fn empty_subtitle_inputs_import_nothing() {
		let (mut project, id) = subtitle_project();
		assert!(import_srt_as_track(&mut project, id, &[]).is_none());
		assert!(import_srt_as_clips(&mut project, id, &[]).is_none());
		assert_eq!(project.composition(&id).expect("composition").len(), 0);
	}
}
