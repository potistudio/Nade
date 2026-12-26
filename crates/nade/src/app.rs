//! # Nade アプリケーション
//!
//! NadeのメインUIアプリケーション実装です。

mod events;
mod helpers;
mod inspector;
mod state;

use self::events::{inline_text_editable, last_cursor, on_window_event, set_pointer_tracking, shortcut};
use self::helpers::{
	AUDIO_SEEK_SETTLE, pill_animation, unique_asset_folder_name, unique_composition_name, unique_numbered_name,
	unique_object_name,
};
use self::inspector::{InspectorTextFocus, editor_action_breaks_typing, editor_text, inspector_text_focus};
use self::state::{
	ASSET_DRAG_THRESHOLD, AssetDrag, AssetDrop, DROP_SETTLE, KeyDragSession, TimelinePanelState, TrackPlacement,
	move_pinned_keys,
};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use iced::keyboard;
use iced::time::Instant;
use iced::widget::{column, container, stack};
use iced::{Animation, Element, Length, Size, Subscription, Task};
use nade_asset_browser::{AssetBrowserMessage, AssetBrowserRequest, AssetBrowserState};
use nade_browser_panel::{ObjectId, ProjectPaneMessage, ProjectPaneState, ProjectPaneUpdate};
use nade_constants::icons::Icon;
use nade_curve_editor_panel::{CurveEditorMessage, CurveEditorState};
use nade_inspector_panel::{EditContext, InspectorMessage, apply_layer_edit};
use nade_panel_system::{PanelSystem, PanelSystemMessage};
use nade_timeline_panel::{DropPreview, TimelineClip, TimelineMessage};
use std::path::PathBuf;
use std::sync::Arc;

use nade_core::{AssetId, CompositionId, CoreEffect, FrameData, InstanceId, Model, Msg, update};
use nade_domain::{
	AssetType, Instance, InstanceContent, MediaKind, MediaSource, Project, TransformAnimation, TransformProperty,
};
use nade_media::{ImportSource, ProbedSource};
use nade_renderer::Scene;
use nade_typography::{BoxMode, Caret, OverflowMode};

use crate::history::{CoalesceKey, CoalesceKind, History};
use crate::inline_text::{InlineTextEdit, KeyInput, KeyOutcome, coalesce_kind, layout_document};
use crate::message::{
	AppPanelMessage, EditCommand, MenuMessage, Message, PreviewMessage, ShellMessage, TransportMessage, ViewerRequest,
};
use crate::panel_content::PanelContent;
use crate::panels;
use crate::services::export::ExportTask;
use crate::services::footage::Rescan;
use crate::services::render_service::{RenderConnection, build_render_stream};
use crate::services::render_worker::{RenderJob, RenderWorker};
use crate::shell::menu::{self, Entry, MenuKind, OpenMenu};
use crate::shell::{self, toast::Toast};
use crate::theme::{SHELL_GUTTER, STATUS_BAR_HEIGHT, TITLE_BAR_HEIGHT, panel_area};
use crate::workspace::Workspace;
use nade_viewer_panel::{LayerBox, Tool, ViewerState};

/// Largest exposure a composition's view accepts, in stops either way.
const MAX_EXPOSURE_STOPS: f32 = 16.0;

/// Main application state managing the UI, rendering, and project data
pub(super) struct App {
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
	/// インスペクターがアセットブラウザで選んだ素材を出すか（最後に触った選択パネルがアセットブラウザ）
	inspecting_asset: bool,
	/// この update のあとで素材をディスクに探し直す（プロジェクトを開いた・取り消しで素材の場所が戻った）
	footage_rescan_pending: Option<Rescan>,
	/// この update のあとで差し替えるファイルを尋ねる（インスペクターのボタン）
	replace_footage_requested: bool,
	/// 開いたプロジェクトの世代。開き直す前に頼んだ素材の見直しや差し替えの結果は捨てる
	project_generation: u64,
	/// 素材の見直しを頼んだ回数（結果の新旧を比べる番号）
	footage_scans: u64,
	/// アセットごとの、当てた見直しの番号（追い越された古い結果は当てない）
	footage_seen: std::collections::HashMap<AssetId, u64>,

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
	/// 出揃うのを待っているドロップ済みファイル（1 回のドロップでも 1 件ずつ届く）
	dropped_files: Vec<PathBuf>,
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
impl App {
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
			inspecting_asset: false,
			footage_rescan_pending: None,
			replace_footage_requested: false,
			project_generation: 0,
			footage_scans: 0,
			footage_seen: std::collections::HashMap::new(),
			dropped_files: Vec::new(),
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
		Task::batch(crate::devtools::scene_messages().into_iter().map(Task::done))
	}

	/// The selection of the composition or layer called `name`.
	#[cfg(debug_assertions)]
	fn dev_selection(&self, name: &str) -> Option<AppPanelMessage> {
		let project = &self.project;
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
		let layer = project.compositions().into_iter().find_map(|composition| {
			let instance = project
				.composition(&composition)?
				.all_objects()
				.find(|instance| instance.name() == name)?
				.id();
			Some(AppPanelMessage::Project(ProjectPaneMessage::Select(
				ObjectId::Instance { composition, instance },
			)))
		});
		// どちらでもなければアセットブラウザの素材
		layer.or_else(|| {
			project
				.assets()
				.into_iter()
				.find(|id| project.asset(*id).is_some_and(|asset| asset.name == name))
				.map(|id| AppPanelMessage::Assets(AssetBrowserMessage::Select(id)))
		})
	}

	fn create_sample_project() -> (Project, CompositionId, AssetId) {
		let mut project = Project::default();

		let assets = project.create_folder("Assets", None);
		project.create_asset_in(Some(assets), "Background", AssetType::Image);
		project.create_asset_in(Some(assets), "0001-0004", AssetType::Video);
		project.create_asset_in(Some(assets), "BGM", AssetType::Audio);

		let main = project.create_composition("Main Composition", 1920, 1080, 60.0);
		let scene = project.create_composition("Scene 1", 1280, 720, 30.0);

		let node_rect = project.create_node();
		let node_title = project.create_node();
		let node_badge = project.create_node();
		if let Some(comp) = project.composition_mut(&main) {
			let rect = comp.add_instance_named(node_rect, "Rectangle");
			rect.transform.position = [-120.0, 40.0, 0.0];
			rect.set_content(InstanceContent::solid(320.0, 180.0, [0.29, 0.47, 0.96, 1.0]));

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
						tracing::trace!("Skipping frame render - render worker busy");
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
		// 右クリックも押下: 押したパネルの選択がメニューとインスペクターの対象になる
		let pressed = matches!(
			message,
			Message::PanelSystem(PanelSystemMessage::FocusPointer) | Message::Menu(MenuMessage::OpenContext(_))
		);
		let mut task = self.update_message(message);
		if let Some(scope) = self.footage_rescan_pending.take() {
			task = Task::batch([task, self.rescan_footage(scope)]);
		}
		if std::mem::take(&mut self.replace_footage_requested) {
			task = Task::batch([task, self.pick_replacement()]);
		}
		// インスペクターは最後に押した選択パネル（アセットブラウザか、それ以外）の選択を出す。
		// インスペクター自身を押しても切り替えない
		if pressed {
			match self.panel_system.focused_content() {
				Some(PanelContent::Assets) => self.inspecting_asset = true,
				Some(PanelContent::Inspector) | None => {}
				Some(_) => self.inspecting_asset = false,
			}
		}
		task
	}

	fn update_message(&mut self, message: Message) -> Task<Message> {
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

			Message::WindowFocused => self.rescan_footage(Rescan::Everything),
			Message::FootageChanged(paths) => self.rescan_footage(Rescan::Paths(paths)),
			Message::FootageRescanned(found) => {
				self.apply_rescanned_footage(found);
				Task::none()
			}
			// 別のプロジェクトを開いた後に届いた結果は捨てる
			Message::ReplacementPicked(generation, asset, picked) if generation == self.project_generation => {
				self.start_replacement(asset, picked)
			}
			Message::FootageReplaced(generation, replaced) if generation == self.project_generation => {
				self.apply_replaced_footage(replaced);
				Task::none()
			}
			Message::ReplacementPicked(..) | Message::FootageReplaced(..) => Task::none(),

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
			Message::DevSelectPass(index) => {
				if let Some(id) = self.asset_browser.selected_id {
					self.asset_browser.expanded_ids.insert(id);
					self.asset_browser.selected_pass = Some((id, index));
				}
				Task::none()
			}

			#[cfg(debug_assertions)]
			Message::DevSelect(name) => match self.dev_selection(&name) {
				Some(selection) => {
					let asset = matches!(selection, AppPanelMessage::Assets(_));
					let task = self.update(Message::PanelSystem(nade_panel_system::PanelSystemMessage::AppMessage(
						selection,
					)));
					if asset {
						// アセットブラウザを押したときと同じくインスペクターに出す。押していないので、
						// 押下で構えるドラッグは要らない（離す操作が来ず、カーソルが動くと始まってしまう）
						self.inspecting_asset = true;
						self.cancel_asset_drag();
					}
					task
				}
				None => {
					tracing::warn!("devtools: nothing is called “{name}”");
					Task::none()
				}
			},

			#[cfg(debug_assertions)]
			Message::DevReplace(path) => match self.footage_asset() {
				Some(asset) => self.start_replacement(asset, vec![path]),
				None => {
					tracing::warn!("devtools: no footage to replace");
					Task::none()
				}
			},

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
							tracing::error!("Save failed: {error}");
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
				for (source, info) in files {
					let parent = self.asset_browser.import_parent(&self.project);
					self.import_source(source, info, parent);
				}
				Task::none()
			}

			Message::MediaPicked(paths) => self.start_imports(paths),

			Message::MediaProbed(ticket, probed) => {
				let (source, info) = *probed;
				// 別のプロジェクトを開いた後に届いた結果は捨てる
				if let Some(pending) = self.asset_browser.finish_import(ticket) {
					self.import_source(source, info, pending.parent);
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
				let first = self.dropped_files.is_empty();
				self.dropped_files.push(path);
				if !first {
					return Task::none();
				}
				// 複数ファイルのドロップは 1 件ずつ届くので、少し待ってからまとめて取り込む
				Task::perform(tokio::time::sleep(DROP_SETTLE), |()| Message::DroppedFilesSettled)
			}

			Message::DroppedFilesSettled => {
				let paths = std::mem::take(&mut self.dropped_files);
				self.start_imports(paths)
			}

			Message::CloseRequested(_id) => {
				if let Some(export) = self.export.take() {
					export.cancel();
				}
				if let Some(tx) = self.render_shutdown_tx.take()
					&& let Err(e) = tx.send(())
				{
					tracing::error!("App: Failed to send render shutdown: {:?}", e);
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
			ShellMessage::ReplaceFootage => self.pick_replacement(),
			ShellMessage::ReloadFootage => {
				self.show_toast(Icon::Import, "Reloading footage".to_string());
				self.rescan_footage(Rescan::Reload)
			}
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
						tracing::error!("Save failed: {error}");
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
				tracing::debug!("Toggling play/pause: {}", self.current_model.preview.is_playing);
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
				tracing::error!("Failed to open {}: {error}", path.display());
				self.show_toast(Icon::Close, "Couldn’t open the project");
				return;
			}
		};
		if self.current_model.preview.is_playing {
			self.apply_core_msg(Msg::TogglePlay);
		}
		self.project = project;
		self.history.reset(&self.project);
		self.project_generation += 1;
		self.footage_seen.clear();
		// 保存してから描き直された素材もあるので、どの素材も読み直す
		self.footage_rescan_pending = Some(Rescan::Opened);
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
		tracing::info!("Exporting “{}” to {}", composition.name(), path.display());
		// ネストしたコンポと素材の色の読み方も使えるよう、プロジェクトのコピーを渡す
		let library = nade_renderer::SceneLibrary::of(&self.project);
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
				tracing::info!("Exported {}", export.path().display());
				self.show_toast(Icon::Check, format!("Exported “{name}”"));
			}
			Err(_) if export.is_cancelled() => self.show_toast(Icon::Close, "Export cancelled"),
			Err(error) => {
				tracing::error!("Export failed: {error}");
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
				// 右クリックしたパネルへフォーカスを移す（左クリックと同じ）
				self.panel_system
					.update(PanelSystemMessage::<PanelContent, AppPanelMessage>::FocusPointer);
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
				entries.extend(menu::import_entries(shell));
				entries.push(Entry::when(
					self.footage_asset().is_some(),
					"Replace Footage…",
					"",
					shell(ShellMessage::ReplaceFootage),
				));
				entries.push(Entry::when(
					self.has_footage(),
					"Reload Footage",
					"",
					shell(ShellMessage::ReloadFootage),
				));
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
			// 素材の行: その素材の差し替えと読み直し
			MenuKind::Context if self.inspected_asset().is_some() => vec![
				Entry::item("Replace Footage…", "", shell(ShellMessage::ReplaceFootage)),
				Entry::item("Reload Footage", "", shell(ShellMessage::ReloadFootage)),
				Entry::Separator,
				Entry::item("Import Media…", "⌘I", shell(ShellMessage::ImportMedia)),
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
		// 差し替えの取り消しなどで素材の場所が戻ったかもしれない
		self.footage_rescan_pending.get_or_insert(Rescan::Everything);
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
		let mut copies = self.clipboard.clone();
		// コピーした後に差し替えた・レートを変えた素材は、今の素材で貼る
		let Some(fps) = self.project.composition(&composition).map(|comp| comp.fps()) else {
			return;
		};
		for copy in &mut copies {
			let Some(asset) = copy
				.content()
				.as_media()
				.and_then(|source| self.project.asset(source.asset))
			else {
				continue;
			};
			if let Some(footage) = asset.footage() {
				copy.play_footage(&footage, fps);
			}
			// 連番は素材のレート（コンポのままなら、貼るコンポのレート）で流す
			copy.set_sequence_rate(asset.frame_rate.unwrap_or(fps), fps);
		}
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
		// 素材をタイムラインへ置いたときなども、選んだレイヤーを出す
		self.inspecting_asset = false;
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
			tracing::debug!("Add object ignored: no composition open");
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

	/// タイムラインのクリップごとの、連番の欠けたフレームが映る区間（コンポ時間）
	fn clip_missing_frames(&self) -> std::collections::HashMap<usize, Vec<[f32; 2]>> {
		self.timeline
			.model
			.tracks
			.iter()
			.flat_map(|track| track.clips.iter())
			.filter_map(|clip| {
				let composition = self.project.composition(&clip.composition_id?)?;
				let instance = composition.get(clip.instance_id?)?;
				let source = instance.content().as_media()?;
				let sequence = source.sequence.as_ref()?;
				// 連番のレートが未設定ならコンポジションのレートで再生される
				let fps = source.info.fps.unwrap_or(composition.fps()).max(1.0);
				// 素材の先頭フレームが置かれる時刻
				let origin = instance.start_time() - instance.source_offset;
				let spans: Vec<[f32; 2]> = sequence
					.missing_indices()
					.map(|[from, to]| [origin + from as f32 / fps, origin + (to + 1) as f32 / fps])
					.filter(|[start, end]| *end > instance.start_time() && *start < instance.end_time())
					.collect();
				(!spans.is_empty()).then_some((clip.id, spans))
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
					InstanceContent::Solid { .. } => centered(
						instance
							.content()
							.as_solid([comp.width() as f32, comp.height() as f32])
							.map_or([0.0, 0.0], |(size, _)| size),
					),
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
			| InspectorMessage::SetSolidMatchesComposition(_)
			| InspectorMessage::FitToComposition
			| InspectorMessage::SetBlendMode(_)
			| InspectorMessage::SetExrLayer(_)
			| InspectorMessage::AddEffect(_)
			| InspectorMessage::RemoveAllEffects
			| InspectorMessage::Effect { .. } => self.edit_selected_layer(msg),
			InspectorMessage::SetCompositionSize { .. }
			| InspectorMessage::SetCompositionDuration(_)
			| InspectorMessage::FitCompositionToLayers
			| InspectorMessage::SetCompositionBackground(_)
			| InspectorMessage::SetCompositionView(_)
			| InspectorMessage::SetCompositionLook(_)
			| InspectorMessage::SetCompositionExposure(_) => self.apply_composition_setting(msg),
			InspectorMessage::SetFootageColorSpace(_)
			| InspectorMessage::SetFootageAlpha(_)
			| InspectorMessage::SetFootageView(_)
			| InspectorMessage::SetFootageLook(_)
			| InspectorMessage::SetFootageExposure(_) => self.apply_footage_color(msg),
			InspectorMessage::ReplaceFootage => self.replace_footage_requested = true,
			InspectorMessage::SetFootageRate(rate) => self.set_footage_rate(rate),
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
		let outcome = apply_layer_edit(obj, msg, &ctx);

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

	/// Changes how the selected media layer's asset is read; every layer made
	/// from the asset follows.
	/// The media asset picked in the asset browser, while the inspector shows it.
	fn inspected_asset(&self) -> Option<&nade_domain::Asset> {
		if !self.inspecting_asset {
			return None;
		}
		self.asset_browser
			.selected_id
			.and_then(|id| self.project.asset(id))
			.filter(|asset| asset.kind().is_media())
	}

	/// The asset whose input color the inspector edits: the one it shows, or
	/// the selected media layer's.
	fn footage_asset(&self) -> Option<AssetId> {
		if let Some(asset) = self.inspected_asset() {
			return Some(asset.id());
		}
		let Some(ObjectId::Instance { composition, instance }) = self.project_pane.selected_id else {
			return None;
		};
		self.project
			.composition(&composition)
			.and_then(|comp| comp.get(instance))
			.and_then(|layer| layer.content().as_media())
			.map(|source| source.asset)
	}

	/// Has the shown footage's image sequence play at `rate` (`None`: the
	/// composition's), its layers following.
	fn set_footage_rate(&mut self, rate: Option<f32>) {
		let Some(asset) = self.footage_asset() else {
			return;
		};
		let rate = rate.filter(|rate| rate.is_finite()).map(|rate| rate.clamp(1.0, 240.0));
		self.project.set_frame_rate(asset, rate);
		self.rebuild_timeline();
		self.request_preview_refresh();
	}

	/// Builds the timeline again after layers changed length outside it,
	/// keeping the selected layer selected.
	fn rebuild_timeline(&mut self) {
		if let Some(composition) = self.active_composition {
			let selected = self.project_pane.selected_id;
			self.open_composition(composition);
			if let Some(ObjectId::Instance { composition, instance }) = selected {
				self.sync_timeline_selection_from_object(ObjectId::Instance { composition, instance });
			}
		}
	}

	fn apply_footage_color(&mut self, msg: InspectorMessage) {
		let Some(asset) = self.footage_asset().and_then(|id| self.project.asset_mut(id)) else {
			return;
		};
		let color = &mut asset.color;
		match msg {
			InspectorMessage::SetFootageColorSpace(space) => color.space = space,
			InspectorMessage::SetFootageAlpha(alpha) => color.alpha = alpha,
			InspectorMessage::SetFootageView(transform) => {
				// 別のビューに替えても Look と露出は残す（Look はそのビューに無ければ None 扱い）
				let kept = color.view.unwrap_or_default();
				color.view = transform.map(|transform| nade_core::color::ColorView { transform, ..kept });
			}
			InspectorMessage::SetFootageLook(look) => {
				if let Some(view) = &mut color.view {
					view.look = look;
				}
			}
			InspectorMessage::SetFootageExposure(stops) if stops.is_finite() => {
				if let Some(view) = &mut color.view {
					view.exposure = stops.clamp(-MAX_EXPOSURE_STOPS, MAX_EXPOSURE_STOPS);
				}
			}
			_ => return,
		}
		self.request_preview_refresh();
	}

	fn apply_composition_setting(&mut self, msg: InspectorMessage) {
		let Some(composition) = self.active_composition else {
			return;
		};
		let Some(comp) = self.project.composition_mut(&composition) else {
			return;
		};
		match msg {
			InspectorMessage::SetCompositionSize { width, height } => {
				comp.set_size(width, height);
				// プレビューの解像度もコンポに合わせる（追従する平面は描画時に新しいサイズを使う）
				self.sync_preview_size_from_composition(composition);
			}
			InspectorMessage::SetCompositionDuration(seconds) => comp.set_duration(seconds),
			InspectorMessage::FitCompositionToLayers => {
				let end = comp.content_end();
				if end > 0.0 {
					comp.set_duration(end);
				}
			}
			InspectorMessage::SetCompositionBackground([r, g, b]) => comp.set_background([r, g, b, 1.0]),
			InspectorMessage::SetCompositionView(transform) => {
				// Look はそのビューに無ければ None として扱われるので、選び直しても残しておく
				comp.set_color_view(nade_core::color::ColorView {
					transform,
					..comp.color_view()
				});
			}
			InspectorMessage::SetCompositionLook(look) => comp.set_color_view(nade_core::color::ColorView {
				look,
				..comp.color_view()
			}),
			InspectorMessage::SetCompositionExposure(stops) if stops.is_finite() => {
				comp.set_color_view(nade_core::color::ColorView {
					exposure: stops.clamp(-MAX_EXPOSURE_STOPS, MAX_EXPOSURE_STOPS),
					..comp.color_view()
				});
			}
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
		use nade_inspector_panel::{AssetTarget, InspectorTarget, LayerTarget};

		if let Some(asset) = self.inspected_asset() {
			return InspectorTarget::Asset(AssetTarget {
				asset,
				pass: self
					.asset_browser
					.selected_pass()
					.and_then(|index| asset.exr_passes.get(index))
					.map(String::as_str),
				fps: self.composition_fps(),
				input_view_unavailable: asset
					.color
					.view
					.and_then(|view| nade_color::unavailable_reason(view.transform)),
				float: asset.source_path.as_deref().is_some_and(nade_media::decodes_as_float),
			});
		}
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
				let media_asset = obj
					.content()
					.as_media()
					.and_then(|source| self.project.asset(source.asset));
				let input_color = media_asset.map(|asset| asset.color).unwrap_or_default();
				InspectorTarget::Layer(LayerTarget {
					instance: obj,
					time: self.current_model.preview.time,
					label: nade_constants::style::label_color(obj.track_index()),
					fps: self.composition_fps(),
					frame: [comp.width() as f32, comp.height() as f32],
					parents,
					nested,
					exr_passes: obj
						.content()
						.as_media()
						.and_then(|source| self.project.asset(source.asset))
						.map_or(&[], |asset| asset.exr_passes.as_slice()),
					input_color,
					input_view_unavailable: input_color
						.view
						.and_then(|view| nade_color::unavailable_reason(view.transform)),
					footage_offline: media_asset.is_some_and(|asset| asset.offline),
					footage_float: obj
						.content()
						.as_media()
						.is_some_and(|source| nade_media::decodes_as_float(&source.path)),
					frame_rate: media_asset.and_then(|asset| asset.frame_rate),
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
					color_view: comp.color_view(),
					view_unavailable: nade_color::unavailable_reason(comp.color_view().transform),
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
		// メディアやパスの行を押したら、そのままタイムラインへドラッグできるよう構えておく
		let pressed = match msg {
			AssetBrowserMessage::Select(id) => Some((id, None)),
			AssetBrowserMessage::SelectPass(id, index) => Some((id, Some(index))),
			_ => None,
		};
		if let Some((id, pass)) = pressed
			&& self.project.asset(id).is_some_and(|asset| asset.kind().is_media())
		{
			let origin = last_cursor();
			self.asset_drag = Some(AssetDrag {
				asset: id,
				pass,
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

	/// Folders holding the project's footage, for the watcher.
	fn footage_folders(&self) -> crate::services::footage::FootageFolders {
		let mut folders: Vec<PathBuf> = self
			.project
			.assets()
			.into_iter()
			.filter_map(|id| self.project.asset(id))
			.filter(|asset| asset.kind().is_media())
			.filter_map(|asset| match &asset.sequence {
				Some(sequence) => Some(sequence.directory.clone()),
				None => asset.source_path.as_deref()?.parent().map(std::path::Path::to_path_buf),
			})
			.collect();
		folders.sort();
		folders.dedup();
		crate::services::footage::FootageFolders(folders)
	}

	/// Looks at footage on disk again in the background:
	/// [`Message::FootageRescanned`] brings what changed.
	fn rescan_footage(&mut self, scope: Rescan) -> Task<Message> {
		let footage: Vec<_> = self
			.project
			.assets()
			.into_iter()
			.filter_map(|id| Some((id, self.footage_location(id)?)))
			.collect();
		if !self.has_footage() {
			return Task::none();
		}
		self.footage_scans += 1;
		let (generation, ticket) = (self.project_generation, self.footage_scans);
		Task::perform(
			async move {
				let found = tokio::task::spawn_blocking(move || crate::services::footage::rescan(&scope, footage))
					.await
					.unwrap_or_default();
				crate::services::footage::Rescanned {
					generation,
					ticket,
					..found
				}
			},
			Message::FootageRescanned,
		)
	}

	/// Where the media asset `id` reads its footage from now.
	fn footage_location(&self, id: AssetId) -> Option<crate::services::footage::Location> {
		use crate::services::footage::Location;
		let asset = self.project.asset(id).filter(|asset| asset.kind().is_media())?;
		Some(match &asset.sequence {
			Some(sequence) => Location::Sequence(sequence.clone()),
			None => Location::File(asset.source_path.clone()?),
		})
	}

	/// Whether the project holds any media asset.
	fn has_footage(&self) -> bool {
		self.project
			.assets()
			.into_iter()
			.any(|id| self.project.asset(id).is_some_and(|asset| asset.kind().is_media()))
	}

	/// Takes what looking at the footage again found: frames rendered or
	/// deleted since reach the sequences' layers (and every undo step, as
	/// they are the disk's state, not an edit), and the preview is drawn
	/// again when anything it shows may have changed.
	fn apply_rescanned_footage(&mut self, found: crate::services::footage::Rescanned) {
		let mut changed = found.files_changed;
		if found.generation != self.project_generation {
			// 別のプロジェクトの結果。読み直したファイルの分だけ描き直す
			if changed {
				self.request_preview_refresh();
			}
			return;
		}
		// 後から頼んだ見直しの結果がもう当たっているアセットは飛ばす
		let ticket = found.ticket;
		let fresh: std::collections::HashSet<AssetId> = found
			.offline
			.iter()
			.map(|(id, ..)| *id)
			.filter(|id| self.footage_seen.get(id).is_none_or(|seen| *seen < ticket))
			.collect();
		for id in &fresh {
			self.footage_seen.insert(*id, ticket);
		}
		// 新たに見つからなくなった素材だけを知らせる（開いたときも、消されたときも）
		let mut lost = Vec::new();
		for (id, location, offline) in found.offline {
			// 見直している間に差し替えた素材は、新しい置き場所の見直しを待つ
			let current = self.footage_location(id);
			if !fresh.contains(&id) || !current.is_some_and(|current| current.same_place(&location)) {
				continue;
			}
			if let Some(asset) = self.project.asset_mut(id)
				&& asset.offline != offline
			{
				asset.offline = offline;
				changed = true;
				if offline {
					lost.push(asset.name.clone());
				}
			}
		}
		match lost.as_slice() {
			[] => {}
			[name] => self.show_toast(Icon::Close, format!("Footage “{name}” is missing")),
			names => self.show_toast(Icon::Close, format!("{} footage items are missing", names.len())),
		}
		// 範囲の外に描かれたフレームでレイヤーの素材の長さとイン点が変わるので、タイムラインも作り直す
		let mut reshaped = false;
		for (asset, sequence) in found.sequences {
			if !fresh.contains(&asset) {
				continue;
			}
			// 今の素材とも、取り消し・やり直し先の素材とも、同じ連番のところにだけ当たる
			self.history
				.apply_to_steps(|step| step.set_sequence_on_disk(asset, &sequence));
			reshaped |= self.project.set_sequence_on_disk(asset, &sequence);
		}
		// 描き直された素材の大きさ・長さ・パスを、素材とレイヤーに当てる（取り消し先にも）
		for (asset, footage) in found.reread {
			if !fresh.contains(&asset) {
				continue;
			}
			self.history.apply_to_steps(|step| step.reread_footage(asset, &footage));
			reshaped |= self.project.reread_footage(asset, &footage);
		}
		if reshaped {
			self.forget_vanished_pass();
			// 短くなった素材のレイヤーは切り詰められ、広がった連番はイン点が動いている
			self.rebuild_timeline();
			changed = true;
		}
		if changed {
			self.request_preview_refresh();
		}
	}

	/// Asks for the file(s) the footage the inspector shows should read
	/// from now on (Replace Footage).
	fn pick_replacement(&self) -> Task<Message> {
		let Some(asset) = self.footage_asset().and_then(|id| self.project.asset(id)) else {
			return Task::none();
		};
		let id = asset.id();
		let (filter, extensions): (&str, &[&str]) = match asset.kind() {
			AssetType::ImageSequence => ("Image Sequence", &["png", "exr"]),
			AssetType::Video => ("Video", &["mov", "mp4", "mkv", "avi", "webm", "m4v"]),
			AssetType::Audio => ("Audio", &["mp3", "wav", "flac", "aac", "ogg", "m4a"]),
			_ => (
				"Image",
				&["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "exr"],
			),
		};
		// 今の場所から探し始める（消えていれば、まだあるところまで遡る）
		let start = asset
			.sequence
			.as_ref()
			.map(|sequence| sequence.directory.clone())
			.or_else(|| asset.source_path.as_deref()?.parent().map(std::path::Path::to_path_buf))
			.and_then(|folder| {
				folder
					.ancestors()
					.find(|folder| folder.is_dir())
					.map(std::path::Path::to_path_buf)
			});
		let sequence = asset.kind() == AssetType::ImageSequence;
		let title = format!("Replace Footage “{}”", asset.name);
		let generation = self.project_generation;
		Task::perform(
			async move {
				let mut dialog = rfd::AsyncFileDialog::new()
					.set_title(title)
					.add_filter(filter, extensions);
				if let Some(start) = start {
					dialog = dialog.set_directory(start);
				}
				// 連番は 1 枚選べば同じフレーム範囲、何枚も選べばそのフレームで読む
				let handles = if sequence {
					dialog.pick_files().await.unwrap_or_default()
				} else {
					dialog.pick_file().await.into_iter().collect()
				};
				handles.into_iter().map(|handle| handle.path().to_path_buf()).collect()
			},
			move |picked| Message::ReplacementPicked(generation, id, picked),
		)
	}

	/// Reads the picked replacement in the background, looking for other
	/// missing footage at the same move; [`Message::FootageReplaced`] brings
	/// the result.
	fn start_replacement(&self, id: AssetId, picked: Vec<PathBuf>) -> Task<Message> {
		use crate::services::footage::{Location, Replacement};
		let location = |asset: &nade_domain::Asset| match &asset.sequence {
			Some(sequence) => Some(Location::Sequence(sequence.clone())),
			None => asset.source_path.clone().map(Location::File),
		};
		let Some(asset) = self.project.asset(id) else {
			return Task::none();
		};
		let (Some(old), false) = (location(asset), picked.is_empty()) else {
			return Task::none();
		};
		let others = self
			.project
			.iter_assets()
			.filter(|other| other.id() != id && other.kind().is_media())
			.filter_map(|other| Some((other.id(), location(other)?)))
			.collect();
		let request = Replacement {
			asset: id,
			kind: asset.kind(),
			old,
			picked,
			others,
		};
		let generation = self.project_generation;
		Task::perform(
			async move {
				tokio::task::spawn_blocking(move || crate::services::footage::replace(&request))
					.await
					.unwrap_or_else(|error| Err(error.to_string()))
			},
			move |replaced| Message::FootageReplaced(generation, replaced),
		)
	}

	/// Points the assets at their new footage, as one undo step.
	fn apply_replaced_footage(&mut self, replaced: Result<Vec<(AssetId, nade_domain::Footage)>, String>) {
		let replaced = match replaced {
			Ok(replaced) => replaced,
			Err(reason) => {
				self.show_toast(Icon::Close, reason);
				return;
			}
		};
		let count = replaced.len();
		let mut name = None;
		for (id, footage) in replaced {
			self.project.replace_footage(id, footage);
			name.get_or_insert_with(|| {
				self.project
					.asset(id)
					.map(|asset| asset.name.clone())
					.unwrap_or_default()
			});
		}
		let name = name.unwrap_or_default();
		let message = match count {
			0 | 1 => format!("Replaced “{name}”"),
			2 => format!("Replaced “{name}” and found 1 more missing item"),
			count => format!("Replaced “{name}” and found {} more missing items", count - 1),
		};
		self.show_toast(Icon::Open, message);
		self.footage_rescan_pending.get_or_insert(Rescan::Everything);
		self.forget_vanished_pass();
		// 短い素材に替えたレイヤーは切り詰められている
		self.rebuild_timeline();
		self.request_preview_refresh();
	}

	/// Drops the browser's pass selection when its asset no longer has that pass.
	fn forget_vanished_pass(&mut self) {
		if let Some((id, index)) = self.asset_browser.selected_pass
			&& self
				.project
				.asset(id)
				.is_none_or(|asset| index >= asset.exr_passes.len())
		{
			self.asset_browser.selected_pass = None;
		}
	}

	fn pick_media_file() -> Task<Message> {
		Task::perform(
			async {
				let Some(handles) = rfd::AsyncFileDialog::new()
					.set_title("Import Media")
					.add_filter(
						"Media",
						&[
							"png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "exr", "mov", "mp4", "mkv",
							"avi", "webm", "m4v", "mp3", "wav", "flac", "aac", "ogg", "m4a",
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

	/// Imports files picked or dropped together: numbered PNG/EXR files that
	/// differ only in their frame number become one image sequence.
	fn start_imports(&mut self, paths: Vec<PathBuf>) -> Task<Message> {
		let tasks: Vec<_> = nade_media::group_imports(paths)
			.into_iter()
			.map(|source| self.start_import(source))
			.collect();
		Task::batch(tasks)
	}

	/// Shows the source as an importing row right away and probes it in the
	/// background; [`Message::MediaProbed`] finishes the import.
	fn start_import(&mut self, source: ImportSource) -> Task<Message> {
		let ticket = match &source {
			ImportSource::File(path) => self.asset_browser.begin_import(&self.project, path, self.now),
			ImportSource::Sequence(sequence) => Some(self.asset_browser.begin_import_named(
				&self.project,
				sequence.base_name(),
				AssetType::ImageSequence,
				self.now,
			)),
		};
		let Some(ticket) = ticket else {
			self.show_toast(Icon::Close, "Unsupported file type");
			return Task::none();
		};
		// ffprobe はブロッキングなので UI スレッドの外で回す
		Task::perform(
			async move {
				let info = nade_media::probe_source(&source).map_err(|error| format!("{error:#}"));
				(source, info)
			},
			move |probed| Message::MediaProbed(ticket, Box::new(probed)),
		)
	}

	fn import_source(&mut self, source: ImportSource, probed: Result<ProbedSource, String>, parent: Option<AssetId>) {
		let ProbedSource { info, exr_passes } = match probed {
			Ok(probed) => probed,
			Err(error) => {
				tracing::warn!("Failed to read media {}: {error}", source.probe_path().display());
				// ログを見られない環境でも原因が分かるよう、根本の理由を添える
				let reason = error.rsplit(": ").next().unwrap_or(&error);
				self.show_toast(
					Icon::Close,
					format!("Couldn’t read “{}”: {reason}", source.display_name()),
				);
				return;
			}
		};
		let id = match &source {
			ImportSource::File(path) => self.project.import_media(path, parent),
			ImportSource::Sequence(sequence) => Some(self.project.import_sequence(sequence.clone(), parent)),
		};
		let Some(id) = id else {
			tracing::warn!("Unsupported media type: {}", source.probe_path().display());
			self.show_toast(Icon::Close, "Unsupported media type");
			return;
		};
		let mut details = Vec::new();
		if !exr_passes.is_empty() {
			details.push(format!("{} passes", exr_passes.len()));
		}
		tracing::info!(
			"Imported media: {} ({info:?}, passes {exr_passes:?})",
			source.display_name()
		);
		// マルチレイヤー EXR のパスはアセットの子として並べ、置くときに選ぶ
		if let Some(asset) = self.project.asset_mut(id) {
			asset.media_info = Some(info);
			asset.exr_passes = exr_passes;
		}
		self.reveal_imported(id, parent);

		let name = match &source {
			ImportSource::File(path) => path
				.file_name()
				.map(|name| name.to_string_lossy().into_owned())
				.unwrap_or_default(),
			ImportSource::Sequence(sequence) => {
				let missing = sequence.missing_count();
				details.push(match missing {
					0 => format!("{} frames", sequence.frame_count()),
					1 => "1 frame missing".to_string(),
					missing => format!("{missing} frames missing"),
				});
				sequence.base_name()
			}
		};
		let details: String = details.iter().map(|detail| format!(" · {detail}")).collect();
		self.show_toast(Icon::Import, format!("Imported “{name}”{details}"));
	}

	/// Selects a newly imported asset and opens its folder.
	fn reveal_imported(&mut self, id: AssetId, parent: Option<AssetId>) {
		if let Some(parent_id) = parent {
			self.asset_browser.expanded_ids.insert(parent_id);
		}
		self.asset_browser.selected_id = Some(id);
		self.asset_browser.selected_pass = None;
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
		let (_, duration) = self.asset_clip(drag.asset)?;
		let composition = self.active_composition.and_then(|id| self.project.composition(&id))?;
		let fps = self.composition_fps().max(1.0);
		let start = (slot.time * fps).round() / fps;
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
			self.add_asset_to_timeline(drag.asset, drag.pass, drop.start, Some(drop.placement));
		}
	}

	fn cancel_asset_drag(&mut self) {
		set_pointer_tracking(false);
		self.asset_drag = None;
	}

	fn add_selected_asset_to_timeline(&mut self) {
		if let Some(id) = self.asset_browser.selected_id {
			let pass = self.asset_browser.selected_pass();
			self.add_asset_to_timeline(id, pass, self.current_model.preview.time, None);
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
			AssetType::ImageSequence => MediaKind::ImageSequence,
			_ => return None,
		};
		let fps = self.composition_fps().max(1.0);
		let duration = match kind {
			MediaKind::Image => 5.0,
			MediaKind::Video | MediaKind::Audio => info.duration.unwrap_or(5.0),
			// 連番は素材のレートで、未設定なら置き先のコンポの 1 フレームに 1 枚ずつ
			MediaKind::ImageSequence => asset
				.sequence
				.as_ref()?
				.duration(asset.frame_rate.unwrap_or(fps).max(1.0)),
		}
		.max(1.0 / fps);
		Some((kind, duration))
	}

	/// Adds a media asset as a layer starting at `start_time`.
	///
	/// `pass` picks one of a multi-layer OpenEXR asset's passes (by index);
	/// `None` shows its default pass. `placement` puts it on a given track (opening a new one there first
	/// when asked); without it the first free track is used.
	fn add_asset_to_timeline(
		&mut self,
		id: AssetId,
		pass: Option<usize>,
		start_time: f32,
		placement: Option<TrackPlacement>,
	) {
		let Some(asset) = self.project.asset(id) else {
			return;
		};
		if !asset.kind().is_media() {
			tracing::debug!("Add to timeline ignored for non-media asset");
			return;
		}
		let exr_layer = match pass {
			Some(index) => asset.exr_passes.get(index),
			None => nade_core::default_exr_pass(&asset.exr_passes),
		}
		.cloned();
		// 同じ素材の別パスを並べても見分けられるよう、パス名を添える
		let name = match &exr_layer {
			Some(pass) => nade_core::exr_layer_name(&asset.name, pass),
			None => asset.name.clone(),
		};
		let sequence = asset.sequence.clone();
		let frame_rate = asset.frame_rate;
		let (Some(path), Some(info), Some((kind, duration))) =
			(asset.source_path.clone(), asset.media_info, self.asset_clip(id))
		else {
			self.show_toast(Icon::Close, format!("“{name}” has no media file"));
			return;
		};
		let Some(composition_id) = self.active_composition else {
			self.show_toast(Icon::Close, "Open a composition first");
			return;
		};

		let node_id = self.project.create_node();
		let Some(comp) = self.project.composition_mut(&composition_id) else {
			return;
		};
		let (comp_width, comp_height, comp_fps) = (comp.width() as f32, comp.height() as f32, comp.fps());
		let instance = match placement {
			Some(placement) => {
				if placement.insert {
					comp.insert_track(placement.track);
				}
				comp.add_instance_on_track(node_id, name.clone(), start_time, duration, placement.track)
			}
			None => comp.add_instance_at(node_id, name.clone(), start_time, duration),
		};
		let mut source = match sequence.filter(|_| kind == MediaKind::ImageSequence) {
			Some(sequence) => MediaSource::image_sequence(id, path, info, sequence, frame_rate.unwrap_or(comp_fps)),
			None => MediaSource {
				asset: id,
				kind,
				path,
				info,
				sequence: None,
				exr_layer: None,
			},
		};
		source.exr_layer = exr_layer;
		// コンポより大きい素材はフレームに収まるよう縮小する
		let [width, height] = source.size();
		if width > 0.0 && height > 0.0 {
			let fit = (comp_width / width).min(comp_height / height).min(1.0);
			instance.transform.scale = [fit, fit, 1.0];
		}
		instance.set_content(InstanceContent::Media(source));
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
		tracing::info!("Added `{name}` to timeline at {start_time:.2}s");
		self.show_toast(Icon::Insert, format!("Added “{name}” to the timeline"));
	}

	/// コンポジションと同じ大きさの平面レイヤーを追加する
	fn add_solid_layer(&mut self) {
		let Some(composition_id) = self.active_composition else {
			self.show_toast(Icon::Close, "Open a composition first");
			return;
		};
		let existing: Vec<String> = self
			.project
			.composition(&composition_id)
			.map(|comp| comp.all_objects().map(|obj| obj.name().to_string()).collect())
			.unwrap_or_default();
		let name = unique_numbered_name("Solid", &existing);
		let node_id = self.project.create_node();
		let Some(comp) = self.project.composition_mut(&composition_id) else {
			return;
		};
		let (frame, duration) = ([comp.width() as f32, comp.height() as f32], comp.duration());
		let color = nade_constants::style::label_color(comp.len());
		let instance = comp.add_instance_at(node_id, name.clone(), 0.0, duration);
		// 新しい平面はコンポと同じ大きさのまま、コンポのサイズ変更に追従する
		instance.set_content(InstanceContent::composition_solid(
			frame,
			[color.r, color.g, color.b, 1.0],
		));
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
				container(nade_asset_browser::drag_ghost(
					match drag.pass.and_then(|index| asset.exr_passes.get(index)) {
						Some(pass) => nade_core::exr_layer_name(&asset.name, pass),
						None => asset.name.clone(),
					},
					asset.kind(),
				))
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
				missing_frames: self.clip_missing_frames(),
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
		let footage = Subscription::run_with(self.footage_folders(), crate::services::footage::watch);
		#[cfg(target_os = "macos")]
		let native_menu = Subscription::run(shell::native_menu::events);
		#[cfg(not(target_os = "macos"))]
		let native_menu = Subscription::none();

		Subscription::batch([render_subscription, events, tick, close, native_menu, footage])
	}
}
