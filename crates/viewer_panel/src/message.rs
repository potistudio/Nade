//! Viewer panel messages.

use nade_core::InstanceId;

use crate::settings::Resolution;

/// プレビュー（ビューア）パネルメッセージ
#[derive(Debug, Clone)]
pub enum PreviewMessage {
	/// ビューポートのパン／ズームが変わった
	ViewChanged {
		zoom: f32,
		offset: [f32; 2],
	},
	/// ビューア領域のサイズが変わった（倍率表示用）
	ViewportSized(iced::Size),
	/// コンポジション全体が収まるように表示
	FitView,
	/// 表示倍率を掛ける（ビューア中心基準）
	ZoomBy(f32),
	/// 実寸 (100%) 表示
	ActualPixels,
	ToggleGrid,
	ToggleSafeAreas,
	SetResolution(Resolution),
	/// トランスポートバーの操作
	Transport(TransportMessage),
	/// ビューア上でレイヤーを選択（None で選択解除）
	SelectLayer(Option<InstanceId>),
	/// 選択レイヤーを移動（親空間＝position の座標系での差分）
	MoveLayer {
		delta: [f32; 2],
	},
	/// 選択レイヤーのスケールを設定（倍率、1.0 = 100%）
	ScaleLayer {
		scale: [f32; 2],
	},
	/// アンカーポイントだけを動かし、見た目は保つ（Pan Behind）
	MoveAnchor {
		/// レイヤー空間での差分
		anchor: [f32; 2],
		/// 親空間での position の差分
		position: [f32; 2],
	},
	/// 選択レイヤーを回転（度）
	RotateLayer {
		degrees: f32,
	},
	/// 文字ツールでテキストレイヤーを配置（コンポ中心基準の座標）
	CreateText {
		position: [f32; 2],
	},
	/// 文字ツールのドラッグでエリアテキストを作成（中心座標とボックス寸法）
	CreateAreaText {
		position: [f32; 2],
		width: f32,
		height: f32,
	},
	/// テキストレイヤーのインライン編集を始める（`local_pos`: クリック位置、レイヤー空間）
	BeginTextEdit {
		id: InstanceId,
		local_pos: [f32; 2],
	},
	/// インライン編集を終える
	EndTextEdit,
	/// 編集中のテキスト上で押した（キャレット移動、Shift で選択を伸ばす）
	TextPointerDown {
		local_pos: [f32; 2],
		extend_selection: bool,
	},
	/// 編集中のテキスト上でドラッグ（選択範囲を伸ばす）
	TextPointerDrag {
		local_pos: [f32; 2],
	},
	/// 編集中のエリアテキストのボックスをハンドルでリサイズ（レイヤー px）。
	/// `offset` は反対側の辺を固定するための position の差分（親空間）
	ResizeTextArea {
		width: f32,
		height: f32,
		offset: [f32; 2],
	},
}

/// 再生コントロール（ビューアのトランスポートとショートカット共通）
#[derive(Debug, Clone, Copy)]
pub enum TransportMessage {
	TogglePlay,
	GoToStart,
	GoToEnd,
	StepBackward,
	StepForward,
	ToggleLoop,
	/// I / O: 選択レイヤーのインポイント／アウトポイントへ
	GoToLayerIn,
	GoToLayerOut,
	/// J / K: 前／次のキーフレーム・レイヤー端・ワークエリア端へ
	PreviousEditPoint,
	NextEditPoint,
}

/// Shell work after the viewer state applied a message: preview
/// refreshes and app-level actions it cannot perform itself.
#[derive(Debug, Clone, Copy)]
pub enum ViewerRequest {
	/// Re-render the preview (e.g. resolution changed).
	RefreshPreview,
	/// Transport bar / shortcut action.
	Transport(TransportMessage),
	/// Select (or deselect) a layer in the composition.
	SelectLayer(Option<InstanceId>),
	/// Move the selected layer (parent-space delta).
	MoveLayer { delta: [f32; 2] },
	/// Set the selected layer's scale.
	ScaleLayer { scale: [f32; 2] },
	/// Move the anchor while preserving the look (Pan Behind).
	MoveAnchor { anchor: [f32; 2], position: [f32; 2] },
	/// Rotate the selected layer.
	RotateLayer { degrees: f32 },
	/// Place a text layer with the text tool.
	CreateText { position: [f32; 2] },
	/// Place an area text layer from a dragged box.
	CreateAreaText {
		position: [f32; 2],
		width: f32,
		height: f32,
	},
	/// Start inline editing of a text layer with the caret at `local_pos` (layer space).
	BeginTextEdit { id: InstanceId, local_pos: [f32; 2] },
	/// Stop inline text editing.
	EndTextEdit,
	/// Press on the edited text: move the caret (or extend the selection).
	TextPointerDown {
		local_pos: [f32; 2],
		extend_selection: bool,
	},
	/// Drag on the edited text: extend the selection to `local_pos`.
	TextPointerDrag { local_pos: [f32; 2] },
	/// Resize the edited area text box (layer px), moving the layer by `offset` (parent
	/// space) so the edge opposite the dragged handle stays put.
	ResizeTextArea { width: f32, height: f32, offset: [f32; 2] },
}
