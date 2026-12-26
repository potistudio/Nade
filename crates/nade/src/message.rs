//! # メッセージ定義
//!
//! アプリケーション全体で使用されるメッセージ型を定義します。

use nade_curve_editor_panel::CurveEditorMessage;
use nade_panel_system::PanelSystemMessage;
use nade_timeline_panel::TimelineMessage;
use std::path::PathBuf;

use crate::panel_content::PanelContent;
use crate::workspace::Workspace;
use nade_core::FrameData;
use nade_media::{ImportSource, ProbedSource};

pub use nade_asset_browser::AssetBrowserMessage;
use nade_asset_browser::ImportTicket;
pub use nade_browser_panel::ProjectPaneMessage;
pub use nade_viewer_panel::{PreviewMessage, Tool, TransportMessage, ViewerRequest};

/// メニューバーとコンテキストメニュー
#[derive(Debug, Clone)]
pub enum MenuMessage {
	/// メニューバーのタイトルを押した（開閉）
	ToggleBar(crate::shell::menu::MenuKind),
	/// 開いている間にタイトルへ乗ったら切り替える
	HoverBar(crate::shell::menu::MenuKind),
	/// 右クリック位置（ウィンドウ座標）にコンテキストメニューを開く
	OpenContext(iced::Point),
	Close,
	/// 項目を選んだ: メニューを閉じてから実行する
	Run(Box<Message>),
	/// macOS のシステムメニューバーで項目が選ばれた（項目 ID）
	#[cfg(target_os = "macos")]
	Native(String),
}

/// アプリケーションパネルメッセージ（ラッパー）
#[derive(Debug, Clone)]
pub enum AppPanelMessage {
	Timeline(TimelineMessage),
	CurveEditor(CurveEditorMessage),
	Project(ProjectPaneMessage),
	Assets(AssetBrowserMessage),
	Inspector(nade_inspector_panel::InspectorMessage),
	Preview(PreviewMessage),
}

/// 編集コマンド（メニュー・ショートカット共通）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditCommand {
	Undo,
	Redo,
	/// 再生ヘッド位置で選択レイヤー（無選択なら再生ヘッド下の全レイヤー）を分割
	Split,
	Duplicate,
	Copy,
	Cut,
	Paste,
	Delete,
	/// 選択レイヤーを新しいコンポジションへまとめる（AE の Pre-compose）
	Precompose,
	/// B / N: ワークエリアの開始／終了を再生ヘッドに
	WorkAreaStart,
	WorkAreaEnd,
	/// [ / ]: レイヤーのイン／アウトポイントが再生ヘッドに来るよう移動
	MoveInPoint,
	MoveOutPoint,
	/// Alt+[ / Alt+]: イン／アウトポイントを再生ヘッドでトリム
	TrimInPoint,
	TrimOutPoint,
	/// F9: 選択キー（無ければ再生ヘッド上のキー）にイージーイーズ
	EasyEase,
	/// ワークエリアをコンポ全体に戻す
	ClearWorkArea,
}

/// ウィンドウ上部のツールバー／タイトルストリップからの操作
#[derive(Debug, Clone, Copy)]
pub enum ShellMessage {
	SelectTool(Tool),
	SelectWorkspace(Workspace),
	NewComposition,
	NewTextLayer,
	NewSolid,
	ImportMedia,
	/// プロジェクトを開く
	OpenProject,
	/// プロジェクトを保存（未保存なら保存先を尋ねる）
	SaveProject,
	SaveProjectAs,
	/// すべての素材をディスクから読み直す（AE の Reload Footage）
	ReloadFootage,
	/// インスペクターが扱っている素材のファイルを選び直す（AE の Replace Footage）
	ReplaceFootage,
	/// 現在のコンポジションを動画ファイルへ書き出す
	Export,
	CancelExport,
	/// タイトルストリップのドラッグでウィンドウを移動
	DragWindow,
	/// タイトルストリップのダブルクリックで最大化を切り替え
	ToggleMaximize,
	/// フォーカス中のパネルの選択項目を名前変更する（Enter）
	Rename,
}

/// アプリケーションメッセージ
#[derive(Debug, Clone)]
pub enum Message {
	/// 再生コントロール
	Transport(TransportMessage),
	/// ツールバー操作
	Shell(ShellMessage),
	/// 編集コマンド
	Edit(EditCommand),
	/// マウスボタンが離された（ドラッグ操作の区切り。Undo 履歴の確定に使う）
	PointerReleased,
	/// Esc。パネルのドラッグ中ならその取り消し、そうでなければ書き出しの中止（`bool`: キーが未処理だったか）
	EscapePressed(bool),
	/// ウィンドウサイズ変更
	WindowResized(iced::Size),
	/// ウィンドウが前面に戻ってきた（別のアプリでレンダーし直したかもしれない）
	WindowFocused,
	/// 素材のフォルダでファイルが書き込まれた
	FootageChanged(Vec<PathBuf>),
	/// 素材の見直しが終わった
	FootageRescanned(crate::services::footage::Rescanned),
	/// 差し替えるファイルが選ばれた（キャンセル時は空）。頼んだときのプロジェクトの世代つき
	ReplacementPicked(u64, nade_core::AssetId, Vec<PathBuf>),
	/// 差し替え先を読み終えた（依頼の素材と、一緒につなぎ直せた素材）。頼んだときのプロジェクトの世代つき
	FootageReplaced(u64, Result<Vec<(nade_core::AssetId, nade_domain::Footage)>, String>),
	/// 定期更新（再生中のアニメーション用）
	Tick,
	/// パネルシステムメッセージ
	PanelSystem(PanelSystemMessage<PanelContent, AppPanelMessage>),
	/// バックグラウンドレンダリング完了
	RenderCompleted(FrameData),
	/// ウィンドウの閉じる操作が要求された（アプリケーション終了）
	CloseRequested(iced::window::Id),
	/// タイムラインパネルメッセージ
	Timeline(TimelineMessage),
	/// 開くプロジェクトファイルが選ばれた（キャンセル時は None）
	ProjectChosen(Option<PathBuf>),
	/// プロジェクトの保存先が選ばれた（キャンセル時は None）
	SaveProjectTo(Option<PathBuf>),
	/// 書き出し先が選ばれた（キャンセル時は None）
	ExportTo(Option<PathBuf>),
	/// プローブ済みのメディアを選択中の取り込み先へ追加する（開発ツール用の同期経路）
	MediaImported(Vec<(ImportSource, Result<ProbedSource, String>)>),
	/// ファイルダイアログでメディアが選ばれた（キャンセル時は空）
	MediaPicked(Vec<PathBuf>),
	/// 取り込み中のファイル（連番は先頭フレーム）のプローブが終わった
	MediaProbed(ImportTicket, Box<(ImportSource, Result<ProbedSource, String>)>),
	/// ウィンドウへファイルがドロップされた（.nade は開き、他は読み込む）
	FileDropped(PathBuf),
	/// 続けてドロップされたファイルが出揃った（まとめて読み込み、連番を 1 つにする）
	DroppedFilesSettled,
	/// ファイルがウィンドウ上へドラッグされてきた
	FileHovered(PathBuf),
	/// ドラッグ中のファイルがウィンドウから離れた
	FilesHoveredLeft,
	/// アセットを押している間だけ届くポインタ位置（ウィンドウ座標）
	PointerMoved(iced::Point),
	/// どのウィジェットも処理しなかったキー入力（インライン編集中は文字入力、それ以外はショートカット）
	KeyPressed(crate::inline_text::KeyInput),
	/// IME の変換・確定（インライン編集中のテキストへ）
	InputMethod(iced::advanced::input_method::Event),
	/// インライン編集へ貼り付けるクリップボードの内容
	InlineTextPaste(Option<String>),
	Menu(MenuMessage),
	/// デバッグ用スクリーンショットの取得結果
	#[cfg(debug_assertions)]
	DevScreenshot(iced::window::Screenshot),
	/// デバッグ用: プローブせずに取り込み中の行だけを出す
	#[cfg(debug_assertions)]
	DevStageImport(PathBuf),
	/// デバッグ用: 選択中のアセットを開いて、そのパスの行を選ぶ
	#[cfg(debug_assertions)]
	DevSelectPass(usize),
	/// デバッグ用: 名前のコンポかレイヤー、無ければ素材を選ぶ
	#[cfg(debug_assertions)]
	DevSelect(String),
	/// デバッグ用: インスペクターの素材を、ダイアログを開かずにこのファイルへ差し替える
	#[cfg(debug_assertions)]
	DevReplace(PathBuf),
}
