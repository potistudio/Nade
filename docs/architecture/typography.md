# タイポグラフィシステム設計仕様

本ドキュメントは、Nade におけるプロダクション品質のタイポグラフィ・テキストアニメーション基盤の全体アーキテクチャおよび実装仕様を定義する（branch `feat/typography` / commit `964e9cb` 時点の実装と同期済み）。
日本語縦書き組版、リッチテキスト、モーショングラフィックス向けアニメーター、多重袋文字・座布団などのアピアランス合成、およびビューア上での直接編集を一貫したパイプラインで統合する。

---

## 1. 全体アーキテクチャ & クレート構成

### 1.1 設計背景と統合方針

以前の Nade におけるテキスト実装は、以下の箇所に最小機能として分散していた。

- `crates/core/src/object/text.rs`: `TextObject`（単一 `text`, `font_path`, `font_size`, `spacing`, `fill_color`）
- `crates/domain/src/instance.rs`: `InstanceContent::Text { text, font_path, font_size, spacing, fill_color }`
- `crates/renderer`: `swash` を用いて 1 文字ずつ `charmap.map` と `advance_width` を加算する簡易処理

この構成では OpenType シェーピング、双方向テキスト（BiDi）、日本語縦書き・縦中横・禁則処理、リッチテキスト、多重ストローク・座布団、文字単位アニメーター、フォントフォールバックを実現できなかった。
現在は組版ロジック・データモデル・評価・オフスクリーンラスタライズ・キャッシュを独立クレート **`crates/typography`（`nade_typography`）** に集約し、ドメイン層・レンダラー・各 UI パネルが単一の組版・評価結果を参照する統合アーキテクチャとなっている（`swash` 依存は `nade_renderer` から完全に撤去済み。なお `crates/core/src/object/text.rs` の `TextObject` は `nade_renderer::render_objects` のレガシーテスト互換として残存し、内部で `TextDocument::from_legacy` へ変換して描画される）。

### 1.2 `nade_typography` の役割と依存グラフ

`nade_typography` は描画バックエンド（`image`, `wgpu`, `iced`）およびタイムライン/プロジェクト構造（`nade_domain`）に一切依存しない純粋な組版・モデル・評価・レイアウトキャッシュクレートである。グリフのラスタライズとテキストレイヤーの合成は `nade_text_render` が担う（[text-rendering.md](text-rendering.md)）。

```mermaid
flowchart TD
  nade_core["nade_core<br/>(AnimationCurve, Affine, AssetId, Transform)"]
  nade_typography["nade_typography<br/>(model, FontCatalog, shaper, layout,<br/>animator, cache, lru, interactive, srt)"]
  nade_text_render["nade_text_render<br/>(rasterizer, GlyphMaskCache)"]
  nade_domain["nade_domain<br/>(InstanceContent::Text, TextWire v2→v3,<br/>InstanceKey::Text)"]
  nade_effects["nade_effects<br/>(Surface, apply_stack)"]
  nade_renderer["nade_renderer<br/>(Scene, Compositor, text.rs アダプタ)"]
  nade_panels["UI パネル群<br/>(inspector_panel, viewer_panel,<br/>timeline_panel, curve_editor_panel)"]
  nade_app["nade<br/>(InlineTextEdit, History 600ms結合,<br/>IME/ショートカット統合)"]

  nade_core --> nade_typography
  nade_core --> nade_domain
  nade_typography --> nade_domain
  nade_domain --> nade_renderer
  nade_typography --> nade_text_render
  nade_text_render --> nade_renderer
  nade_typography --> nade_renderer
  nade_effects --> nade_renderer
  nade_typography --> nade_panels
  nade_domain --> nade_panels
  nade_renderer --> nade_app
  nade_panels --> nade_app
  nade_typography --> nade_app
```

#### 各クレートの責務境界

| クレート | タイポグラフィにおける責務 |
| --- | --- |
| `nade_core` | `AnimationCurve`, `Keyframe`, `Interpolation`, `Affine`, `BlendMode`, `AssetId`, `Transform` など汎用プリミティブの提供（デシリアライズ正規化・非有限値ガード、レガシー `TextObject` 互換型を含む） |
| `nade_typography` | データモデル定義 (`model/*`, overflow-safe `next_free_id`)、`EvaluatedText` 評価、`FontCatalog`（OS 管理読み取り専用システムフォントかつ `>= 16 MiB` のみ `memmap2`、その他はヒープ読込）、段落単位 BiDi (`ParagraphBidi`) / UAX #14 禁則 / シェーピング (`shaper`)、論理軸レイアウト (`layout_text`, `TextLayout`)、アニメーター計算 (`evaluate_animators`, `animate_layout`)、Bounded LRU キャッシュ (`cache::TextLayoutCache`、汎用 `lru::Lru`)、インタラクティブ幾何 (`interactive::{Caret, CaretAffinity, hit_test_caret, caret_segment_for, selection_rects, move_caret, hit_test, caret_segment, move_cursor}`)、SRT パーサ＆コンバータ (`srt::{parse_srt, is_valid_cue, cues_to_clips, cues_to_source_text_document}`) |
| `nade_domain` | `InstanceContent::Text(Box<TextDocument>)` の保持、`TextWire` による v2/v3 互換デシリアライズ（空 `{}`・未知キーのみオブジェクト拒否）、`InstanceKey::Text(TextKeyRef)` によるキーハンドル管理、`Instance::{move_to, key_times, keys_at, move_key, easy_ease, split_at}` のテキストへの伝播、`Project::open` の `MAX_PROJECT_NODES` 上限検証 |
| `nade_text_render` | オフスクリーン 5 パス＋高速パスラスタライズ (`rasterizer::{render_text_layer, render_text_layer_cached, TextLayer}`)、グリフマスク / アウトラインの Bounded LRU (`cache::GlyphMaskCache`) |
| `nade_renderer` | `Scene::from_composition` で `LayerKind::Text(Box<EvaluatedText>)` を構築。`Compositor` が `TextLayoutCache` と `GlyphMaskCache` を所有し、`src/text.rs` が薄いアダプタ（`draw_text`, `blend_onto`, `measure_text_document`, `measure_text`）として `nade_text_render::render_text_layer_cached` の `TextLayer` を `paint.opacity` / `paint.blend` で合成 |
| `nade_viewer_panel` | `InlineTextOverlay` 描画（点線編集枠、エリアリサイズハンドル、選択ハイライト、IME プリエディット下線、キャレット）、`InputMethodArea`（`CaretGeometry` により `requests_ime` 時のみ `shell.request_input_method` を呼出し） |
| `nade_inspector_panel` | 文字・段落・スパン・アピアランス・アニメーター・プリセット UI（`view/sections/{text, text_appearance, text_animators}.rs`, `presets.rs`）、`NumberField` による `Event::InputMethod` 捕捉・全角数値変換、スパン/カーニング保持 `SetText` |
| `nade_timeline_panel` / `nade_curve_editor_panel` | **実装済み**: `nade_timeline_panel` は `Instance::key_times()` 経由でテキストカーブ・`SourceTextTrack`・`TextAnimator` の全キーをひし形表示し、`InstanceKey::Text(TextKeyRef)` でドラッグ移動可能。<br/>**将来スコープ**: `nade_curve_editor_panel` のテキストチャンネル別ベジェカーブ編集 UI（現在は `TransformProperty` のみ対応）、およびタイムライン上の Hold キー専用四角アイコン表示 |
| `nade` | `InlineTextEdit` (`crates/nade/src/inline_text.rs`) によるキーマップ・BiDi アフィニティ・パネルフォーカス (`PanelSystem::focus_content`, `viewer_focused && !ime_suspended`, `route_input_method`, `handle_key_press` の非ショートカット限定 `ime_suspended` 解除 & `(edit.caret(), edit.anchor)` 移動検出) 連動 IME 合成・グローバルショートカット抑止、`History::checkpoint_coalesced` による 600ms 窓での Undo 結合（無変化バースト破棄・`EditorAction` 分断） |

> [!NOTE]
> ルート `Cargo.toml` の `[profile.dev.package]` において、`nade_renderer` / `nade_media` / `nade_effects` と同様に `nade_typography` へも `opt-level = 3` を指定しており、デバッグビルドでも再生プレビュー時のシェーピング・ラスタライズを実時間性能で実行できる。

### 1.3 使用クレート (`crates/typography/Cargo.toml`)

`nade_renderer` からの `swash` 撤去が完了し、`nade_typography` は `Cargo.toml` で以下のバージョンに統一・固定されている。

| クレート | `Cargo.toml` 版 | 用途と役割 |
| --- | --- | --- |
| `fontdb` | `0.23.0` | システムフォント列挙、ファミリ/ウェイト/スタイル検索、バンドル/オンメモリフォントソース管理 |
| `harfrust` | `0.12.0` | Rust 製 HarfBuzz 互換シェーパー。横書き (`LTR`/`RTL`)・縦書き (`TTB`) シェーピング、OpenType フィーチャー (`vert`, `vrt2`, `vpal`, `vkrn`, `kern`, `liga`, `tnum`, `smcp`, `palt`) 適用、可変フォント軸適用 |
| `skrifa` | `0.44.0` | フォントメトリクス、`VORG` / `vmtx` / `vhea` テーブル参照、可変軸の正規化座標計算、アウトライン抽出 (`outline_glyphs`) と描画可能輪郭検査 |
| `zeno` | `0.3.3` | `skrifa` から抽出したベクタアウトラインのアンチエイリアス付きラスタライズおよびストローク輪郭生成 (`Stroke`, `Join`) |
| `memmap2` | `0.9.10` | OS 管理の読み取り専用システムフォント領域かつ 16 MiB 以上の大容量フォントファイルを `FontBytes` としてゼロコピーでメモリマップ（その他はヒープ読込） |
| `unicode-bidi` | `0.3.18` | UAX #9 双方向アルゴリズム。段落ベース方向決定、埋め込みレベル分割、行単位の視覚順並び替え (`reorder_visual`) |
| `unicode-linebreak` | `0.1.5` | UAX #14 改行機会検出。日本語禁則処理のベース分割機会として利用 |
| `unicode-segmentation` | `1.13.2` | UAX #29 書記素クラスタ（`grapheme_indices` / `GraphemeCursor`）および単語境界（`split_word_bound_indices`）分割 |
| `serde` / `serde_json` | workspace / `1.0.149` | モデルおよび `TextStylePreset` JSON のシリアライズ/デシリアライズ |

`harfrust 0.12.0` と `skrifa 0.44.0` は同一エコシステム（`read-fonts`）上でメモリマップ済み `FontBytes` スライスをゼロコピー共有している。

### 1.4 処理データフロー

```mermaid
flowchart LR
  Doc["TextDocument<br/>(text, default_style, spans,<br/>paragraph, appearance, animation,<br/>source_text, animators)"]
  Eval["時刻評価<br/>TextDocument::evaluate(time)"]
  EvText["EvaluatedText<br/>(時刻 t の確定スナップショット)"]
  Catalog["FontCatalog<br/>(fontdb + memmap2 + フォールバック)"]
  LayoutCache["TextLayoutCache::get_or_layout<br/>→ layout_text (shaper + layout)"]
  Layout["TextLayout<br/>(lines, clusters, glyphs,<br/>layout_bounds, clip_rect)"]
  AnimEval["evaluate_animators /<br/>evaluate_cluster_animators /<br/>animate_layout"]
  UI["Viewer / InlineTextEdit<br/>(hit_test_caret, caret_segment_for,<br/>selection_rects, move_caret, InputMethodArea)"]
  Raster["nade_text_render::rasterizer<br/>render_text_layer_cached<br/>(GlyphMaskCache + 高速パス/3領域 5パス合成)"]
  Adapter["nade_renderer::text::draw_text<br/>(blend_onto → Compositor)"]

  Doc --> Eval --> EvText
  EvText --> LayoutCache
  Catalog --> LayoutCache
  LayoutCache --> Layout
  EvText --> AnimEval
  Layout --> AnimEval
  Layout --> UI
  Layout --> Raster
  EvText --> Raster
  AnimEval --> Raster
  Raster --> Adapter
```

---

## 2. 縦書き・日本語組版コア設計

### 2.1 論理軸 `(inline, block)` による横書き・縦書きの統一座標設計

`nade_typography::layout` 内部の折り返し・行揃え・行送り・禁則・両端揃え・基準点配置はすべて **論理座標系 `(inline, block)`** 上で単一実装し、`TextLayout` 生成の最終境界でのみ物理ローカル座標 `(x, y)`（画面空間と同じ右が `+X`、下が `+Y`）へ射影する。

```
HorizontalTb (横書き: 左→右, 行送り 上→下)
  inline 軸: +X （開始=左, 終了=右）
  block  軸: +Y （開始=上, 終了=下）

VerticalRl (縦書き: 上→下, 行送り 右→左)
  inline 軸: +Y （開始=上, 終了=下）
  block  軸: -X （開始=右, 終了=左）
```

論理座標 `(inline, block)` から物理ローカル座標 `(x, y)` への変換は以下の通り実装されている。

- `WritingMode::HorizontalTb`:
  `x = inline`, `y = block`
- `WritingMode::VerticalRl`:
  `x = -block`, `y = inline`

行の `block` 座標（`LaidOutLine::baseline_or_center`）は、横書き時はベースライン、縦書き時は行の中心軸を表す。

| 概念 | `HorizontalTb` | `VerticalRl` |
| --- | --- | --- |
| `inline` 進行方向 | 左 → 右 (`+X`) | 上 → 下 (`+Y`) |
| `block` 進行方向（改行） | 上 → 下 (`+Y`) | 右 → 左 (`-X`) |
| エリアの行長上限 (`area.inline`) | `width` | `height` |
| エリアのブロック上限 (`area.block`) | `height` | `width` |
| `TextAlign::Start` | 左揃え（RTL段落時は右揃え） | 上揃え |
| `TextAlign::End` | 右揃え（RTL段落時は左揃え） | 下揃え |
| `BlockAlign::Start` | 上端基準 | 右端基準（1行目の右側） |
| 装飾線 `underline` | ベースライン下 (`+0.12 em`) | 列右側（傍線: `-block + ascent + thickness * 0.6`） |
| 装飾線 `strikethrough` | ベースライン上 (`-0.35 * ascent`) | 列中心軸 (`-block`) |

### 2.2 `harfrust` による横/縦シェーピングと `skrifa` 縦書き原点計算

#### シェーピングパイプライン (`shaper::shape_line`)

1. **ラン分割 (Itemization)**:
   ハード改行で分割された各段落をまず **`ParagraphBidi::new`** で段落単位に UAX #9 解決（`levels`, `classes`, `base_level`。`is_inner_paragraph_separator` 該当文字 `U+001C..=U+001E`, `U+0085` 等で `info.paragraphs.len() > 1` となった場合は、それらを一時的にスペース `' '` へ置換したテキストで段落全体の P2/P3 `base_level` を決定し、`BidiInfo::new(text, Some(base_level))` を再実行して全セグメントで一貫した `base_level` を維持）し、折り返し後の各行に対して `ParagraphBidi::line_levels` で行単位の UAX #9 ルール L1（行末・段落区切りおよびその前の空白・分離制御文字を `base_level` へ戻す）を適用してから視覚順並び替えとラン分割を行う。これにより、ソフトラップをまたぐ埋め込み・上書き・分離（RLO/PDF, RLI/PDI）や中立文字の方向コンテキストが折り返し行にも引き継がれる。書記素クラスタ走査時は以下の属性境界で `ShapedRun` に分割する。
   - `StyleTable` 上のスタイルセグメント（`style` インデックス）
   - 解決済み `ResolvedFontData`（フォントフォールバックの切り替わり）
   - `unicode-bidi` による BiDi 埋め込みレベル（`level`、縦書き時は常に `0`）
   - `GlyphOrientation`（`Upright` / `Sideways` / `TateChuYoko`）
   - 縦中横ユニット番号 (`tcy_unit: Option<u32>`)
   - 合成スモールキャップス時のサイズ倍率 (`SYNTHETIC_SMALL_CAPS_SCALE = 0.75`) およびネイティブ `smcp` フラグ
2. **OpenType フィーチャーと方向設定 (`shaping_features`)**:
   - `OpenTypeFeatures`（`kerning`, `proportional_metrics`, `tabular_figures`, `ligatures`, `small_caps`）を基準とする。
   - 横書き時: `Direction::LeftToRight` または `Direction::RightToLeft`、`kern`, `liga`（既定有効）、`palt`（`proportional_metrics` 時）、`tnum`（`tabular_figures` 時）、`smcp`（`small_caps` 時）。
   - 縦書き正立ラン (`WritingMode::VerticalRl` かつ `GlyphOrientation::Upright`):
     - `Direction::TopToBottom` でシェーピング。
     - `kern` を **`vkrn`** に置き換え、**`vert`**, **`vrt2`** を自動有効化、さらに `proportional_metrics` 有効時は `palt` ではなく **`vpal`** を有効化する。
   - 縦書き横転ラン (`Sideways`) および縦中横ラン (`TateChuYoko`):
     - `Direction::LeftToRight`（`vert`/`vrt2` 無効）で横書きシェーピングし、`layout::place_line` で回転 (`90.0°`) または 1em スロット横組み配置を行う。
   - 可変フォント軸 (`effective_variations`):
     - `FontSpec::variations` を適用し、フォントが `wght` 軸を持ちかつ `spec.variation(FontTag::WEIGHT)` が未指定なら `spec.clamped_weight()` を自動的に `wght` に供給する。

#### 縦書き原点計算 (`VerticalOriginFuncs`)

`Direction::TopToBottom` のシェーピング時、`harfrust::font::FontFuncs` を実装した `VerticalOriginFuncs` により、以下の優先順で各グリフの縦書き原点を解決する。

1. **第 1・第 2 優先 (`VORG` テーブル / `vmtx` + `vhea`)**:
   `font.vorg().is_ok()`（CFF フォントの `VORG`）または `font.vmtx().is_ok() && font.vhea().is_ok()`（TrueType 系 `vmtx` + `vhea`）を満たす場合、`harfrust` 組み込みの `builtin.vertical_origin(glyph)` に委譲する（可変フォントの `VVAR` デルタも適用される）。
2. **第 3 優先（縦書きテーブル欠落時のフォールバック）**:
   欧文フォントなど縦書きテーブルを持たない場合、`x = builtin.advance_width(glyph) / 2`、`y = ascent_units`（`skrifa` メトリクスの `ascent`）を縦書き原点として返し、em ボックスがペン位置からぶら下がり行中心軸上に揃うよう配置する。

#### `FontCatalog`（安全な `memmap2` ゼロコピー & ビットマップ専用絵文字除外）

- **メモリマップ (`FontBytes::from_file`)**: ファイルを 1 回だけオープンし、`canonicalize()` でパスを解決して判定する（`canonicalize()` に失敗した場合は未解決パスを `is_system_readonly_font_path` へ渡さず、即座に `read_whole_file` によるヒープ読込へフォールバックする）。実行中のファイル切詰め/上書きによる未定義動作を防ぐため、長寿命の `memmap2::Mmap` 読み取り専用マップは **OS 管理の読み取り専用システムフォントディレクトリ**（`is_system_readonly_font_path`: macOS `/System/Library/Fonts`・`/System/Library/AssetsV2`、Linux `/usr/share/fonts`・`/usr/local/share/fonts`、Windows `%SystemRoot%\Fonts`）かつ **ファイルサイズ `>= MIN_MAPPED_FONT_BYTES`（`16 MiB`）** のみに限定される（`fontdb::Database::with_face_data` はフォールバック charmap 検査時に一時的なマップのみを使用）。カスタムフォント（`custom_path`）・ユーザー書き込み可能ディレクトリのフォント・16 MiB 未満のファイルおよびマップ失敗時はすべて `read_whole_file`（初期予約上限 `MAX_RESERVE = 256 MiB`）でヒープへ読み込まれる。バンドル 3 フォント（`Rubik/Rubik_regular.ttf`, `Inter/Inter_regular.otf`, `JetBrainsMono/JetBrainsMono-Regular.ttf`）は `include_bytes!` による静的バイナリ共有ビュー（`EMBEDDED_FONTS`）として常に利用可能。
- **描画可能輪郭検査と競合安全キャッシュ (`FontCatalog::{face_bytes, load_path_bytes, custom_face}`, `ResolvedFontData::can_draw` / `FontCatalog::primary_can_draw`)**: `face_bytes`・`load_path_bytes`・`custom_face` はそれぞれ `write_lock(...).entry(...).or_insert(...).clone()` を用いた原子的な挿入・取得を行い、初回ロードでスレッド競合が起きても全呼び出し元がカタログ保持の一意な `FontBytes`（および `CustomFace`）を共有して `FontBytes::address()` の安定性を保証する。`font_has_bitmap_or_color_tables` で `sbix` / `CBDT` / `EBDT` / `COLR` / `SVG ` テーブルの有無を判定し、これらのテーブルを持たない純粋なモノクロベクタフォントでは、マップ済みグリフすべて（`U+2800` Braille Pattern Blank 等の意図的な空グリフを含む）を描画可能として受け入れる。一方、ビットマップ/カラーテーブルを持つフォントでは `is_inkless(ch)` または `glyph_has_outline`（`skrifa::outline_glyphs` 上で `line_to` / `quad_to` / `curve_to` を持つこと）を要求し、輪郭を持たないビットマップ専用カラー絵文字（Apple Color Emoji、Noto Color Emoji 等）をスキップして `TextLayout::has_missing_font` を立てる。判定結果は `FontBytes::address()`（共有バイト列のアドレス）ベースの `drawable_cache` (`(address, face_index, ch)`) および `color_table_cache` (`(address, face_index)`) でキャッシュするため、`primary_can_draw` の `primary` は `FontCatalog` が生涯保持する `FontBytes` 由来のフェイスであることが前提となる。

### 2.3 `TextOrientation` と縦中横（Tate-Chu-Yoko）

#### `TextOrientation`（文字向き制御）

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextOrientation {
  /// CJK upright, Latin and other horizontal scripts rotated sideways (UAX #50).
  #[default]
  Mixed,
  /// Every glyph upright.
  Upright,
  /// Every glyph rotated 90° clockwise.
  Sideways,
}
```

- `CharacterStyle::text_orientation` で指定する（横書き時は無視）。
- `Mixed` 時は `shaper::is_vertical_upright(ch)`（UAX #50 の `U` / `Tu` / `Tr` 相当のコンパクト判定テーブル）で漢字・仮名・ハングル・全角文字・CJK 約物・一部記号を `GlyphOrientation::Upright`、半角英数・半角記号を `GlyphOrientation::Sideways`（時計回り 90° 回転）へ振り分ける。

#### 縦中横（スパン明示 + 自動半角数字桁数検出）

1. **スパン明示 (`CharacterStyle::tate_chu_yoko: bool`)**:
   連続する `tate_chu_yoko = true` の書記素クラスタ列を 1 つの縦中横ユニット（`TcyKey::Manual`）としてまとめる。
2. **自動半角数字桁数検出 (`ParagraphStyle::auto_tate_chu_yoko_digits: u8`)**:
   - **デフォルトは `0`**（既存の縦書きテキストの予期しないリフローを防ぐためオプトイン、`0..=4` 等、一般的には `2` を指定）。
   - `WritingMode::VerticalRl` かつ `auto_tate_chu_yoko_digits > 0` のとき、`shaper::auto_tate_chu_yoko_runs` が全書記素を走査し、前後に ASCII 英数字や小数点/桁区切り（`.` / `,` + 数字）が連接しない `1..=max_digits` 桁の純粋な半角数字列を検出する。ただし手動 `tate_chu_yoko` または `text_orientation != TextOrientation::Mixed`（明示的 `Upright`/`Sideways`）が指定された範囲は自動検出の対象外となる。
3. **縦中横のレイアウト計算 (`layout::place_tate_chu_yoko`)**:
   - 横書きシェーピング結果の全幅 `width` が `em_width = font_size * horizontal_scale` を超える場合、**水平圧縮（下限 `MIN_TATE_CHU_YOKO_COMPRESS = 0.4`）** を適用して 1em 幅への収容を試みる。
   - インライン軸上では `slot = font_size * vertical_scale`（1em 分）の単一スロットとして扱い、行折り返し・均等割り付け・アニメーターのトラッキング/グループ化でユニットが途中で分断されない。各クラスタはスロット内の水平スライスを `LaidOutCluster::bounds` として保持するため、文字間クリックや部分選択も可能。

### 2.4 `BoxMode`、UAX #14 禁則処理、行揃え・基準点固定

#### `BoxMode`, `OverflowMode`, `LineBreakMode`, `ParagraphStyle`

```rust
pub enum OverflowMode {
  #[default]
  Visible,
  Clip,
  ShrinkToFit,
}

pub enum BoxMode {
  #[default]
  Point,
  Area {
    width: f32,
    height: f32,
    overflow: OverflowMode,
  },
}

pub enum LineBreakMode {
  /// UAX #14 opportunities plus Japanese kinsoku (禁則) rules.
  #[default]
  Normal,
  /// Break between any two grapheme clusters.
  Anywhere,
}

pub enum LineHeightMode {
  Auto(f32),  // Default: Auto(1.2)
  Fixed(f32),
}

pub struct ParagraphStyle {
  pub writing_mode: WritingMode,
  pub box_mode: BoxMode,
  pub alignment: TextAlign,
  pub block_alignment: BlockAlign,
  pub line_height: LineHeightMode,
  pub paragraph_spacing: f32,
  pub line_break: LineBreakMode,
  pub auto_tate_chu_yoko_digits: u8, // Default: 0
}
```

- **ハード改行 (`line_ranges`)**: `\n`, `\r\n`, 単独の `\r`, `\u{2028}` (Line Separator), `\u{2029}` (Paragraph Separator) で段落を分割する。
- **段落単位 BiDi 解決 (`ParagraphBidi` / `LaidOutLine::is_rtl`)**: 横書き時、各段落を `ParagraphBidi::new` で 1 回解決して最初の強方向文字（UAX #9 P2/P3）で段落方向を決定（`is_inner_paragraph_separator` 該当の `U+001C..=U+001E` や `U+0085` により `info.paragraphs.len() > 1` となった場合は、それらを一時的にスペースへ置換して段落全体の P2/P3 `base_level` を求めてから `Some(base_level)` で再実行し、全セグメントの基準レベルを統一）し、折り返し後の各行へ UAX #9 ルール L1（`ParagraphBidi::line_levels`）を適用した上で視覚順へ並び替える（縦書き時は常に `false`）。`TextAlign::Start` / `End` はこの段落方向に従う。
- **混在方向行のトラッキング・手動カーニングと RTL エリア折り返し幅 (`layout::place_line`, `wrap_paragraph`)**: 均一トラッキングは視覚順で隣接するクラスタ間（行の視覚的末尾を除く各クラスタの `+inline` 側 `space_after`）に 1 回ずつ挿入されるため、LTR/RTL 境界でも隙間が重複・欠落しない。一方、手動 `KerningOverride` は論理順のペアを開く（LTR クラスタは `space_after`、RTL クラスタは左側 `space_before` に加算）。`place_line` は末尾の折りたたみ可能空白（`is_collapsible_space`）を除いた最後の非空白論理クラスタ開始位置 `last_logical_start` を求め、`cluster.byte_range.start < last_logical_start` のときのみ手動カーニングを出力することで、ソフトラップ行末にぶら下がる空白の直前や最後の非空白クラスタ以降にカーニングが挿入されるのを防ぐ。`PendingCluster` は視覚順に依存しない `tracking_gap` と `manual_kerning` を保持しており、`wrap_paragraph` は各クラスタの純粋な送り幅 `inline_advance - space_before - space_after` に論理隣接ペア間のギャップ（行の論理末尾後は除く）を加算して適合幅を計測する。これにより単一方向の LTR/RTL 行では折り返し幅が厳密に一致（混在方向の方向境界スパンは論理基準で近似）し、RTL 段落での 1 行目オーバーフローや早すぎる折り返しを防ぐ。
- **`OverflowMode::ShrinkToFit`**: 最小スケール定数 **`MIN_SHRINK_SCALE = 0.1`**、12 段階の二分探索（`SHRINK_ITERATIONS = 12`）により、単語途中改行なし・ブロック高さ以内に収まる最大スケールを探索する（フォントサイズ・ベースラインシフト・疑似太字・装飾線太さ・固定行送り・段落間隔を縮小し、`TextLayout::shrink_scale` に記録。ラスタライザ側の `StrokePass` でもオフセットおよびアニメーター適用後のストローク幅 `effective_width` へ `shrink_scale` を乗算する）。
- **UAX #14 禁則処理 (`wrap_paragraph`)**:
  - `LineBreakMode::Normal` では `unicode-linebreak` の改行機会から、行頭禁則文字（`KINSOKU_START`）と行末禁則文字（`KINSOKU_END`）の境界を除外して **追い出し（Push-out）** を行う。
  - 句読点（`HANGING_PUNCTUATION = "、。，．"`）が行末で 1 クラスタだけ溢れる場合は **ぶら下げ（Hanging punctuation）** として同一行末に配置し、行揃え計算からは除外する。
  - **重要**: `OverflowMode::Clip` 時はぶら下げを無効化（`hanging = false`）し、クリップ境界で句読点が消えないよう内側に折り返す。
  - ボックス幅より長い単語は `kinsoku_ok` を尊重しつつ書記素クラスタ単位で強制改行する。

#### `TextAlign` と `BlockAlign` による基準点固定

```rust
pub enum TextAlign {
  #[default]
  Start,
  Center,
  End,
  Justify,
}

pub enum BlockAlign {
  #[default]
  Start,
  Center,
  End,
  FirstBaseline,
}
```

※ `BlockAlign` 自体の `Default` は `Start` だが、`ParagraphStyle::default()` は既存テキストレイヤーとの後方互換のため `block_alignment: BlockAlign::Center` を既定値としている。

- **Point テキスト (`BoxMode::Point`)**:
  - `inline_start`: `TextAlign::Start`/`Justify` では開始端を `0`（RTL 段落時は右端を `0`）、`Center` では行中央を `0`、`End` では終端を `0` に配置する。
  - `block_offset`: `BlockAlign::Start` で 1 行目上端、`Center` で全行のブロック中央、`End` で最終行下端、`FirstBaseline` で 1 行目のベースライン/中心軸をローカル原点 `0` に固定する。
- **Area テキスト (`BoxMode::Area`)**:
  - 幅 `width`・高さ `height` のエリア中心をローカル原点 `(0, 0)`（範囲 `[-width/2, +width/2] × [-height/2, +height/2]`）とし、その枠内で `alignment`（`Justify` は段落末尾行以外の折り返し行を均等割付）と `block_alignment`（`FirstBaseline` は `Start` と同等）に従って配置する。

---

## 3. データモデル & 後方互換性

### 3.1 コアデータ構造 (`crates/typography/src/model`)

すべてのドキュメント型は `serde::{Serialize, Deserialize}`（および `#[serde(default)]`）、`PartialEq`, `Clone`, `Debug` を実装し、`nade_domain` の Undo/Redo スナップショットや `.nade` 保存と連携する。

#### `TextDocument`

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextDocument {
  /// Content when the source text track has no keys. (Default: "Text")
  pub text: String,
  pub default_style: CharacterStyle,
  /// Style overrides over `text` (byte offsets). Later spans win.
  pub spans: Vec<StyleSpan>,
  pub kerning_overrides: Vec<KerningOverride>,
  pub paragraph: ParagraphStyle,
  pub appearance: TextAppearance,
  pub animation: TextAnimation,
  pub source_text: SourceTextTrack,
  /// Evaluated in order; later animators stack on earlier ones.
  pub animators: Vec<TextAnimator>,
}
```

#### `FontSpec`, `FontTag`, `OpenTypeFeatures` (`model/font.rs`)

```rust
pub struct FontTag([u8; 4]); // WEIGHT="wght", WIDTH="wdth", SLANT="slnt", ITALIC="ital", OPTICAL_SIZE="opsz"

pub struct FontVariationAxisValue {
  pub tag: FontTag,
  pub value: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontSpec {
  pub family: String,           // Default: "Rubik" (DEFAULT_FONT_FAMILY)
  pub weight: u16,              // 100..=900, Default: 400 (DEFAULT_FONT_WEIGHT)
  pub italic: bool,             // Default: false
  pub custom_path: Option<PathBuf>,
  pub fallback_families: Vec<String>,
  pub variations: Vec<FontVariationAxisValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenTypeFeatures {
  pub kerning: bool,              // Default: true (`kern` / vertical `vkrn`)
  pub proportional_metrics: bool, // Default: false (`palt` / vertical `vpal`)
  pub tabular_figures: bool,      // Default: false (`tnum`)
  pub ligatures: bool,            // Default: true (`liga`)
  pub small_caps: bool,           // Default: false (`smcp`)
}
```

- 解決優先順（`FontCatalog::resolve_font`）: `custom_path` → `family` + `weight` + `italic` → `fallback_families` → バンドルデフォルト（`"Rubik"`）。該当フォント未検出時は `ResolvedFont::is_missing = true` となる。

#### `CharacterStyle`, `CharacterStylePatch`, `StyleSpan`, `KerningOverride` (`model/style.rs`, `model/rich_text.rs`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TextDecoration {
  pub underline: bool,
  pub strikethrough: bool,
  pub color: Option<[f32; 4]>,
  /// Line thickness in px. `0.0` = automatic (`max(em / 14.0, 1.0)`).
  pub thickness: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterStyle {
  pub font: FontSpec,
  pub font_size: f32,           // Default: 48.0 (DEFAULT_FONT_SIZE)
  pub tracking: f32,            // 1/1000 em, Default: 0.0
  pub horizontal_scale: f32,    // Default: 1.0
  pub vertical_scale: f32,      // Default: 1.0
  pub baseline_shift: f32,      // px, Default: 0.0
  pub faux_bold: f32,           // px outline expansion, Default: 0.0
  pub faux_italic: f32,         // degrees, Default: 0.0
  pub text_transform: TextTransform,
  pub features: OpenTypeFeatures,
  pub text_orientation: TextOrientation,
  pub tate_chu_yoko: bool,
  pub decoration: TextDecoration,
  pub fill_color: Option<[f32; 4]>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StyleSpan {
  pub start: usize,
  pub end: usize,
  pub style: CharacterStylePatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct KerningOverride {
  pub byte_offset: usize,
  pub value: f32, // 1/1000 em
}
```

- `CharacterStylePatch` は `CharacterStyle` の各属性（`font_family`, `font_weight`, `italic`, `font_custom_path`, `fallback_families`, `variations`, `font_size`, `tracking`, `horizontal_scale`, `vertical_scale`, `baseline_shift`, `faux_bold`, `faux_italic`, `text_transform`, `kerning`, `proportional_metrics`, `tabular_figures`, `ligatures`, `small_caps`, `text_orientation`, `tate_chu_yoko`, `underline`, `strikethrough`, `decoration_color`, `decoration_thickness`, `fill_color`）を `Option` で表現し、`merge`, `apply_to`, `applied`, `diff` を提供する。`font_family` を設定して `font_custom_path` が未指定の場合、ベース側の `custom_path` はクリアされる。

#### `EvaluatedText`, `TextAnimation`, `SourceTextTrack`

```rust
pub struct EvaluatedText {
  pub time: f32,
  pub text: String,
  pub default_style: CharacterStyle,
  pub spans: Vec<StyleSpan>,
  pub kerning_overrides: Vec<KerningOverride>,
  pub paragraph: ParagraphStyle,
  pub appearance: TextAppearance,
  pub animators: Vec<EvaluatedAnimator>,
}

pub struct TextAnimation {
  pub font_size: AnimationCurve,
  pub tracking: AnimationCurve,
  pub line_height: AnimationCurve,
  pub fill_color: [AnimationCurve; 4],
  pub stroke_widths: Vec<(u32, AnimationCurve)>,
  pub stroke_colors: Vec<(u32, [AnimationCurve; 4])>,
  pub variations: Vec<(FontTag, AnimationCurve)>,
}

pub struct SourceTextTrack {
  pub keys: Vec<SourceTextKey>,
}

pub struct SourceTextKey {
  pub time: f32,
  pub text: String,
  pub spans: Vec<StyleSpan>,
}
```

`SourceTextTrack` はカスタム `Deserialize` により不正入力を正規化する（非有限 `time` のキーを除外、`f32::total_cmp` で安定ソート、`KEY_TIME_EPSILON` 以内のキーは後続キーでマージ）。また `TextStroke::id`（`TextAppearance::add_stroke`）・`TextAnimator::id`（`TextDocument::next_animator_id`）の採番には `u32::MAX` 飽和時もパニック・ラップしない `next_free_id`（`max + 1` または最小の未使用 ID）を使用する。

### 3.2 `InstanceContent::Text(Box<TextDocument>)` 統合と旧 `.nade` 互換戦略

#### `nade_domain` 側の統合 (`crates/domain/src/instance.rs`, `project.rs`)

```rust
#[serde(from = "InstanceContentWire")]
pub enum InstanceContent {
  #[default]
  Empty,
  Text(Box<TextDocument>),
  Solid { width: f32, height: f32, color: [f32; 4] },
  Media(MediaSource),
  Composition(CompositionId),
}
```

- `InstanceKey` に `InstanceKey::Text(TextKeyRef)`（`TextKeyRef::Curve { curve: usize, id: u64 }` / `TextKeyRef::SourceText { index: usize }`）を追加し、タイムラインのキー選択・ドラッグ中にキー時刻が隣接キーでクランプされてもハンドルが追従し続ける設計としている。
- `Instance::add_effect` も同様に `next_free_id` を用いて `u32::MAX` でのオーバーフローを回避し、`Project::open` は破損・悪意ある JSON による OOM 確保を防ぐため **`MAX_PROJECT_NODES = 1_000_000`** を超過するノード数を `InvalidData` エラーとして拒否する。
- `Instance` の操作メソッドが `TextDocument` へ伝播する：
  - `Instance::move_to(start)`: `document.shift_times(delta)` でプロパティカーブ・`SourceTextTrack`・全 `TextAnimator` のキー時刻を同期移動。
  - `Instance::key_times()`: `document.key_times()` を合流。
  - `Instance::keys_at(time)` / `move_key(key, time)` / `move_keys_at`: `InstanceKey::Text(TextKeyRef)` 経由で個別キーを移動。
  - `Instance::easy_ease(time)`: `document.easy_ease(time)` を呼び出し（`SourceTextTrack` は離散 Hold 専用のため除外）。
  - `Instance::split_at(time)`: クローンによりキーフレームを保持したまま分割。
- `crates/renderer/src/scene.rs` の `LayerKind` は `LayerKind::Text(Box<EvaluatedText>)` を保持し、`Scene::from_composition` 内で `document.evaluate(time)` を 1 回評価して格納する。

#### 旧 `.nade` (v2 → v3) 互換デシリアライズ (`TextWire`)

`crates/domain/src/project.rs` の `PROJECT_FORMAT` は `3` である。v2 の `.nade` ファイルに保存されているフラット JSON（`text`, `font_path`, `font_size`, `spacing`, `fill_color`）を無劣化かつ厳格なエラー報告付きで読み込むため、`#[serde(untagged)]` ではなく **`TextWire` の明示的 JSON マップキー判別** を実装している。

- デシリアライズ時、まず `serde_json::Value` のオブジェクトキーを検査する：
  - 空オブジェクト `{}`（`"invalid text document: empty object"`）およびレガシーでなく `TextWire::DOCUMENT_KEYS`（`text`, `default_style`, `paragraph`, `appearance`, `spans`, `kerning_overrides`, `animation`, `source_text`, `animators`）を 1 つも含まない未知キーのみのオブジェクト（`"invalid text document: no recognized text fields"`）をエラーとして拒否し、破損データが黙ってデフォルト `TextDocument` に化けるのを防ぐ。
  - レガシー専用キー（`LEGACY_KEYS = ["font_path", "spacing"]`）を含み、かつ v3 キー（`MODERN_KEYS = ["default_style", "paragraph"]`）を含まない場合のみ `LegacyText`（`#[serde(deny_unknown_fields)]`）として厳密にデコードする（破損したレガシーオブジェクトが黙ってデフォルト `TextDocument` に化けるのを防ぐ）。
  - それ以外は `TextWire::Modern(Box<TextDocument>)` としてフィールド単位の診断メッセージを保ったままデコードする。
- `LegacyText` からの変換 (`TextDocument::from_legacy`)：
  1. `text` ← `legacy.text`
  2. `default_style.font` ← `FontSpec::from_legacy_path(&legacy.font_path)`（`assets/fonts/...` 配下はファミリ名へ正規化し `custom_path = None`）
  3. `default_style.font_size` ← `legacy.font_size`（非正・非有限時は `DEFAULT_FONT_SIZE = 48.0`）
  4. `default_style.tracking` ← `legacy.spacing / font_size * 1000.0`（旧ピクセル単位文字間を 1/1000 em に換算）
  5. `appearance.fill` ← `FillStyle::Solid(legacy.fill_color)`
  6. `paragraph.alignment` ← `TextAlign::Center`, `paragraph.block_alignment` ← `BlockAlign::Center`（`ParagraphStyle::default()` 既定値と合わせて旧 `draw_text` の中央基準と一致）
- シリアライズ時は常に最新の v3 `TextDocument` 形式で書き出される。

---

## 4. アピアランス・合成パイプライン

### 4.1 オフスクリーン多パス合成と 3 領域合成の原理

1 文字ずつキャンバスへ直接塗る方式では、負のトラッキングや合字で隣接文字のストロークが前の文字の塗りを侵食し、半透明文字・半透明ストロークでは重複部が濃く変色する。これを根本解決するため、`nade_text_render::rasterizer::render_text_layer`（および `render_text_layer_cached`）は、レイヤーが触れ得る最小キャンバス領域（クリップ適用後）の **Premultiplied RGBA (`Vec<[f32; 4]>`) オフスクリーンバッファ `TextLayer`** 上で以下の 5 パス合成を実行する。なお、グリフおよびストロークの全作業バッファは背景ボックス余白を含まない **最小インク部分矩形 `glyph_rect`（`GlyphTarget`、`GlyphTarget::for_each` で除算/剰余なしの行優先走査）** に限定され、`backdrop` 退避バッファは一切確保しない。**ストローク無し（`self.strokes.is_empty()`）時は `outside` / `inside` バッファも確保せず `layer.pixels` へ直接塗りを合成する高速パス** を通る。

```mermaid
flowchart TD
  Start["LayerBounds 計算 + Premultiplied RGBA<br/>TextLayer バッファ確保 ([0, 0, 0, 0])"]
  Pass1["Pass 1: 座布団 (TextBackground)<br/>Block / PerLine 矩形を n=4 超楕円角丸 +<br/>内側枠線で max 統合合成 (clip_rect 非適用)"]
  Fast{"self.strokes.is_empty()?"}
  FastFill["高速パス: 塗りを layer.pixels へ直接合成<br/>(outside/inside 確保なし)"]
  Branches{"appearance.paint_order<br/>(glyph_rect 領域のみ)"}
  Split["3 領域へ分離して透明 [0; 4] 上へ評価<br/>outside (O): 全ストローク (q 領域)<br/>inside (I): Center ストローク + 塗り (p 領域)<br/>※layer.pixels は背景 D として未変更保持 (backdrop 確保なし)"]
  Mix["3 領域混合: p*I + q*O + (1 - p*I_a - q*O_a).max(0)*D<br/>(p = max_g(o_g*m_g), q = 1-p または shared_q)<br/>Area Clip 時は D + (mixed - D) * clip"]
  Pass5["Pass 5: 装飾線 (Underline / Strikethrough)<br/>連続クラスタを統合した矩形を合成<br/>(Area Clip 適用)"]
  Comp["nade_renderer::text::draw_text<br/>TextLayer を layer.opacity & BlendMode で<br/>メインキャンバスへ 1 回だけ合成"]

  Start --> Pass1 --> Fast
  Fast -->|true| FastFill --> Pass5
  Fast -->|false| Branches
  Branches -->|FillOverStroke / StrokeOverFill| Split --> Mix --> Pass5 --> Comp
```

#### 半透明境界のハロ（edge halo）とフェード時抜落ち・滲みを防ぐ 3 領域合成 `(p, q, 1 - p - q)`

従来の「ストロークから塗りを差し引く `S * (1 - F)` の上から塗りを `SourceOver` する」単純法では、完全不透明の塗りと完全不透明の `Outside` ストロークの境界（半カバーピクセル `p = 0.5`）においてアルファが `1 - p(1 - p) = 0.75` に落ち込み、25% の暗い/薄い縁ハロが発生していた。
実装（`crates/text_render/src/rasterizer/layer.rs`）ではこれを完全に解消し、さらに背景 `backdrop` バッファのコピーも不要にするため、各ピクセルを不透明度で重み付けした **3 つの排反部分 `(p, q, 1 - p - q)`**――**グリフ部 `p = part[i] = max_g(o_g * m_g)`**、**ストローク部 `q <= 1 - p`**、**背景部 `1 - p - q`**――として扱い、`outside` (`O`) と `inside` (`I`) の双方を透明 `[0.0; 4]` 上に合成して、最後に未変更の `layer.pixels`（背景 `D`）と混合している（文字ごとの `GlyphFillMask` / `fill_masks` および `StrokeLayer` 列挙型は廃止され、`StrokeBuffers` が `faded: bool` で単一管理する）。

1. 全グリフのフェード済み塗りカバレッジを `p = part[i] = max_g(o_g * m_g)` へ max 統合する。
2. `outside` (`O`) と `inside` (`I`) はともに透明 `[0.0; 4]` で確保し、Pass 1 完了時点の `layer.pixels` は背景 `D` として最後の合成まで手を加えず保持する（`backdrop` 退避バッファは不要）。
3. **`Pass::Strokes`** と **`Pass::Fill`** を `appearance.paint_order` に従い `glyph_rect` 上で実行：
   - `PaintOrder::FillOverStroke`（デフォルト）：ストローク群 → 塗り
   - `PaintOrder::StrokeOverFill`：塗り → ストローク群
   - **フェード文字を含まない場合 (`!fades`)**：`q = (1.0 - p).max(0.0)` とし、各 `TextStroke` を `O` へカバレッジ `s` で、`StrokePosition::Center` は `I` へも `p > 0` でブレンドする。
   - **フェード文字を含む場合 (`fades`)**：各グリフ `g`（不透明度 `o_g`）が自身の未フェードストロークカバレッジ `s_g`（ドロップシルエット含む）をピクセルの `p` で分割し、`outside_g = s_g * (o_g - p).max(0.0)` を `outside_cov` へ、`Center` ストローク時は `inside_g = s_g * o_g.min(p)` を `inside_cov` へ max 統合する。単一ストローク時は `q = (1.0 - p).max(0.0)`、複数ストローク時（`strokes.len() > 1`）は `accumulate_shared_q`（共通ヘルパー `glyph_stroke_coverage` を使用）の軽量プリパスでグリフ単位の `scratch: Vec<u8>` のみを使って画素ごとの `shared_q`（`q = max_{k,g: s_{k,g} > 0}((o_g - p).max(0.0)).min(1.0 - p)`）を算出し（旧 `precomputed: Vec<StrokeBuffers>` は撤去）、それぞれ `StrokeBuffers::amounts` で `/ q`（`O`）と `/ p`（`I`、`PART_EPSILON = 1e-6` ガード付き）の条件付きカバレッジでブレンドする。`Pass::Strokes` ではスコープ内で **1 つの `StrokeBuffers` のみ** を確保して全ストロークで再利用し、`inside_cov` / `inside_owner` は `fades && has_center`（`StrokePosition::Center` を含む場合）のみ確保、さらに `dirty` フラグにより初期確保直後の `.fill(...)` クリアを省略して 2 本目以降のストローク前のみリセットする。これにより、均一フェード時の隣接ストローク滲み出しと非対称フェード時の隣接穴抜きの双方を防ぎつつ、多重ストローク時も外側ストロークが内側フェードストローク越しに透けず、中間メモリ確保も最小化する。
   - `Pass::Fill` は `I` へ条件付きカバレッジ `1.0` でブレンドする（不透明度 `o_g` は既に `p` に含まれるため）。
4. 最後に **`mixed = p * I + q * O + (1.0 - p * I_a - q * O_a).max(0.0) * D`** で合成する（`OverflowMode::Clip` 時は `clip` マスクで `D + (mixed - D) * clip` としてアンチエイリアスクリップ）。これにより、不透明な塗りと不透明な `Outside` ストロークの境界でもアルファは常に `1.0` となりハロが出ず、半透明塗りや `StrokeOverFill`、アニメーターのフェード・多重袋文字時にも破綻しない。

### 4.2 多重ストローク (`TextStroke`) と均一幅ラスタライズ

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StrokeJoin {
  #[default]
  Round,
  Miter,
  Bevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StrokePosition {
  #[default]
  Outside,
  Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PaintOrder {
  #[default]
  FillOverStroke,
  StrokeOverFill,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextStroke {
  pub id: u32,           // TextAnimation::stroke_widths / stroke_colors 用安定ID
  pub enabled: bool,     // Default: true
  pub color: [f32; 4],   // Default: BLACK [0, 0, 0, 1]
  pub width: f32,        // px, Default: 4.0
  pub position: StrokePosition,
  pub join: StrokeJoin,
  pub miter_limit: f32,  // Default: 4.0
  pub offset: [f32; 2],  // px (drop-stroke), Default: [0.0, 0.0]
}
```

- **積層順**: `TextAppearance::strokes` は先頭が最前面（内側）、末尾が最背面（外側）。描画ループは `.rev()` で末尾（外側・背面）から先頭（内側・前面）へ順に合成する。
- **`Outside` ストロークと `ShrinkToFit` / ゼロ幅スキップ**: `StrokePass::effective_width` はアニメーター適用後の幅へ `layout.shrink_scale` を乗算し、`offset` も `shrink_scale` で縮小する。`Outside` ストロークは `2.0 * effective_width` の太さで輪郭中心に展開したカバレッジを渡し、上記の 3 領域合成により内側半分を抜き去る。`effective_width <= 0.0`（`!StrokePass::draws`）となったグリフは `glyph_ink` バウンディング拡張およびドロップシルエット描画の双方をスキップする。
- **ドロップストローク（非ゼロ `offset`）**: `StrokePosition::Outside` かつ `offset != [0.0, 0.0]` の場合、単なる輪郭移動ではなく **「移動先におけるグリフ塗り (`GlyphShape::Fill`) と 2 倍幅ストローク (`GlyphShape::Stroke`) の和集合シルエット（ハードシャドウ）」** を `outside` へ描画し、元の位置の文字背後に隠す。`StrokePosition::Center` の場合はストローク輪郭のみが `offset` 移動する。
- **異方性スケール・傾斜下での均一ストローク幅 (`PreparedGlyph::placed`)**:
  グリフ固有の線形変換（`LaidOutGlyph::linear_transform`：横転回転、`horizontal_scale`/`vertical_scale`・縦中横水平圧縮、`faux_italic` シアー）を **ストローク・疑似太字の展開前にアウトライン座標へ直接焼き込む**。そのうえで、残余の変換（レイヤー行列 × アニメーター行列 × `own.inverse()`）の最大スケール `bake` を `render_size = font_size * bake` に焼き込み、残差 `residual` のみを `zeno` へ渡す。これにより、長体・平体・縦中横圧縮・疑似斜体がかかった文字でも全方向に均一な幅の袋文字が得られ、かつレイヤー拡大やアニメーター拡大に追従したシャープなアウトライン（screen-door 隙間なし）で描画される。

### 4.3 座布団 (`TextBackground`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BackgroundScope {
  #[default]
  Block,
  PerLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextBackground {
  pub enabled: bool,        // Default: false
  pub scope: BackgroundScope,
  pub color: [f32; 4],      // Default: [0.0, 0.0, 0.0, 0.6]
  pub padding: [f32; 4],    // [top, right, bottom, left] px, Default: [8, 16, 8, 16]
  pub corner_radius: f32,   // Default: 0.0
  pub border_width: f32,    // Default: 0.0
  pub border_color: [f32; 4], // Default: WHITE [1, 1, 1, 1]
}
```

- **バウンディング (`background_boxes`)**: `Block` はエリアテキストで `layout_bounds`（エリア枠そのもの）、ポイントテキストでインクを持つ非空行の和集合。`PerLine` は非空行ごと。それぞれに `padding` を加算する。複数の行ボックスが重なる場合は `coverage.max(outer)` で統合し半透明時に重複部分が濃くならない。`clip_rect` ではクリップしない。
- **連続曲率角丸 (`n = 4` 超楕円) と画面空間 AA (`rasterizer/shape.rs`)**:
  `SQUIRCLE_EXPONENT = 4.0` の超楕円 $|x/r|^4 + |y/r|^4 = 1$ による曲率連続コーナーを採用し、Nade UI（`iced-squircle`）とデザイン言語を統一している。逆アフィン変換 `ScreenMap` の勾配ノルム `gradient_length` からキャンバスピクセル単位の符号付き距離を求めてアンチエイリアスするため、回転・スキュー・拡大時も常に 1px の滑らかなエッジとなる。`border_width > 0` 時は箱の内側（`plate.expand(-border)` と `radius - border`）を差し引いて枠線を描く。

### 4.4 塗りグラデーション (`FillStyle`) & 装飾線 (`TextDecoration`)

```rust
pub enum GradientScope {
  #[default]
  Block,
  PerLine,
  PerGlyph,
}

pub struct GradientStop {
  pub offset: f32,     // 0.0 ..= 1.0
  pub color: [f32; 4], // straight RGBA
}

pub enum FillStyle {
  Solid([f32; 4]), // Default: WHITE [1, 1, 1, 1]
  LinearGradient { angle_deg: f32, stops: Vec<GradientStop>, scope: GradientScope },
  RadialGradient { center: [f32; 2], radius: f32, stops: Vec<GradientStop>, scope: GradientScope },
}
```

- **塗り (`Shader`)**: グラデーションストップは 1024 エントリ（`LUT_SIZE = 1024`）の LUT に **Premultiplied RGBA 空間** でベイク・補間される（透明ストップ境界での黒ずみを防止）。`Block` = `layout_bounds`、`PerLine` = 行 `bounds`、`PerGlyph` = クラスタ `bounds` のローカル座標へ逆行列でマップしてサンプリングする。アニメーターで文字が移動している場合は静止時ローカル座標へ戻してからサンプリングするため、グラデーションが移動文字に追従する。文字単位の `CharacterStyle::fill_color` 上書きがある場合は優先される。
- **装飾線 (`CharacterStyle::decoration: TextDecoration`)**:
  行ごとに先頭・末尾の空白を除外し、同じ種類・太さ・色・不透明度・アニメーター移動オフセットを持つ連続クラスタを 1 本の `DecorationSegment` に統合して Pass 5 で描画する。太さは `decoration.thickness > 0.0` のときその値、それ以外は `(em / 14.0).max(1.0)` px。色は `decoration.color` → クラスタの `fill_color` → レイヤー `FillStyle` の順で解決する。アニメーターの移動・フェードにも追従する。

---

## 5. モーショングラフィックス & リッチテキスト

### 5.1 キーフレームアニメーション & `SourceTextTrack`

`nade_core::AnimationCurve` を再利用し、`nade_domain` のタイムライン移動・分割・Easy Ease（F9）および `InstanceKey` によるタイムライン上ドラッグと完全に統合されている。

- **`AnimationCurve` デシリアライズ正規化と境界ガード (`crates/core/src/animation.rs`)**:
  - `Deserialize` 時に `AnimationCurve::sanitized` を通し、非有限の `time` / `value` を持つキーを除去、非有限の Bezier ハンドルを既定値（`[-DEFAULT_HANDLE_TIME, 0.0]` / `[DEFAULT_HANDLE_TIME, 0.0]`）へ修復、`f32::total_cmp` による安定ソート、`KEY_TIME_EPSILON`（`0.0001`）以内の近接キー統合（後続キー優先）、重複 ID の再採番、および `next_id` の生存全キー ID 超過を保証する。
  - `add_key` / `set_key` / `set_handle` / `shift_times` は非有限入力を拒否する（`add_key` は有効キーと衝突しない番兵 **`AnimationCurve::INVALID_KEY_ID = u64::MAX`** を返し、`set_key` / `set_handle` は近接キーで境界が反転しても `f32::clamp` パニックを起こさず安全にクランプする）。
- **レイヤー単位チャンネル (`TextPropertyChannel`)**:
  `FontSize`, `Tracking`, `LineHeight`, `FillColor(0..4)`, `StrokeWidth(stroke_id)`, `StrokeColor(stroke_id, 0..4)`, `Variation(FontTag)`。
- **`SourceTextTrack`（コンポジション時刻・秒）**:
  `SourceTextKey { time: f32, text: String, spans: Vec<StyleSpan> }` を時刻昇順に保持する（常に離散 Hold 扱い）。`Deserialize` 時は `SourceTextTrack::sanitized` により非有限時刻キーを除去し、`f32::total_cmp` でソートして `KEY_TIME_EPSILON` 以内をマージする（`add_key` / `shift_times` / `move_key` も非有限入力を無視・拒否し、`move_key` は `AnimationCurve::set_key` と対称な `min_time <= max_time` の反転境界ガードで密集キー間のクランプ安全性を保つ）。
  `evaluate_at(time, fallback_text, fallback_spans)` は `key.time <= time + KEY_TIME_EPSILON`（`KEY_TIME_EPSILON = 0.0001`）を満たす最後のキーを返し、**最初のキーより前の時刻（またはキーが空のとき）はフォールバック（`document.text` と `document.spans`）を返す**。キー時刻の基準は他の `AnimationCurve` や `TextAnimator` と同じ **コンポジション時刻（秒）** である。

### 5.2 `TextAnimator`（文字・単語・行アニメーション）

```rust
pub enum RangeUnit {
  #[default]
  Characters,
  CharactersExcludingSpaces,
  Words,
  Lines,
}

pub enum RangeShape {
  #[default]
  Square,
  RampUp,
  RampDown,
  Triangle,
  Round,
  Smooth,
}

pub enum AnchorGrouping {
  #[default]
  Character,
  Word,
  Line,
  All,
}

pub struct RangeSelector {
  pub unit: RangeUnit,
  pub start: f32,          // % (Default: 0.0)
  pub end: f32,            // % (Default: 100.0)
  pub offset: f32,         // % (Default: 0.0)
  pub amount: f32,         // % -100..=100 (Default: 100.0)
  pub shape: RangeShape,
  pub ease_high: f32,      // % -100..=100 (Default: 0.0)
  pub ease_low: f32,       // % -100..=100 (Default: 0.0)
  pub randomize_order: bool,
  pub random_seed: u32,
  pub start_curve: AnimationCurve,
  pub end_curve: AnimationCurve,
  pub offset_curve: AnimationCurve,
  pub amount_curve: AnimationCurve,
  pub ease_high_curve: AnimationCurve,
  pub ease_low_curve: AnimationCurve,
}

pub struct AnimatorProperties {
  pub position: [f32; 2],          // px delta, Default: [0.0, 0.0]
  pub scale: [f32; 2],             // factor, Default: [1.0, 1.0]
  pub rotation: f32,               // deg clockwise, Default: 0.0
  pub skew: f32,                   // deg, Default: 0.0
  pub skew_axis: f32,              // deg, Default: 0.0
  pub opacity: Option<f32>,        // 0..=1
  pub tracking: f32,               // 1/1000 em delta, Default: 0.0
  pub fill_color: Option<[f32; 4]>,
  pub stroke_color: Option<[f32; 4]>,
  pub stroke_width: Option<f32>,   // px
  // + 各プロパティ対応の *_curve / *_curves
}

pub struct TextAnimator {
  pub id: u32,
  pub name: String,
  pub enabled: bool,
  pub selector: RangeSelector,
  pub anchor_grouping: AnchorGrouping,
  /// Percent of group bounds; [0.0, 0.0] = inline center on baseline / column axis.
  pub grouping_alignment: [f32; 2],
  pub properties: AnimatorProperties,
}
```

全 24 チャンネルは `AnimatorChannel` 列挙型（`AnimatorChannel::ALL`）として公開されており、インスペクタおよびタイムラインからキー操作・ストップウォッチトグルが可能。

#### 評価と合成パイプライン (`nade_typography::animator`)

`evaluate_animators` / `evaluate_cluster_animators` / `animate_layout` は以下の手順で各グリフの `GlyphEvalTransform` を算出する：

1. **選択重み $w \in [-1, 1]$ (`EvaluatedRangeSelector::weights`)**:
   `RangeUnit` に基づきクラスタ単位のユニット番号を割り当て（`CharactersExcludingSpaces` では空白重み `0`、`randomize_order` 時は `random_seed` ベースの決定論的 SplitMix シャッフル）、`[start + offset, end + offset]` に対する `RangeShape` と 3 次ベジェ緩和（`ease_low`, `ease_high`）および `amount / 100` を適用する。
2. **トラッキングオフセット (`tracking_offsets`)**:
   加算トラッキング `w * tracking / 1000.0 * font_size` をインライン軸方向へ累積し（縦中横ユニットは 1 スロットとしてまとめて移動）、`TextAlign`（`Start` 固定 / `Center` 固定 / `End` 固定）に合わせて行ごとにオフセットを再配分する。
3. **アンカーグループ (`Groups`)**:
   トラッキング移動後のレイアウト上で `AnchorGrouping` ごとのグループ境界と基準点（`grouping_alignment = [0, 0]` 時はインライン中央・ベースライン/中心軸上、縦中横クラスタはスロット中心）を求め、`grouping_alignment` パーセント分移動したピボットを得る。
4. **スタック合成 (`apply_animator`)**:
   `TextDocument::animators` 順に `position`, `rotation`, `skew`（`±MAX_SKEW_DEG = ±85.0°` にクランプ）を加算、`scale`（`1 + (scale - 1) * w`）と `opacity`（`1 + (opacity - 1) * |w|`）を乗算、`fill_color` / `stroke_color` / `stroke_width` は `TargetBlend`（`ColorBlend` / `WidthBlend`、`amount = 1 - (1 - w_prev)(1 - w)`）で前段からターゲットへ補間する。最終行列は `matrix = translate(Σ position) · Pₙ · … · P₁ · translate(tracking_offset)`（各 $P_i$ はピボット周りの `rotate · skew · scale`）となり、後段アニメーターが前段の `position` を回転させてしまうことがない。
5. **組み込みアニメータープリセット (`TextAnimatorPreset`)**:
   0s〜1s の既成モーションとして `FadeUp`, `Typewriter`, `ScalePop`, `TrackingExpand` の 4 種を提供する。

### 5.3 リッチテキスト編集と UTF-8 / 書記素クラスタ安全性 (`model/editing.rs`, `model/rich_text.rs`)

`TextDocument` のリッチテキスト編集 API は任意のバイトオフセット入力をクランプ・UTF-8 文字境界/書記素クラスタ境界（`unicode-segmentation`）へ自動スナップし、パニックや結合文字・絵文字・IVS の分断を防ぐ。

- **`TextDocument::insert_str(byte_offset, inserted) -> usize`**:
  文字境界へスナップして挿入し、既存の重なりスパンを `flatten_spans` で正規化した上で、挿入位置がスパン内部または終端にある場合（および先頭 `at == 0` で先頭から始まるスパンに打つ場合）はスパンを拡張、それ以降の開始スパンと `kerning_overrides` をシフトし、`coalesce_spans` で隣接同一パッチを結合する。
- **`TextDocument::delete_range(range) -> usize`**:
  範囲を外向き文字境界へスナップして削除し、スパンを切り詰め・結合、削除範囲内の `KerningOverride` を除去、後続オフセットを前方へシフトする。
- **`TextDocument::replace_range(range, replacement) -> usize`**:
  置換先頭文字のスタイルを引き継いで範囲を置換する。
- **`TextDocument::apply_style_patch(range, patch)` / `clear_style_in_range(range)`**:
  範囲を外向き書記素クラスタ境界へスナップし、部分重なりするスパンを分割して `CharacterStylePatch` をマージ（またはクリア）後、`coalesce_spans` で正規化する。
- **`TextDocument::adjust_kerning_at(byte_offset, delta)` / `kerning_at(byte_offset)`**:
  キャレット前後の書記素ペア（行頭/行末・改行隣は対象外）に手動カーニングを加算し、`|value| < KERNING_EPSILON (1e-3)` になったオーバーライドは自動削除する。

### 5.4 ビューア直接編集 & インスペクタ連携 (`nade_typography::interactive` + `nade` + `nade_viewer_panel` + `nade_inspector_panel`)

ビューア上でテキストレイヤーをダブルクリックする（またはテキストツール操作）と、以下の協調パイプラインでインライン編集が行われる。

1. **BiDi アフィニティ付きヒットテスト & オーバーレイ幾何 (`nade_typography::interactive`)**:
   - **`Caret { offset, affinity: CaretAffinity }`**: `CaretAffinity`（`Downstream` / `Upstream`）により、混在方向行内の方向境界で 1 つのバイトオフセットが持つ 2 つの視覚位置（直前アイテムの終端側か直後アイテムの開始側か）を区別する（ソフトラップ行末は常に次行先頭の下流アフィニティ）。
   - `TextLayout::hit_test_caret(local: [f32; 2]) -> Caret` / `TextLayout::caret_segment_for(caret: Caret) -> ([f32; 2], [f32; 2])` / `TextLayout::move_caret(text, caret: Caret, CursorMove) -> Caret`: レイヤーローカル座標から最近接行と最近接書記素クラスタ境界（`TCY_EDGE_BAND = 0.25` の縦中横内部含む）を判定し、`CaretAffinity` を保持して視覚順の `←`/`→` で混在方向行内の全エッジを漏れなく走査する（方向境界では 2 つの視覚エッジが同一の論理オフセットを共有し `CaretAffinity` で区別されるため、BiDi 境界を跨ぐ視覚ステップでは論理オフセットが 1 書記素ずつではなく論理ランを跨いで遷移し得る。後方互換のオフセット専用 API `hit_test` / `caret_segment` / `move_cursor` も `Downstream` 基準で維持）。
   - `TextLayout::selection_rects(range: Range<usize>) -> Vec<Rect>`: 選択範囲の行ごとのハイライト矩形（空行は行厚の `EMPTY_LINE_SELECTION_RATIO = 0.35` 幅の帯）。
2. **編集セッション・パネルフォーカス連動 IME ゲーティング (`InlineTextEdit`, `PanelSystem`, `NumberField`)**:
   - `crates/nade/src/inline_text.rs` の `InlineTextEdit` が `{ composition, instance, cursor, affinity, anchor, preedit, preedit_selection, ime_suspended }` を管理し、`hit_test_caret`・`move_caret`・`caret_segment_for` を統合して `preview_document` で IME 未確定文字列をリアルタイム合成する（文字入力やプリエディット時は `affinity` を `Downstream` に戻す）。また `NadeApp::handle_key_press` は非 `KeyOutcome::Shortcut` キー時のみ `ime_suspended` を解除し（ショートカット抑止を維持）、`(edit.caret(), edit.anchor)` を比較してアフィニティのみの移動（1 文字 RTL 境界等）もキャレット移動として検出する。
   - **パネルフォーカス IME ゲーティング**: `PanelSystem::focus_content(PanelContent::MainPreview)`（表示中のエリア優先、背景タブはアクティブ化してフォーカス）および `NadeApp::viewer_focused()` により、ビューアがフォーカスを持ちかつ別入力欄で抑止されていない間（`InlineTextEdit::accepts_ime(viewer_focused)` = `viewer_focused && !ime_suspended`）のみ `InlineTextOverlay::requests_ime` を有効化し、`InlineTextEdit::route_input_method` が IME イベントを受理する（非フォーカス時や `ime_suspended` 中は IME イベントで `ime_suspended` を解除せず、キャンバスへの誤確定・選択削除を防止）。
   - `crates/viewer_panel/src/widgets/viewer_overlay/text_edit.rs` の `InlineTextOverlay` を `ViewerOverlay::draw_text_edit` が描画し、`InputMethodArea` が `requests_ime` 時のみ `shell.request_input_method` を呼び出して OS の IME 候補ウィンドウをキャレットへ追従させる。
   - `crates/inspector_panel/src/draggable_number.rs` の `NumberField` は編集中に `Event::InputMethod` を捕捉し、`Commit` 時に全角数字・記号（`０..９`, `．`, `－`, `＋`）を ASCII へ畳み込み（`type_numeric` / `numeric_char`）、未捕捉の IME イベントがキャンバスのテキストへ漏れるのを防ぐ。
3. **インスペクタ編集・カラー/キー表示・Undo 結合**:
   - **スパン保持 `SetText`**: キーフレーム未設定のインスペクタ本文編集（`TextEdit::SetText`）でも `common_edit_range` と `document.replace_range` を用いて共通プレフィックス/サフィックス以外の変更範囲のみ置換し、`SourceText` キー化時の `respan_edited_text` と同様に既存 `StyleSpan` と `KerningOverride` を保持する。
   - **クランプ & アルファ保持**: `set_animator_color` は RGB のみ（`0.0..=1.0` クランプ、未有効時は既定色のアルファで初期化）を書き込み、静的/アニメート済みアルファを保持しつつ余分なアルファキーを追加しない。また `TextAnimatorEdit::SetChannel`（色・不透明度 `0.0..=1.0`、ストローク幅 `>= 0.0`、非有限値無視）および `TextEdit::SetStrokeWidth`（静的・キーフレーム共 `>= 0.0`）で入力境界をクランプする。
   - **ソリッド塗りアルファ `KeyState` & レイヤーキー表示維持**: `color_rows` / `keyed_alpha_field` によりテキスト塗りのアルファ数値欄にも `KeyState`（`group_key_state(FillColor)`）の色分けを反映する。さらに `shows_key_cluster` により、インラインスパン選択中は文字単位属性（`FontSize`, `Tracking`, `FillColor`, `Variation`）のキークラスタを隠して選択範囲の静的スタイルを示す一方、レイヤー全体属性（`LineHeight`, `StrokeWidth`, `StrokeColor`）のキークラスタは常に表示を維持する。
   - **キーマップ & Undo 結合 (`crates/nade/src/history.rs`)**: `Cmd+Enter` / `Ctrl+Enter`・`Escape`・枠外クリックで編集確定終了（単体 `Enter` は改行）、`Alt` + インライン矢印でペアカーニング/選択トラッキング `±20`（`Shift` で `±100`）/1000 em 調整。`History::checkpoint_coalesced` は **`COALESCE_WINDOW = 600 ms`** で連続入力（`CoalesceKind::Typing`）やカーニング微調整（`CoalesceKind::Kerning`）を結合し、連結バーストが開始前スナップショットへ戻った場合（打って消して元に戻した等）は不要な Undo ステップを破棄する。インスペクタ側の `editor_action_breaks_typing`（キャレット移動・クリック/ドラッグ選択・`Enter`・`Paste`）も `history.break_coalescing()` で Undo 結合を区切る。

---

## 6. キャッシュ・ワークフロー・マイルストーン

### 6.1 3 層キャッシュアーキテクチャ

```
[L1: FontCatalog]        memmap2 マップ済み FontBytes・fontdb::Database・フォールバック判定キャッシュ（プロセス共有）
       │
       ▼
[L2: TextLayoutCache]    シェーピング・BiDi・禁則改行・縦書き原点済み TextLayout（256 エントリ / 32 MiB LRU）
       │
       ▼
[L3: GlyphMaskCache]     zeno ラスタライズマスク（2048 エントリ / 32 MiB LRU）＋
                         skrifa 復号アウトライン（2048 エントリ / 8 MiB LRU）
```

1. **L1 `FontCatalog` (`nade_typography::font_catalog`)**:
   - システムフォント・`assets/fonts` バンドルフォント・組み込みバイナリ（`EMBEDDED_FONTS`）を `fontdb::Database` とファミリ/パス索引で管理し、`FontBytes`（1 回オープン後に `canonicalize()` 解決で判定し、失敗時は `read_whole_file` へ直行、OS 管理読み取り専用システムフォント領域かつ `>= MIN_MAPPED_FONT_BYTES` (16 MiB) のみ長寿命 `memmap2::Mmap`、その他は `read_whole_file` による最大 256 MiB 初期予約でのヒープコピー。`fontdb::Database::with_face_data` は一時マップのみ使用）を `entry(...).or_insert(...).clone()` で共有する。
   - `char_cache`・`drawable_cache`・`color_table_cache`（後者 2 つはカタログ生涯保持の `FontBytes::address()` と `face_index` でキー付け）・`scan_cache` で文字単位のフォールバック解決と描画可能輪郭検査（純粋ベクタフォントは空輪郭を含む全マップ済みグリフ可、ビットマップ/カラーテーブル保有フォントは `is_inkless` または非空輪郭必須）をキャッシュする。
2. **L2 `TextLayoutCache` (`nade_typography::cache`)**:
   - **キャッシュキー (`LayoutCacheKey`)**: `catalog.id()` と `EvaluatedText` のレイアウト影響フィールド（`text`, `default_style`, `spans`, `kerning_overrides`, `paragraph`）の正規化バイト列（浮動小数は `-0.0` → `+0.0` および NaN を単一ビット列へ正規化する `canonical_bits` で厳密比較）。
   - `time`, `appearance`（グラデーション/ストローク/座布団）, `animators` をキーに含めないため、レイヤー移動・回転・不透明度変更・ストローク色アニメーション・テキストアニメーター再生中も **L2 キャッシュがヒットし再シェーピングしない**。
   - 上限: **`DEFAULT_LAYOUT_CACHE_ENTRIES = 256`** エントリ、**`DEFAULT_LAYOUT_CACHE_BYTES = 32 MiB`**（`32 << 20`）。メモリ予算は `layout_bytes(&layout)` に加えて **`layout_key_bytes(&key)`**（スロットと索引の 2 箇所で保持する `LayoutCacheKey` のヒープ長 `2 * (size_of::<LayoutCacheKey>() + key.data.len())`）も計上する。`Compositor` ごとに専用インスタンスを持ち、UI 計測用には `TextLayoutCache::global()` を使用する。
3. **L3 `GlyphMaskCache` (`nade_text_render::cache`)**:
   - **2 系統の LRU**:
     - `outlines` (`OutlineKey`: `FaceKey` + `glyph_id` + `render_size` + `glyph_linear` + `variations`): デコード済み `GlyphOutline` を保持。上限 `2048` エントリ、マスク予算の 1/4（デフォルト **8 MiB**）。
     - `masks` (`GlyphMaskKey`: `OutlineKey` + `residual_linear` + `MaskStyleKey` + **`phase: [u8; 2]`**): ラスタライズ済み `GlyphMask` を保持。上限 **`DEFAULT_GLYPH_MASK_ENTRIES = 2048`** エントリ、**`DEFAULT_GLYPH_MASK_BYTES = 32 MiB`**（`32 << 20`）。
   - **1/4 px サブピクセル位相 (`PHASE_STEPS = 4.0`)**: グリフのキャンバス配置座標の小数部を 1/4 px 単位（4×4 位相）で量子化してキャッシュするため、平行移動するタイトルやパン操作ではフレーム間でマスクを再利用できる。
   - **巨大マスクのキャッシュバイパス**: 単一マスクの推定サイズが **`MAX_CACHED_MASK_BYTES = 256 KiB`**（`256 << 10`、約 512×512 px）を超える巨大ズーム文字はキャッシュへ格納せず、可視領域へクリップして直接ラスタライズ（`rasterize_into`）する。

### 6.2 スタイルプリセット & SRT 字幕インポート

#### スタイルプリセット (`nade_typography::model::preset`, `nade_inspector_panel::presets`)

- `TextStylePreset { name, default_style, paragraph_style_subset: ParagraphStyleSubset, appearance: TextAppearance, animators: Vec<TextAnimator> }`。
  `apply_to(&mut TextDocument)` は文字列・スパン・カーニング・ボックス形状（`BoxMode`）・他プロパティのキーを残したままルックを適用する（置き換わったストロークの旧アニメカーブはクリアし、`animators` はプリセット側に存在する場合のみ差し替える）。
- **4 種の組み込みプリセット (`builtin_presets()`)**:
  1. `"Clean Subtitle"` (`CLEAN_SUBTITLE_PRESET`) — 42px Weight 600 白文字 + 黒 4px `Outside` ストローク + 半透明角丸 `PerLine` 座布団（SRT インポーターの既定ルック）
  2. `"Variety Double Stroke"` (`VARIETY_DOUBLE_STROKE_PRESET`) — 64px Weight 800 白文字 + 黒 5px 内側ストローク + オレンジ 11px 外側ストローク
  3. `"Minimal Title"` (`MINIMAL_TITLE_PRESET`) — 72px Weight 300 大文字変換 + 広めトラッキング (120) + `proportional_metrics`
  4. `"Vertical Cinema"` (`VERTICAL_CINEMA_PRESET`) — 縦書き (`VerticalRl`) 56px + `auto_tate_chu_yoko_digits = 2` + オフセット付き暗色ドロップストローク
- **ユーザー JSON ライブラリと安全性ガード**: `to_json_pretty` / `from_json`、一時ファイル経由のアトミック保存 `save_to_file`、`load_presets_from_dir`、パストラバーサル無害化付き `preset_filename` を備え、`nade_inspector_panel::presets` から利用する。ディレクトリ走査・読込・保存・削除（`load_presets_from_dir`, `user_preset_path`, `save_user_preset`, `delete_user_preset`）では、`fs::symlink_metadata` によりシンボリックリンク（および通常ファイル以外）を拒否し、組み込みプリセット名のシャドウイングを ASCII 大文字・小文字無視（`is_builtin_name`）でブロックする。さらに保存時は大文字・小文字違いの名前や同一ファイル名（`preset_filename`）への衝突を `io::ErrorKind::AlreadyExists` として拒否し、`user_preset_path` はファイル名順ソート（`paths.sort()`）で決定論的に解決する。

#### SRT 字幕インポート (`nade_typography::srt`)

- **`parse_srt(input: &str) -> Vec<SubtitleCue>`**:
  UTF-8 BOM 自動除去、CRLF/CR 正規化、`HH:MM:SS,mmm` / `.` 区切り / 1〜3 桁ミリ秒 / 時省略 / WebVTT 末尾設定に対応し、欠番や不正行にも耐性を持つ。インラインの `<b>`/`<strong>`, `<i>`/`<em>`, `<u>`, `<font color="...">`（`#RGB`, `#RRGGBB`, `#RRGGBBAA`, 名前付き色）を `StyleSpan` へ、`<br>` を `\n` へ変換し、未知タグは除去しつつリテラル `<` は保持する。
- **2 通りのコンポジション取り込み変換（プログラム生成キューの検証付き）**:
  いずれのインポーターも **`is_valid_cue`**（`start_secs`・`end_secs` が有限かつ `start_secs >= 0.0` かつ `end_secs > start_secs`）でフィルタし、非有限・負時刻・非正時間長のプログラム生成キューを安全にスキップする。
  - **モード A: 個別クリップ展開 (`cues_to_clips`)** — 有効な各字幕を独立した `SubtitleClip { name, start_time, duration, document }` へ展開。
  - **モード B: 単一レイヤー `SourceTextTrack` 統合 (`cues_to_source_text_document`)** — 有効な全字幕を 1 つの `TextDocument` の `SourceTextTrack`（コンポジション時刻の Hold キー）へ統合し、字幕間の空白区間および最終字幕終了後には空文字キーを自動挿入、重複時間帯の字幕は後続開始キーで自然に引き継ぐ（ベース `document.text` は空文字 `""`）。

### 6.3 実装マイルストーン (M1 〜 M6) 達成状況

| マイルストーン | 状態 | スコープと実装成果物 |
| --- | --- | --- |
| **M1: クレート基盤 & 横書きシェーピング統合** | **実装済み** | `nade_typography` 新設、`FontCatalog`（安全限定 `memmap2` + 純粋ベクタ `can_draw` + 組み込みフォント）、`TextDocument` モデル、横書き `ParagraphBidi` + `harfrust` + `skrifa` + `zeno` パイプライン、`swash` 撤去、`InstanceContent::Text(Box<TextDocument>)` 移行、v2→v3 `TextWire` 厳格ロード、`MAX_PROJECT_NODES` 検証 |
| **M2: 日本語縦書き組版コア** | **実装済み** | 論理軸 `(inline, block)` 統一レイアウト、`WritingMode::VerticalRl`、`vert`/`vrt2`/`vpal`/`vkrn`、`VORG`/`vmtx`/`vhea` + フォールバック原点 (`VerticalOriginFuncs`)、`TextOrientation` (`Mixed`/`Upright`/`Sideways`)、縦中横（スパン + `auto_tate_chu_yoko_digits` + 圧縮下限 `0.4`）、混在方向トラッキング分離 & RTL 折り返し幅一貫計測 (`tracking_gap` / `manual_kerning`)、UAX #14 禁則処理（追い出し・ぶら下げ、`Clip` 時ぶら下げ抑止）、`ShrinkToFit` (`MIN_SHRINK_SCALE = 0.1`, ストローク追従縮小) |
| **M3: アピアランス・合成パイプライン** | **実装済み** | オフスクリーン 5 パス Premultiplied RGBA 合成＋ストローク無し高速パス、`backdrop` 確保なしの `glyph_rect` 作業領域（行優先 `GlyphTarget::for_each`）、3 領域不透明度重み付け合成 `(p, q, 1 - p - q)` & 多重フェードストローク用 `shared_q`、多重 `TextStroke`（`Outside`/`Center`, `Round`/`Miter`/`Bevel`, `PaintOrder`, ドロップストロークシルエット、ゼロ幅スキップ）、線形変換前焼き込みによる均一ストローク幅、`TextBackground`（`Block`/`PerLine`, `n = 4` 超楕円角丸, 枠線, 画面空間 AA）、Premultiplied LUT 線形/放射グラデーション、`TextDecoration` |
| **M4: モーショングラフィックス & キーフレーム** | **実装済み**（一部 UI は将来拡張） | `AnimationCurve` / `SourceTextTrack` 正規化デシリアライズ＆非有限ガード、`TextAnimation` チャンネル評価、`TextAnimator`（`RangeSelector`, `AnchorGrouping`, `grouping_alignment`, `TargetBlend`, 4 組み込みアニメータープリセット）、`next_free_id`、キー長計上付き `TextLayoutCache` / `GlyphMaskCache` / アウトラインキャッシュ、`InstanceKey::Text(TextKeyRef)` によるタイムラインひし形表示・ドラッグ・Easy Ease 連携（※ `nade_curve_editor_panel` のテキストカーブ表示・編集は今後実装予定） |
| **M5: リッチテキスト & ビューア直接編集** | **実装済み** | `TextDocument` の書記素クラスタ安全編集 API、`TextLayout::{hit_test_caret, caret_segment_for, selection_rects, move_caret}`（BiDi `Caret`/`CaretAffinity` + 後方互換 API）、`InlineTextEdit` + `InlineTextOverlay` + `InputMethodArea`（`PanelSystem::focus_content` / `viewer_focused` && `!ime_suspended` 連動 IME ゲーティング、`NumberField` 全角 IME 捕捉）、ショートカット抑止、600ms 無変化破棄付き Undo 結合、`nade_inspector_panel` 拡張（スパン保持 `SetText`、`set_animator_color`、クランプ、`KeyState`・レイヤーキー維持） |
| **M6: ワークフロー・プリセット & SRT** | **実装済み** | `TextStylePreset`（4 組み込みプリセット + シンボリックリンク/大小文字衝突/シャドウイング防止付きユーザー JSON ライブラリ）、`nade_typography::srt`（堅牢パーサ + `is_valid_cue` フィルタ付き `cues_to_clips` / `cues_to_source_text_document` の 2 モード変換）、キャッシュ上限（256 レイアウト / 32 MiB、2048 マスク / 32 MiB + 8 MiB アウトライン、256 KiB 単一マスク閾値）と実時間検証 |
