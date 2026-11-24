# タイポグラフィシステム設計仕様

本ドキュメントは、Nade におけるプロダクション品質のタイポグラフィ・テキストアニメーション基盤の全体アーキテクチャおよび詳細設計を定義する。
日本語縦書き組版、リッチテキスト、モーショングラフィックス向けアニメーター、多重袋文字・座布団などのアピアランス合成、およびビューア上での直接編集を一貫したパイプラインで統合する。

---

## 1. 全体アーキテクチャ & クレート構成

### 1.1 現状の課題と刷新方針

現在のテキスト実装は以下の箇所に最小機能として分散している。

- `crates/core/src/object/text.rs`: `TextObject`（単一 `text`, `font_path`, `font_size`, `spacing`, `fill_color`）
- `crates/domain/src/instance.rs`: `InstanceContent::Text { text, font_path, font_size, spacing, fill_color }`
- `crates/renderer/src/lib.rs`: `measure_text` および `draw_text`（`swash` で 1 文字ずつ `charmap.map` と `advance_width` を加算する簡易処理）

この構成では、OpenType シェーピング（合字・カーニング・異体字・`vert`/`vrt2`）、双方向テキスト（BiDi）、日本語縦書き・縦中横・禁則処理、リッチテキスト、多重ストロークや座布団、文字単位アニメーター、フォントフォールバックを実現できない。
そこで、組版ロジックとデータモデルを独立クレート **`crates/typography`（`nade_typography`）** に集約し、ドメイン層・レンダラー・各 UI パネルが単一の組版結果を参照する設計へ移行する。

### 1.2 新設クレート `nade_typography` の役割と依存グラフ

`nade_typography` は描画バックエンド（`image`, `wgpu`, `iced`）およびタイムライン/プロジェクト構造（`nade_domain`）に一切依存しない純粋な組版・モデル・評価クレートとする。

```mermaid
flowchart TD
  nade_core["nade_core<br/>(AnimationCurve, Affine, AssetId, Transform)"]
  nade_typography["nade_typography [新設]<br/>(TextDocument, FontCatalog, LayoutEngine,<br/>AnimatorEvaluator, SRT Importer)"]
  nade_domain["nade_domain<br/>(InstanceContent::Text, Project マイグレーション)"]
  nade_effects["nade_effects<br/>(Surface, apply_stack)"]
  nade_renderer["nade_renderer<br/>(GlyphMaskCache, TextRasterizer, Compositor)"]
  nade_panels["UI パネル群<br/>(inspector_panel, viewer_panel,<br/>timeline_panel, curve_editor_panel)"]
  nade_app["nade<br/>(アプリケーション統合)"]

  nade_core --> nade_typography
  nade_core --> nade_domain
  nade_typography --> nade_domain
  nade_domain --> nade_renderer
  nade_typography --> nade_renderer
  nade_effects --> nade_renderer
  nade_typography --> nade_panels
  nade_domain --> nade_panels
  nade_renderer --> nade_app
  nade_panels --> nade_app
```

#### 各クレートの責務境界

| クレート | タイポグラフィにおける責務 |
| --- | --- |
| `nade_core` | `AnimationCurve`, `Keyframe`, `Interpolation`, `Affine`, `BlendMode`, `AssetId` など汎用プリミティブの提供 |
| `nade_typography` | テキストモデル定義、`EvaluatedText` 評価、`FontCatalog` 解決、BiDi/禁則/シェーピング/折り返し・縦書きレイアウト (`TextLayout`)、アニメーター計算、文字ヒットテスト、SRT パース |
| `nade_domain` | `InstanceContent::Text(Box<TextDocument>)` の保持、レイヤー移動/分割/キー列挙/Easy Ease の委譲、`.nade` の保存・旧バージョン互換ロード |
| `nade_renderer` | `TextLayout` と `EvaluatedText` を受け取り、`zeno` / `skrifa` によるグリフアウトライン/マスク生成、オフスクリーン合成（座布団→ストローク→塗り→装飾線）、`Compositor` への統合 |
| `nade_viewer_panel` | テキスト境界ギズモ、直接編集モードのテキストカーソル/選択範囲表示、IME 入力、クリック位置ヒットテスト |
| `nade_inspector_panel` | 段落・文字・スパン・アピアランス・アニメーターのプロパティ UI（高さ 20px ルール準拠） |
| `nade_timeline_panel` / `nade_curve_editor_panel` | `SourceTextTrack` キー、数値/色/アニメーターチャンネルのキーフレーム編集およびカーブ表示 |

> [!NOTE]
> `Cargo.toml` の `[profile.dev.package]` において、`nade_renderer` と同様に `nade_typography` へも `opt-level = 3` を指定する。シェーピングおよび改行計算は再生中のプレビュー評価で毎フレーム呼び出されるため、デバッグビルドでも実時間性能を維持する。

### 1.3 既存クレートの再利用方針

`Cargo.lock` に既に解決済みの Unicode・フォント・ラスタライズ関連クレート群を最大限再利用し、新規外部クレート導入とサプライチェーン膨張を抑える。

| クレート | `Cargo.lock` 版 | 用途と役割 |
| --- | --- | --- |
| `fontdb` | `0.23.0` | システムフォント列挙、ファミリ/ウェイト/スタイル検索、フォールバック解決、オンメモリフォントソース管理 |
| `harfrust` | `0.3.2` / `0.12.0` | Rust 製 HarfBuzz 互換シェーパー。横書き (`LTR`/`RTL`)・縦書き (`TTB`) シェーピング、OpenType フィーチャー (`vert`, `vrt2`, `vpal`, `vkrn`, `kern`, `liga`, `palt` 等) 適用、可変フォント軸適用 |
| `skrifa` | `0.37.0` / `0.44.0` | フォントメトリクス、`vmtx` / `vhea` / `VORG` テーブル参照、可変軸の正規化座標計算、および `zeno` 互換のアウトライン抽出 (`OutlineGlyphCollection`) |
| `zeno` | `0.3.3` | `skrifa` から抽出したベクタアウトラインのアンチエイリアス付きラスタライズおよび可変ストローク輪郭生成 (`Stroke`, `Join`, `Cap`) |
| `unicode-bidi` | `0.3.18` | UAX #9 双方向アルゴリズム。アラビア語/ヘブライ語混在時の論理順→視覚順およびラン分割 |
| `unicode-linebreak` | `0.1.5` | UAX #14 改行機会検出。日本語禁則処理のベース分割機会として利用 |
| `unicode-segmentation` | `1.13.2` | UAX #29 書記素クラスタ（`graphemes`）および単語境界（`unicode_words`）分割。リッチテキスト編集・範囲選択・アニメーター単位生成に利用 |

**`swash` からの移行方針**:
現在 `crates/renderer/Cargo.toml` は `swash = "0.2.10"` を使用して `charmap` / `ScaleContext` / `Render` を行っている。新システムではシェーピングを `harfrust`、アウトラインとメトリクスを `skrifa`、ラスタライズとストローク展開を `zeno` に統一する。これにより、`harfrust` と `skrifa` が同一エコシステム（`read-fonts` / `fontations` 系）のフォントデータをゼロコピーで共有でき、縦書きメトリクス (`VORG`/`vmtx`) や可変フォントの扱いが一貫する。移行完了後、`swash` 依存は `nade_renderer` から撤去する（`Cargo.lock` の `harfrust`/`skrifa` の二重バージョンはワークスペース統合時に最新版 `harfrust 0.12` / `skrifa 0.44` 系へ揃えることを目標とし、実 API 差は `nade_typography` 内部の薄いアダプタ層に閉じ込める）。

### 1.4 処理データフロー

```mermaid
flowchart LR
  Doc["TextDocument<br/>(静的値 + AnimationCurve +<br/>SourceTextTrack + Animators)"]
  Eval["時刻評価<br/>evaluate(time)"]
  EvText["EvaluatedText<br/>(時刻 t の確定値)"]
  Catalog["FontCatalog<br/>(fontdb + フォールバック + キャッシュ)"]
  LayoutEng["LayoutEngine<br/>(BiDi / UAX14+禁則 / harfrust /<br/>縦書き原点 / Box配置)"]
  Layout["TextLayout<br/>(行・単語・クラスタ・グリフ配置<br/>& 論理/物理矩形)"]
  AnimEval["AnimatorEvaluator<br/>(RangeSelector重み → 文字別<br/>Transform/Opacity/Color上書き)"]
  UI["Viewer / Inspector UI<br/>(境界Box / ヒットテスト /<br/>カーソル・選択矩形)"]
  Raster["TextRasterizer<br/>(GlyphMaskCache +<br/>オフスクリーン合成)"]
  Comp["Compositor<br/>(LayerEffect適用 +<br/>BlendMode合成)"]

  Doc --> Eval --> EvText
  EvText --> LayoutEng
  Catalog --> LayoutEng
  LayoutEng --> Layout
  EvText --> AnimEval
  Layout --> AnimEval
  Layout --> UI
  AnimEval --> Raster
  EvText --> Raster
  Raster --> Comp
```

---

## 2. 縦書き・日本語組版コア設計

### 2.1 論理軸 `(inline, block)` による横書き・縦書きの統一座標設計

レイアウトエンジン内部の折り返し・行揃え・行送り・禁則・カーソル移動・選択矩形計算は、すべて **論理座標系 `(inline, block)`** 上で単一実装し、最終的なグリフ配置・描画・ヒットテストの境界でのみ物理ローカル座標 `(x, y)`（画面空間と同じ右が `+X`、下が `+Y`）へ射影する。

```
HorizontalTb (横書き: 左→右, 行送り 上→下)
  inline 軸: +X （開始=左, 終了=右）
  block  軸: +Y （開始=上, 終了=下）

VerticalRl (縦書き: 上→下, 行送り 右→左)
  inline 軸: +Y （開始=上, 終了=下）
  block  軸: -X （開始=右, 終了=左）
```

論理座標 `(i, b)` から物理ローカル座標 `(x, y)` への変換（基準オフセット加算前）は以下の通り定義する。

- `WritingMode::HorizontalTb`:
  `x = i`, `y = b`
- `WritingMode::VerticalRl`:
  `x = -b`, `y = i`

行の幅・高さやボックスサイズも同様に論理サイズ `(inline_extent, block_extent)` として計算する。

| 概念 | `HorizontalTb` | `VerticalRl` |
| --- | --- | --- |
| `inline` 進行方向 | 左 → 右 (`+X`) | 上 → 下 (`+Y`) |
| `block` 進行方向（改行） | 上 → 下 (`+Y`) | 右 → 左 (`-X`) |
| 行の最大幅 (`inline_limit`) | `area.width` | `area.height` |
| ブロック高さ (`block_limit`) | `area.height` | `area.width` |
| `TextAlign::Start` | 左揃え | 上揃え |
| `TextAlign::End` | 右揃え | 下揃え |
| `BlockAlign::Start` | 上端基準 | 右端基準（1行目の右端/上側） |
| 装飾線 `Underline` | 文字下 (`+block` 側) | 文字右 (`-block` 側、日本の縦書き傍線標準) |

この統一により、折り返しロジック・`TextAlign::Justify`・禁則処理の追い出し/ぶら下げ・範囲選択矩形・カーソル上下左右ナビゲーションで横書き/縦書きの重複コードが不要になる。

### 2.2 `harfrust` による横/縦シェーピングと `skrifa` 縦書き原点計算

#### シェーピングパイプライン (`harfrust`)

1. **ラン分割 (Itemization)**:
   段落テキストを以下の属性が変化する境界でランに分割する。
   - 解決済み `FontId`（フォールバックフォントの切り替わり）
   - `CharacterStyle`（フォントサイズ、トラッキング等）
   - `unicode-bidi` による BiDi 埋め込みレベル・書字方向
   - 縦書き時の実効向き（`Upright` / `Sideways` / 縦中横ラン）
2. **OpenType フィーチャーと方向設定**:
   - 横書き時: `Direction::LeftToRight` または `Direction::RightToLeft`、`kern`, `liga`, `clig`, `calt` を既定有効化（必要に応じ `palt` 等の文字詰めフィーチャーを適用）。
   - 縦書き正立ラン (`WritingMode::VerticalRl` かつ実効向き `Upright`):
     - シェーピング方向は `Direction::TopToBottom`。
     - OpenType フィーチャー **`vert`**, **`vrt2`**, **`vpal`**（プロポーショナル縦組み指定時）, **`vkrn`** を自動有効化し、横書き用 `kern` は無効化（または縦書き時非適用）する。
     - 約物（`。`, `、`, `「`, `」`, `ー`, `（`, `）` 等）や小書き仮名は `vert` / `vrt2` によって縦書き専用グリフへ置換される。
   - 縦書き横転ラン (`Sideways`) および縦中横ラン (`TateChuYoko`):
     - シェーピング自体は横書き `Direction::LeftToRight`（`kern`, `liga` 有効、`vert` 無効）で実行し、レイアウト配置時にランまたは文字単位で物理回転/横組み配置する。

#### 縦書き原点計算 (`skrifa`)

日本語 OpenType フォントでは、グリフアウトラインの座標原点 `(0, 0)` は横書きベースライン左端（`x = 0, y = 0`）にある。縦書きシェーピングで `harfrust` が返す `GlyphPosition`（`x_advance`, `y_advance`, `x_offset`, `y_offset`）を物理配置へ変換するには、各グリフの **縦書き原点 `(vert_origin_x, vert_origin_y)`** が不可欠となる。

`skrifa` を用いて以下の優先順で縦書き原点を決定する。

1. **`x` 方向原点 (`vert_origin_x`)**:
   - `hhea` / `hmtx` の水平アドバンス幅 `horiz_advance` の半分 `horiz_advance * 0.5` を基本の中心軸とする。
   - CFF/CFF2 フォントおよび `VORG` テーブルが存在する場合は設計仕様に合わせて水平中央を基準とし、文字輪郭の水平位置合わせを行う。
2. **`y` 方向原点 (`vert_origin_y`)**:
   - **第 1 優先 (`VORG` テーブル)**: `skrifa::FontRef` から `vorg()` を参照し、当該 `GlyphId` の `vert_origin_y`（フォント単位 → px 変換）を取得する。
   - **第 2 優先 (`vmtx` + `vhea`)**: `VORG` がない TrueType 系フォント（多くのゴシック/明朝 TTF）では、`vmtx` の `top_side_bearing(glyph_id)` とグリフバウンディングボックス上端 `glyph_bbox.y_max` から `vert_origin_y = glyph_bbox.y_max + top_side_bearing` を算出する。
   - **第 3 優先（テーブル欠落時フォールバック）**: `vmtx` / `vhea` 自体を持たない欧文フォント等を縦書き正立 (`Upright`) で描く場合、`OS/2` または `hhea` の `ascender` / `descender` から `vert_origin_y = metrics.ascent`（かつ縦アドバンスは `line_height` または `ascent - descent`）へフォールバックする。

`harfrust` が出力した `y_advance`（負値になるため物理 `+Y` 下向きへは `-y_advance` を加算）および `x_offset`, `y_offset` を適用し、各正立グリフのペン位置 `(pen_x, pen_y)` に対してアウトライン座標を `(-vert_origin_x, -vert_origin_y)` 平行移動してラスタライズする。これにより、欧文混在や `VORG` 非搭載フォントでも行の中心軸に沿って破綻なく正立配置される。

### 2.3 `TextOrientation` と縦中横（Tate-Chu-Yoko）

#### `TextOrientation`（文字向き制御）

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum TextOrientation {
  /// UAX #50 (Unicode Vertical Text Layout) に従い、日本語/全角は正立、
  /// 欧文・半角英数は時計回り90度回転して横組みする（標準の縦書き）
  #[default]
  Mixed,
  /// 欧文・数字を含め全文字を正立させる（看板・縦積みの英字見出し向け）
  Upright,
  /// 全文字を時計回り90度回転して横組みする
  Sideways,
}
```

- `Mixed` モードの判定は UAX #50（Vertical Orientation Property: `U` / `R` / `Tu` / `Tr`）の分類テーブルを `nade_typography` 内にコンパクトな検索テーブルとして内蔵する。
  - `U`（漢字、ひらがな、カタカナ、全角英数、丸囲み文字等）および `Tu`/`Tr`（約物など `vert` 置換を伴う正立対象）→ 縦書き正立ラン。
  - `R`（ASCII ラテン文字、半角数字、半角記号等）→ 時計回り 90° 回転 (`Sideways`) ラン。物理描画時は横書きシェーピング結果を行中心軸（論理 `block = 0`）に沿って `-90°` 回転ではなく画面上時計回り `90°` 回転して配置する（文字の上側が右 `+block` 方向を向く）。

#### 縦中横（スパン明示 + 自動半角数字桁数検出）

縦書きの行内で短い半角数字や感嘆符（例: `2026年11月24日` の `11`, `24` や `!?`）を 1 文字分の縦空間に横並びで収める機能として、**スパン明示** と **自動検出** の 2 系統を両立させる。

1. **スパン明示 (`StyleSpan` / `CharacterStyle::tate_chu_yoko: bool`)**:
   - リッチテキストのスパンで `tate_chu_yoko = true` が指定された連続範囲を 1 つの「結合アトム（縦中横クラスタ）」として扱う。
2. **自動半角数字桁数検出 (`ParagraphStyle::auto_tcy_digits: Option<u8>`)**:
   - デフォルト `Some(2)`（`None` で無効化、`1..=4` 程度を想定）。
   - `WritingMode::VerticalRl` かつ `tate_chu_yoko` 未明示の箇所において、前後に ASCII 英数字や小数点等が連続しない独立した半角数字列（`0..=9`）の桁数が `1 <= digits <= max_digits` を満たす場合、自動的に縦中横ランとして扱う。
   - 例: `24日` → `24` は 2 桁なので縦中横、`2026年` → `2026` は 4 桁なので `Some(2)` では `Sideways`（90°横倒し）となる。
3. **縦中横のレイアウト計算**:
   - 対象ランを横書きシェーピング（`Direction::LeftToRight`, `vert` 無効）で計測する。
   - 横幅が全角 1em 幅を超える場合（例: 3 桁設定時や幅広グリフ）は `hwid` / `twid` フィーチャーの適用を試み、なお収まらない場合は描画時の水平スケールで 1em 幅以内へ圧縮するオプションを設ける。
   - 論理行上は **幅 1em 相当・高さ 1 文字分（`inline_advance = font_size * line_height_or_em`）の単一アトム** として扱い、行の中央軸に対して左右中央揃え・上下ベースライン揃えで配置する。

### 2.4 `BoxMode`、UAX #14 禁則処理、行揃え・基準点固定

#### `BoxMode` とオーバーフロー

```rust
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum OverflowMode {
  /// 領域外にもそのまま描画する（デフォルト）
  Visible,
  /// ボックス領域でクリップする
  Clip,
  /// 末尾行の収まらない部分を省略記号（"…"）へ置換する
  Ellipsis,
  /// ボックス内に収まるまでフォントサイズを自動縮小する（最小サイズ下限付き）
  ShrinkToFit { min_font_size: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum BoxMode {
  /// 改行指定 (`\n`) のみで改行するポイントテキスト
  #[default]
  Point,
  /// 指定幅・高さで自動折り返しを行うエリアテキスト
  Area {
    width: f32,
    height: f32,
    overflow: OverflowMode,
  },
}
```

#### UAX #14 禁則処理

`Area` モードの自動折り返しでは、`unicode-linebreak`（UAX #14）が返す改行可能位置をベースに、日本語組版規則（JIS X 4051 / JLREQ 準拠）の禁則クラスを重ねて判定する。

- **行頭禁則文字 (`KinsokuStart`)**: `、`, `。`, `，`, `．`, `！`, `？`, `）`, `］`, `｝`, `」`, `』`, `】`, `〉`, `》`, `ー`, `ぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮヵヶ`, `ゝゞヽヾ`, `・`, `：`, `；` 等
- **行末禁則文字 (`KinsokuEnd`)**: `（`, `［`, `｛`, `「`, `『`, `【`, `〈`, `《`, `￥`, `＄` 等
- **分離禁止文字 (`Inseparable`)**: `—` (EM DASH), `…` (HORIZONTAL ELLIPSIS), `‥` (TWO DOT LEADER) の連続など

**禁則処理の解決方式 (`KinsokuMode` + `hanging_punctuation`)**:
1. **ぶら下げ (`hanging_punctuation = true`、主に句読点 `、。，．`)**:
   行末に 1 文字だけ溢れる行頭禁則句読点を行末枠外（余白）へぶら下げて配置し、前後の字間詰め崩れを抑える。
2. **追い出し (`Push-out`, 標準動作)**:
   行頭禁則文字が行頭に落ちる場合、その直前の 1 文字を次行へ追い出して行末禁則/行頭禁則を解消する。行末禁則文字が行末に残る場合も同様に次行へ送る。
3. **追い込み (`Push-in`, `KinsokuMode::Strict` 時のオプション/フォールバック)**:
   約物半角詰め (`palt` / 約物半角化) を行って当該行に収める余地がある場合は追い込みを試み、収まらなければ追い出しへフォールバックする。

#### `TextAlign` と `BlockAlign` による基準点固定

アニメーション中にテキスト内容・フォントサイズ・改行数が変化しても、レイヤーのアンカー/ローカル原点 `(0, 0)` に対するテキストブロックの位置決めが破綻しないよう、`TextAlign`（インライン軸揃え）と `BlockAlign`（ブロック軸揃え）を分離する。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum TextAlign {
  /// 左揃え（縦書き時は上揃え）
  #[default]
  Start,
  /// 中央揃え
  Center,
  /// 右揃え（縦書き時は下揃え）
  End,
  /// 両端揃え（最終行は Start 揃え）
  Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum BlockAlign {
  /// ブロック先頭基準（横書きは上端、縦書きは右端がローカル原点 0）
  Start,
  /// ブロック全体の中央がローカル原点 (0, 0)（既存 TextObject 互換のデフォルト）
  #[default]
  Center,
  /// ブロック末尾基準（横書きは下端、縦書きは左端）
  End,
  /// 1行目のベースライン（縦書き時は1行目の中心軸）をローカル原点に固定
  FirstBaseline,
}
```

- **Point テキストの基準点計算**:
  各行の論理幅 `line_inline` の最大値を `max_inline`、全行の論理高さを `total_block` とする。
  - `TextAlign::Start` → 行開始位置 `0.0`（あるいは `BlockAlign::Center` と対称にローカル `inline` 原点を `-max_inline / 2.0` とするか、`inline` 原点も `TextAlign` に連動させる）。
  - **重要設計判断**: モーショングラフィックス（テロップ・タイトル）では「左揃えテキストを左端基準で固定したい」「中央揃えテキストを中央基準で固定したい」「既存 `TextObject`（ブロック中心基準）も壊したくない」という要求がある。よって、Point テキストのローカル原点 `(0, 0)` の論理位置は以下とする:
    - `inline` 原点: `TextAlign::Start` 時はブロック左端（`0`）、`Center` 時は水平中央（`-max_inline * 0.5`）、`End` 時は右端（`-max_inline`）。※旧 `TextObject` 互換マイグレーション時は `TextAlign::Center` + `BlockAlign::Center` にマップすることで、既存の描画位置（ブロック中央がローカル原点）と 1 ピクセルも狂わず一致する。
    - `block` 原点: `BlockAlign::Start` で先頭行上端、`Center` で全行垂直中央、`End` で最終行下端、`FirstBaseline` で 1 行目ベースラインを `0` に固定する。
- **Area テキストの基準点計算**:
  `Area { width, height, .. }` の矩形領域中心をローカル原点 `(0, 0)`（範囲 `[-width/2, +width/2] × [-height/2, +height/2]`）とし、その枠内で `TextAlign` と `BlockAlign` に従って配置する。

---

## 3. データモデル & 後方互換性

### 3.1 コアデータ構造 (`crates/typography`)

すべてのドキュメント型は `serde::{Serialize, Deserialize}` および `PartialEq`, `Clone`, `Debug` を実装し、`nade_domain` の Undo/Redo スナップショットや `.nade` 保存とシームレスに連携する。

#### `TextDocument` と文字スタイル・スパン

```rust
/// テキストレイヤーの完全なドキュメントモデル。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextDocument {
  /// 基本のソース文字列（SourceTextTrack が空のとき、またはベース値として使用）
  pub source: String,
  /// ドキュメント全体のデフォルト文字スタイル
  pub default_style: CharacterStyle,
  /// リッチテキストの部分上書きスパン（UTF-8 バイト範囲、重複時は後勝ちまたは正規化済み）
  #[serde(default)]
  pub spans: Vec<StyleSpan>,
  /// 文字ペア間の個別カーニング微調整（1/1000 em 単位）
  #[serde(default)]
  pub kerning_overrides: Vec<KerningOverride>,
  /// 段落・組版設定
  #[serde(default)]
  pub paragraph: ParagraphStyle,
  /// ポイントテキスト / エリアテキスト設定
  #[serde(default)]
  pub box_mode: BoxMode,
  /// 塗り・ストローク・座布団・装飾線の外観設定
  #[serde(default)]
  pub appearance: TextAppearance,
  /// タイムラインアニメーション（キーフレームカーブ、ソーステキスト切替、アニメーター）
  #[serde(default)]
  pub animation: TextAnimation,
}
```

#### `FontSpec`（フォント・可変軸・OpenType フィーチャー）

```rust
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FontSource {
  /// システムインストール済みまたは登録済みファミリ名で解決（推奨）
  Family {
    family: String,
    weight: u16,        // 100..=900 (Default: 400)
    stretch: u16,       // 50..=200 (%表記、Default: 100)
    italic: bool,
  },
  /// プロジェクト内相対パスまたはファイルパス（旧 TextObject 互換・バンドルフォント用）
  FilePath(String),
  /// Project Asset として取り込まれたフォントファイル
  Asset(AssetId),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontSpec {
  pub primary: FontSource,
  /// 明示的なフォールバックリスト（指定がなければ FontCatalog のシステムフォールバックを使用）
  #[serde(default)]
  pub fallbacks: Vec<FontSource>,
  /// 可変フォント軸 (例: "wght" -> 700.0, "wdth" -> 100.0)
  #[serde(default)]
  pub variation_axes: BTreeMap<[u8; 4], f32>,
  /// OpenType フィーチャー上書き (例: ("palt", true), ("tnum", true))
  #[serde(default)]
  pub features: Vec<FontFeatureSetting>,
}
```

#### `CharacterStyle`, `StyleSpan`, `KerningOverride`

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterStyle {
  pub font: FontSpec,
  /// フォントサイズ (px / ppem)
  pub font_size: f32,
  /// トラッキング (1/1000 em 単位、デフォルト 0.0)
  /// ※既存 TextObject::spacing (px 単位) はマイグレーション時に換算または tracking_px 互換フィールドで吸収
  pub tracking: f32,
  /// 旧固定ピクセル文字間オフセット互換（新規作成時は 0.0、旧 .nade 読込時のみ使用可）
  #[serde(default)]
  pub tracking_px: f32,
  /// ベースラインシフト (px、正で上方向/縦書き時は右方向)
  #[serde(default)]
  pub baseline_shift: f32,
  /// 文字単位スケール [horizontal, vertical]
  #[serde(default = "default_char_scale")]
  pub scale: [f32; 2],
  /// フォントに太字ウェイトが無い場合の疑似太字
  #[serde(default)]
  pub faux_bold: bool,
  /// イタリック体を持たないフォント用の疑似斜体（傾き角度、度）
  #[serde(default)]
  pub faux_italic_deg: f32,
  /// 縦書き時の文字向き
  #[serde(default)]
  pub orientation: TextOrientation,
  /// 明示的な縦中横指定
  #[serde(default)]
  pub tate_chu_yoko: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StyleSpan {
  /// UTF-8 バイト範囲 [start, end)（必ず書記素クラスタ境界に一致）
  pub start: usize,
  pub end: usize,
  /// 部分上書きフィールド（None は default_style を継承）
  pub style: CharacterStylePatch,
  /// スパン単位の塗り上書き（一部文字だけ色を変える用途）
  #[serde(default)]
  pub fill_override: Option<TextFill>,
  /// スパン単位のストローク上書き
  #[serde(default)]
  pub strokes_override: Option<Vec<TextStroke>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KerningOverride {
  /// 対象となる直前クラスタ終端（＝対象クラスタ開始）の UTF-8 バイト位置
  pub byte_offset: usize,
  /// 追加カーニング量 (1/1000 em)
  pub adjustment: f32,
}
```

#### `ParagraphStyle`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum LineHeight {
  /// フォントサイズに対する倍率（例: 1.4）
  Multiple(f32),
  /// 固定ピクセル行送り（例: 64.0）
  Fixed(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum KinsokuMode {
  #[default]
  Normal,
  Strict,
  None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParagraphStyle {
  pub writing_mode: WritingMode,
  pub text_align: TextAlign,
  pub block_align: BlockAlign,
  pub line_height: LineHeight,
  /// 段落（\n 区切り）間の追加スペース (px)
  #[serde(default)]
  pub paragraph_spacing: f32,
  /// 段落先頭行の字下げ (px または em 換算)
  #[serde(default)]
  pub first_line_indent: f32,
  #[serde(default)]
  pub kinsoku: KinsokuMode,
  #[serde(default = "default_true")]
  pub hanging_punctuation: bool,
  /// 縦書き時に自動で縦中横にする半角数字の最大桁数（None で無効）
  #[serde(default = "default_auto_tcy")]
  pub auto_tcy_digits: Option<u8>,
}
```

#### `TextAppearance`

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextAppearance {
  pub fill: TextFill,
  #[serde(default)]
  pub strokes: Vec<TextStroke>,
  #[serde(default)]
  pub paint_order: PaintOrder,
  #[serde(default)]
  pub decorations: Vec<TextDecoration>,
  #[serde(default)]
  pub backdrop: Option<TextBackdrop>,
}
```

#### `TextAnimation`, `SourceTextTrack`, `TextAnimator`, `RangeSelector`, `EvaluatedText`

```rust
/// 時刻 t で評価された静的スナップショット。レイアウト・レンダリングへの唯一の入力。
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedText {
  pub source: String,
  pub default_style: CharacterStyle,
  pub spans: Vec<StyleSpan>,
  pub kerning_overrides: Vec<KerningOverride>,
  pub paragraph: ParagraphStyle,
  pub box_mode: BoxMode,
  pub appearance: TextAppearance,
  /// 時刻評価済み（RangeSelector パラメータが確定済み）のアニメーター一覧
  pub animators: Vec<EvaluatedAnimator>,
}

/// テキストプロパティ向けのアニメーションチャンネル群。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TextAnimation {
  pub source_text: SourceTextTrack,
  pub font_size: AnimationCurve,
  pub tracking: AnimationCurve,
  pub line_height: AnimationCurve,
  pub fill_color: [AnimationCurve; 4],
  /// 可変フォント軸タグごとのカーブ (例: "wght")
  #[serde(default)]
  pub variation_axes: BTreeMap<[u8; 4], AnimationCurve>,
  /// ストローク別カーブ (strokes のインデックスに対応)
  #[serde(default)]
  pub strokes: Vec<StrokeAnimationCurves>,
  /// 座布団用カーブ (padding, corner_radius, color 等)
  #[serde(default)]
  pub backdrop: BackdropAnimationCurves,
  /// 文字・単語・行単位のアニメータースタック
  #[serde(default)]
  pub animators: Vec<TextAnimator>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceTextTrack {
  /// 時刻昇順の離散テキストスナップショット（常に Hold 補間）
  pub keys: Vec<SourceTextKey>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceTextKey {
  pub id: u64,
  pub time: f32,
  pub text: String,
  #[serde(default)]
  pub spans: Vec<StyleSpan>,
  #[serde(default)]
  pub kerning_overrides: Vec<KerningOverride>,
}
```

### 3.2 `InstanceContent::Text(Box<TextDocument>)` 統合と旧 `.nade` 互換戦略

#### `nade_domain` 側の統合

`crates/domain/src/instance.rs` の `InstanceContent` を以下のように更新する。

```rust
pub enum InstanceContent {
  #[default]
  Empty,
  Text(Box<TextDocument>),
  Solid { width: f32, height: f32, color: [f32; 4] },
  Media(MediaSource),
  Composition(CompositionId),
}
```

`TextDocument` は `Vec` や `BTreeMap`、`AnimationCurve` を含むため `Box<TextDocument>` とし、`InstanceContent` 全体のスタックサイズ（他バリアントのメモリ効率）を肥大化させない。

`Instance` の既存タイムライン操作メソッドも `TextDocument` へ伝播させる。

- `Instance::move_to(start)`: `self.animation.shift(delta)` と `self.effects` に加え、`TextDocument::shift_times(delta)` を呼び、ソーステキストキー・各種 `AnimationCurve`・`TextAnimator` の全キー時刻を同期移動する。
- `Instance::key_times()`: テキスト内部の全アニメーションカーブと `SourceTextTrack` キー時刻をイテレータに含め、タイムラインパネルのひし形キー表示に統合する。
- `Instance::easy_ease(time)`: テキストの数値カーブ・アニメーターカーブも一括で Easy Ease 対象にする（`SourceTextTrack` は離散 Hold 専用のため除外）。
- `Instance::split_at(time)`: クローンによりキーフレームを保持したまま分割する（現行 `clone()` でそのまま整合）。

また、`crates/renderer/src/scene.rs` の `LayerKind` についても、現在は `LayerKind::Text(TextObject)` を渡しているが、新システムでは `LayerKind::Text(Box<EvaluatedText>)` へ移行し、`Scene::from_composition` 内で `document.evaluate(time)` を 1 回だけ評価して `SceneLayer` に詰める（`crates/core/src/object/text.rs` の `TextObject` は `render_objects` 等の旧テスト用互換層として段階的に非推奨化または `TextDocument` へ統合する）。

#### 旧 `.nade` フォーマット互換デシリアライズ戦略

現在 `crates/domain/src/project.rs` の `PROJECT_FORMAT` は `2` である。既存の `.nade` ファイルは `InstanceContent::Text` を以下のフラット JSON で保存している。

```json
{
  "Text": {
    "text": "Hello",
    "font_path": "assets/fonts/Rubik/Rubik_regular.ttf",
    "font_size": 48.0,
    "spacing": 0.0,
    "fill_color": [1.0, 1.0, 1.0, 1.0]
  }
}
```

`PROJECT_FORMAT` を `3` へ更新しつつ、v2 プロジェクトを無劣化・エラーなしで読み込めるよう、**専用の中間デシリアライズ構造体 (`LegacyOrModernText`)** を用いる。

```rust
#[derive(Deserialize)]
#[serde(untagged)]
enum TextWireFormat {
  Modern(Box<TextDocument>),
  Legacy {
    text: String,
    font_path: String,
    font_size: f32,
    spacing: f32,
    fill_color: [f32; 4],
  },
}
```

`Legacy` バリアントがマッチした場合、以下の変換ルールで `TextDocument` を構築する。

1. `source` ← `text`
2. `default_style.font.primary` ← `FontSource::FilePath(font_path)`
3. `default_style.font_size` ← `font_size`
4. `default_style.tracking` ← `0.0`, `default_style.tracking_px` ← `spacing`（旧実装のピクセル単位加算を完全再現）
5. `appearance.fill` ← `TextFill::Solid(fill_color)`
6. `paragraph.writing_mode` ← `WritingMode::HorizontalTb`, `text_align` ← `TextAlign::Center`, `block_align` ← `BlockAlign::Center`（旧 `draw_text` の中央基準と一致）

シリアライズ時は常に最新の `TextDocument` 形式で書き出す（v3 フォーマット）。これにより、旧データのロード互換を 100% 保ちつつ、保存時に新形式へ透過的にアップグレードされる。

---

## 4. アピアランス・合成パイプライン

### 4.1 なぜオフスクリーン多パス合成が必須か

現在のような「1 文字ごとにキャンバスへ直接塗る」方式を拡張してストロークと塗りを各文字ごとに描くと、以下の致命的な描画破綻が発生する。

1. **負のトラッキング / 合字 / カーニングでの侵食問題**:
   文字 A の塗りを描いた後に隣り合う文字 B のストロークを描くと、文字 B の太い縁取りが文字 A の塗りの上に被さり、文字 A が欠けて見える。
2. **半透明文字・半透明ストロークの二重合成問題**:
   文字不透明度や塗りアルファが `0.5` のとき、隣接文字やストロークと塗りが重なる領域で `composite` が 2 回走ると境界が濃く変色する。

これを根本解決するため、テキストレイヤーのラスタライズは **レイヤー単位の独立した Premultiplied RGBA オフスクリーンバッファ（`LayerScratchBuffer`）** に対して以下の厳格なパス順で実行する。

```mermaid
flowchart TD
  Start["テキストローカル領域の<br/>Premultiplied RGBA バッファ確保<br/>(透明初期化: [0, 0, 0, 0])"]
  Pass1["Pass 1: 座布団 (TextBackdrop)<br/>Block / PerLine 矩形を<br/>Squircle 角丸 + 枠線で描画"]
  Pass2["Pass 2: 全文字ストローク<br/>(PaintOrder::StrokeBehindFill 時)<br/>太い外周ストロークから順に合成<br/>(同一ストローク内はアルファ最大値/統合マスクで<br/>隣接文字の重複濃化を防止)"]
  Pass3["Pass 3: 全文字塗り (Fill)<br/>単色 / 線形・放射グラデ<br/>(文字間重複対策の統合アルファまたは順合成)"]
  Pass4["Pass 4: 装飾線 (Underline / Strikethrough)<br/>各行の論理座標に沿って描画"]
  Effects["LayerEffect スタック適用<br/>(nade_effects::apply_stack)"]
  Final["レイヤー不透明度 (layer.opacity) &<br/>BlendMode でメインキャンバスへ合成"]

  Start --> Pass1 --> Pass2 --> Pass3 --> Pass4 --> Effects --> Final
```

> [!IMPORTANT]
> `PaintOrder::FillBehindStroke` が指定された場合は Pass 2 と Pass 3 の順序を入れ替える。`PaintOrder::StrokeBehindFill`（デフォルト）では全文字のストロークを先に統合描画し、その上から全文字の塗りを載せるため、どれほど太い袋文字や負のトラッキングを指定しても文字の塗りがストロークに侵食されない。

#### 半透明・重複部分のアーティファクト防止策

- 同じストローク層（例えば `strokes[0]`）に属する全文字のグリフマスクを、1 つの一時単チャンネルカバレッジバッファ（または Max ブレンド）に合成してから色を乗算するモード（特に `Outside` ストロークや全文字一括不透明度指定時）を採用することで、隣接する文字のストローク同士が重なっても半透明時に境界が濃くならず均一な袋文字になる。
- 文字単位アニメーターで個別文字に異なる `Opacity` や `FillColor` が設定されている場合は、その文字ごとのアニメーター不透明度・色差を尊重しつつ、同一ストロークレイヤーとして背面から順に描画する。

### 4.2 多重ストローク (`TextStroke`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StrokeAlignment {
  /// アウトラインの外側のみに太らせる（塗りが細くならない）
  #[default]
  Outside,
  /// アウトラインの中心線に沿って内外均等に太らせる
  Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StrokeJoin {
  /// 日本語漢字の鋭角な筆致でトゲ・スパイクを出さないデフォルト設定
  #[default]
  Round,
  Miter { limit: f32 },
  Bevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StrokeCap {
  #[default]
  Round,
  Square,
  Butt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PaintOrder {
  #[default]
  StrokeBehindFill,
  FillBehindStroke,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStroke {
  pub enabled: bool,
  pub color: [f32; 4],
  /// ストローク幅 (px、Outside の場合は外側の張り出し幅)
  pub width: f32,
  pub alignment: StrokeAlignment,
  pub join: StrokeJoin,
  pub cap: StrokeCap,
}
```

#### `Outside` ストロークの正確な実現方式

`zeno` で線幅 `2.0 * stroke.width` のストロークパスを描画すると内側にも `width` 分侵入するため、そのままでは塗りが半透明のときに内側ストロークが透けて見える。これを防ぐため、オフスクリーン合成時に以下を行う。

1. `PaintOrder::StrokeBehindFill` かつ塗りが完全不透明 (`fill.alpha == 1.0`) の場合:
   2 倍幅ストローク（`2 * stroke.width`）をそのまま描き、その上に不透明の塗りを被せることで内側は完全に覆われる（高速パス）。
2. 塗りが半透明（`fill.alpha < 1.0`）またはアニメーターで文字が半透明になっている場合、あるいは `PaintOrder::FillBehindStroke` の場合:
   「`2 * stroke.width` のストロークカバレッジ `S`」から「塗りカバレッジ `F`」を差し引く（`effective_S = (S - F).max(0.0)`、あるいは `S * (1.0 - F)` の XOR/Out 演算）ことで、厳密にアウトライン外側にのみストロークを配置する。

多重袋文字（例: 内側白文字 + 赤縁取り 4px + 外側黒縁取り 10px）は、`strokes` ベクタを先頭（内側・最前面側）から末尾（外側・最背面側）または指定描画順でスタックし、描画ループでは **外側のストローク（背面）から内側のストローク（前面）へ** 順に重ねる。

### 4.3 座布団 (`TextBackdrop`)

YouTube 字幕やモーションテロップで頻用される背景プレートを、別レイヤーのソリッドと手動同期させることなくテキスト自身のアピアランスとして提供する。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BackdropScope {
  /// テキスト全体の外接矩形を1枚の座布団で囲む
  #[default]
  Block,
  /// 各行ごとの外接矩形に個別の座布団を引く
  PerLine,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBackdrop {
  pub enabled: bool,
  pub scope: BackdropScope,
  pub fill: TextFill,
  /// パディング [top, right, bottom, left] (px)
  pub padding: [f32; 4],
  /// 角丸半径 (px)。UI/スタイル整合のため Squircle（連続曲率）で描画
  pub corner_radius: f32,
  /// Squircle の曲率指数 (デフォルト 4.0 相当、2.0 で真円角丸、>2 で連続曲率)
  #[serde(default = "default_squircle_n")]
  pub corner_smoothing: f32,
  /// 座布団自体の枠線（任意）
  #[serde(default)]
  pub border: Option<TextStroke>,
}
```

- **Squircle 角丸の描画**: Nade の UI が `iced-squircle` により連続曲率角丸を採用しているデザイン言語と統一するため、座布団の角丸は通常の円弧ではなく Squircle（Superellipse: $|x/r|^n + |y/r|^n = 1$ ベースの SDF 評価）でラスタライズする。ピクセル単位の SDF は回転・拡大時も `LayerMapping` / `Affine` 逆変換と組み合わせて滑らかなアンチエイリアス縁を生成できる。
- **座布団のバウンディング**: 文字のインク外接矩形（ストローク幅を任意で含むか、論理行ボックス基準かを一貫定義：基本は各行の論理グリフ境界 + アニメーター移動後の実領域）に `padding` を加算した矩形とする。

### 4.4 塗りグラデーション & 装飾線

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GradientScope {
  /// テキストブロック全体を基準 (0.0 .. 1.0)
  #[default]
  Block,
  /// 各行単位でグラデーションを繰り返す
  PerLine,
  /// 各文字（書記素クラスタ）単位で適用する
  PerGlyph,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GradientStop {
  pub offset: f32,      // 0.0 ..= 1.0
  pub color: [f32; 4],  // RGBA 0.0 ..= 1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TextFill {
  Solid([f32; 4]),
  LinearGradient {
    angle_deg: f32,
    stops: Vec<GradientStop>,
    scope: GradientScope,
  },
  RadialGradient {
    center: [f32; 2],   // 正規化座標 [0.5, 0.5] が中央
    radius: f32,        // 正規化半径
    stops: Vec<GradientStop>,
    scope: GradientScope,
  },
}
```

- **色補間**: Premultiplied RGBA 空間で補間し、透明色ストップ（例: 白 → 透明）の境界で黒ずみや色濁りが生じないよう制御する。
- **装飾線 (`TextDecoration`)**:
  `kind` (`Underline` / `Strikethrough`), `thickness: Option<f32>`（`None` 時はフォント `post`/`OS/2` テーブル値を採用し、無ければ `font_size * 0.07`）, `offset: f32`, `color: Option<[f32; 4]>`（`None` 時は `fill` 継承）。縦書き時は `Underline` を文字右側の傍線、`Strikethrough` を文字中心軸上の縦線として自動配置する。

### 4.5 実装メモ (M3-a: `nade_typography::rasterizer::render_text_layer`)

- **オフスクリーン**: グリフの制御点ボックス（アウトラインは 1 回だけデコードして `PreparedGlyph` に保持）＋ストローク到達幅（Miter は `miter_limit` 倍）＋オフセット＋装飾線＋座布団を `paint.matrix` で写した矩形をキャンバスにクリップし、その範囲だけの Premultiplied RGBA (`TextLayer`) を確保する。グリフマスクは 1 枚ずつ層サイズの単チャンネルカバレッジへ max 合成し、`Vec<GlyphMask>` は保持しない。`nade_renderer` は完成した `TextLayer` を `paint.opacity` / `paint.blend` で 1 回だけ合成する。
- **パス順**: 座布団 → (`FillOverStroke` 時) ストローク → 塗り → (`StrokeOverFill` 時) ストローク → 装飾線。`appearance.strokes` は「先頭が最前面（内側）」で、描画ループは末尾（外側・背面）から先頭へ。各ストロークは全グリフを 1 枚のカバレッジに統合してから合成し、`Outside` は層全体の塗りカバレッジで `S · (1 − F)` と抜く（半透明塗り・`StrokeOverFill` でも内側に色が出ない）。
- **塗り**: 全グリフの塗りカバレッジを統合し、ピクセルごとに最大寄与グリフの `fill_color` 上書き、またはグラデーション（`Block` = `layout_bounds`、`PerLine` = 行 `bounds`、`PerGlyph` = クラスタ `bounds`）を逆行列で求めたローカル座標でサンプリングする。グラデーションは Premultiplied 空間の LUT で補間する。
- **座布団**: `Block` はエリアテキストでエリア枠、ポイントテキストでは非空行の和集合。`PerLine` は非空行ごと。角は超楕円 (`n = 4`、曲率連続) で、`corner_radius` は各辺から角が消費する長さ。枠線は箱の内側に `border_width` 幅で描く。逆変換の勾配から求めた画面距離で AA するため回転・スキュー後も縁が 1px で滑らか。`clip_rect` ではクリップしない。
- **装飾線**: 行ごと（行頭・行末の空白は除外）に同じ太さ・色の連続クラスタを 1 本の線に統合。横書きは下線 = ベースライン + `0.12 em`、取り消し線 = ベースライン − `0.35 · ascent`。縦書きは下線 = 列の右側の傍線、取り消し線 = 列の中心軸。太さは `thickness` か `max(em / 14, 1)`、色は `color` → クラスタの `fill_color` → レイヤー塗りの順。
- **クリップ**: `OverflowMode::Clip` ではストローク・塗り・装飾線をエリア枠で AA クリップする。

---

## 5. モーショングラフィックス & リッチテキスト

### 5.1 キーフレームアニメーション & `SourceTextTrack`

Nade 既存の `nade_core::AnimationCurve` をそのまま再利用することで、`nade_curve_editor_panel` やタイムライン上のキー操作・Easy Ease（F9）・`shift_times` との完全な統一性を保つ。

- **数値チャンネル**: `font_size`, `tracking`, `line_height`, 可変フォント軸 (`variation_axes`), `stroke.width`, `backdrop.padding[0..4]`, `backdrop.corner_radius` 等。
- **色チャンネル**: `fill_color[4]`, `stroke.color[4]`, `backdrop.fill_color[4]` を R/G/B/A 各 4 本の `AnimationCurve` として保持し、エフェクトの `ParamKind::Color` と同様にチャンネル独立キー・一括キーを可能にする。
- **`SourceTextTrack`（Hold キー）**:
  文字列やスタイルスパンは連続補間できないため、専用の `SourceTextTrack` として時刻昇順の配列を持ち、`evaluate(time)` では `time` 以下の最新キーの `text` / `spans` / `kerning_overrides` を返す（`time` が最初のキーより前の場合は最初のキー、キーが空の場合は `TextDocument::source` を返す）。`SourceTextKey` は常に `Interpolation::Hold` としてタイムライン上に四角形の Hold キーアイコンで表示する。

### 5.2 `TextAnimator`（文字・単語・行アニメーション）

After Effects のテキストアニメーターに相当するプロシージャルな文字単位アニメーション機構を設計する。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SelectorUnit {
  #[default]
  Characters,
  CharactersExcludingSpaces,
  Words,
  Lines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SelectorShape {
  #[default]
  Square,
  RampUp,
  RampDown,
  Triangle,
  Round,
  Smooth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AnchorGrouping {
  #[default]
  Character,
  Word,
  Line,
  All,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RangeSelector {
  pub unit: SelectorUnit,
  /// パーセント (0.0 ..= 100.0) または インデックス（単位切替可能）
  pub start: AnimationCurve,
  pub start_base: f32,       // default: 0.0
  pub end: AnimationCurve,
  pub end_base: f32,         // default: 100.0
  pub offset: AnimationCurve,
  pub offset_base: f32,      // default: 0.0
  pub amount: AnimationCurve,
  pub amount_base: f32,      // default: 1.0 (100%)
  pub shape: SelectorShape,
  pub ease_high: f32,        // -100.0 ..= 100.0
  pub ease_low: f32,         // -100.0 ..= 100.0
  pub randomize_order: bool,
  pub random_seed: u32,
  pub mode: SelectorMode,    // Add, Subtract, Intersect, Min, Max
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AnimatorProperties {
  pub position: Option<[AnimatableScalar; 2]>,
  pub scale: Option<[AnimatableScalar; 2]>,     // 基準 [1.0, 1.0]
  pub rotation_deg: Option<AnimatableScalar>,  // 基準 0.0
  pub skew_deg: Option<AnimatableScalar>,      // 基準 0.0
  pub skew_axis_deg: Option<AnimatableScalar>,
  pub opacity: Option<AnimatableScalar>,       // 基準 1.0
  pub tracking: Option<AnimatableScalar>,      // 1/1000 em 加算
  pub fill_color: Option<[AnimatableScalar; 4]>,
  pub stroke_color: Option<[AnimatableScalar; 4]>,
  pub stroke_width: Option<AnimatableScalar>,
}
```

#### 重み計算と合成ルール

1. **選択単位インデックスの割り当て**:
   `TextLayout` 構築時に全グリフ（書記素クラスタ）へ `(char_idx, non_space_char_idx, word_idx, line_idx)` を付与する。
2. **RangeSelector の重み $w_i \in [-1, 1]$ 算出**:
   ユニット数 $N$ に対し、各ユニットの正規化位置 $u_i \in [0, 1]$（`randomize_order` 有効時は `random_seed` ベースの決定論的 Fisher-Yates シャッフル後のインデックス）を計算する。選択範囲 $[S + O, E + O]$（正規化済み）に対する位置関係から `SelectorShape`（`Square` / `RampUp` / `RampDown` / `Triangle` / `Round` / `Smooth`）を評価し、`ease_high` / `ease_low` によるパワー/エルミート曲線補間と `amount` を掛けて重み $w_i$ を得る。複数セレクターがある場合は `SelectorMode` に従い合成し $[-1, 1]$（または $[0, 1]$）へクランプする。
3. **AnchorGrouping とローカル変換の合成**:
   - **Position / Tracking**: `tracking` はレイアウトのインライン軸方向に蓄積加算されるため、行揃えの基準点（`Start`/`Center`/`End`）に合わせてオフセットを再配分する。`position` は `(dx * w, dy * w)` として単純加算する。
   - **Anchor Point 決定**: `AnchorGrouping`（`Character`: 各文字中心、`Word`: 単語外接中心、`Line`: 行中心、`All`: テキスト全体原点）に応じて各文字のピボット点 $\mathbf{p}_{\text{anchor}}$ を取得する。
   - **Scale / Rotation / Skew**: 複数アニメーターが積まれている場合、位置は加算、回転とスキューは加算、スケールは各アニメーターの `1.0 + (scale - 1.0) * w` を乗算、不透明度は乗算（`opacity_total *= lerp(1.0, prop_opacity, w)`）、色プロパティは前の結果を `lerp(prev, target, w)` で上書きブレンドする。
   - **高品質ラスタライズ継承**: 既存 `crates/renderer/src/lib.rs` の `draw_text` が実装している「最大スケール成分を `render_size` に焼き込み、残差 2×2 線形変換を `zeno` のアウトライン変換へ渡して `screen_door_holes` を防ぐ」手法をそのまま文字単位の `letter_matrix = layer_matrix * animator_local_matrix` へ適用する。

### 5.3 リッチテキスト編集と UTF-8 / 書記素クラスタ安全性

文字列内の書式範囲 (`StyleSpan`) および個別カーニング (`KerningOverride`) は UTF-8 バイトオフセットで表現するが、**マルチバイト文字・結合文字・絵文字・異体字セレクタ (IVS)** の途中でスパンが分断されるとパニックや文字化けを引き起こす。以下の不変条件を `nade_typography` の編集 API (`TextDocument::insert_str`, `delete_range`, `apply_span_style`, `set_kerning`) で強制する。

1. **境界スナップ**: 外部から渡された任意のバイト位置は `unicode-segmentation` の `grapheme_indices(true)` を用いて直近の有効な書記素クラスタ境界へスナップする。
2. **挿入時のスパン・カーニング追従**:
   位置 `pos` に長さ `len` の文字列を挿入したとき:
   - `span.end <= pos`: 不変
   - `span.start < pos && pos < span.end`: `span.end += len`（スパン内入力はスタイルを継承拡大）
   - `span.start >= pos`: `span.start += len; span.end += len`
   - `kerning.byte_offset >= pos`: `kerning.byte_offset += len`
3. **削除時のスパン・カーニング追従**:
   範囲 `[del_start, del_end)` を削除したとき、交差するスパンを切り詰め・シフトし、長さが 0 以下になった空スパンおよび削除範囲内の `KerningOverride` を自動除去する。
4. **スパン正規化**: 編集後に隣接または重複する同一パッチ属性のスパンをマージし、スパン数の肥大化を防ぐ。

### 5.4 ビューア直接編集 (`nade_viewer_panel`)

テキストオブジェクトをダブルクリック（またはテキストツール `Tool::Text` でクリック）することで、ビューア上で直接テキスト編集ができる仕組みを導入する。

1. **モード遷移と状態管理**:
   `ViewerState` に `TextEditSession { instance_id: InstanceId, cursor_byte: usize, anchor_byte: Option<usize>, preedit: Option<(String, Option<(usize, usize)>)> }` を持たせる。
2. **ヒットテスト（座標 → 文字オフセット逆変換）**:
   `TextLayout::hit_test(local_point: [f32; 2]) -> HitTestResult` を `nade_typography` に実装する。
   - ビューアのマウス座標を `LayerMapping::inverse` でテキストローカル座標 `(lx, ly)` へ変換し、さらに `WritingMode` の逆写像で論理座標 `(inline, block)` へ変換する。
   - ブロック座標から該当行を二分探索し、インライン座標から行内の各クラスタ境界（文字の半分より手前なら前側、奥なら後側）を特定して正確な UTF-8 バイト位置を返す。
   - 逆に `TextLayout::selection_rects(start_byte, end_byte)` および `caret_rect(cursor_byte)` により、横書き・縦書きを問わず回転・拡大されたビューア上に選択ハイライトと点滅キャレットをオーバーレイ描画する。
3. **IME（日本語変換）ハンドリング**:
   Iced のウィンドウ IME イベント（`Ime::Enabled`, `Ime::Preedit(text, cursor)`, `Ime::Commit(text)`, `Ime::Disabled`）を `TextEditSession` で受け取り、未確定文字列 `preedit` をカーソル位置へ一時的に合成して `EvaluatedText` / `TextLayout` に流し込むことで、縦書きや回転・アニメーター付きのリアルタイム状態で日本語変換候補・下線付きプリエディットを表示できる。
4. **ショートカット競合回避**:
   `TextEditSession` がアクティブな間は、キーイベントのディスパッチ優先度を最上位とし、以下のキーを再生・ツール切替等のグローバルショートカットへ流さない。
   - `Space`（再生トグル抑止 → 空白文字入力）
   - 文字キー単体（ツール切替・K/J/L シャトル等抑止 → 文字入力）
   - `Backspace` / `Delete`（レイヤー削除抑止 → 文字削除）
   - 矢印キー（フレームステップ・ナッジ抑止 → カーソル移動。縦書き時は `↑`/`↓` をインライン前後移動、`←`/`→` をブロック行間移動に割り当て直感的操作を実現）
   - 確定・離脱キー: `Escape` または `Cmd+Enter` / `Ctrl+Enter`（`Enter` 単体は改行入力、確定は `Escape` / 修飾 `Enter` / テキスト枠外クリック）。

---

## 6. キャッシュ・ワークフロー・マイルストーン

### 6.1 3 層キャッシュアーキテクチャ

プレビュー再生（60fps）やインスペクタの数値ドラッグ中もフレーム落ちさせないため、計算コストに応じて 3 層にキャッシュを分離する。

```
[L1: FontCatalog]        フォントバイナリ・fontdb::Database・FontId→ファミリ解決結果（プロセス共有）
       │
       ▼
[L2: TextLayoutCache]    シェーピング・BiDi・禁則改行・縦書き原点済みの TextLayout（レイヤー単位 LRU）
       │
       ▼
[L3: GlyphMaskCache]     zeno によるラスタライズ済みグリフ／ストロークマスク（Compositor 単位 LRU）
```

1. **`FontCatalog`（プロセス永続 + プロジェクトアセット連携）**:
   - 起動時またはバックグラウンドスレッドで `fontdb::Database::load_system_fonts()` を実行し、バンドルフォント（`assets/fonts`）とプロジェクト内 `Font` アセットを登録する。
   - 同一フォントファイルの読み込みは `Arc<Vec<u8>>` で共有し、`harfrust::FontRef` / `skrifa::FontRef` はこのバイトスライスからゼロコピー生成する。
   - `FontFallbackResolver` は文字単位（またはスクリプト単位）で `primary` フォントにグリフ (`charmap.map(ch)`) が無いか検査し、欠落時は `fallbacks` → システムの同ウェイト CJK/絵文字フォント（例: ヒラギノ角ゴ、游ゴシック、Noto Sans CJK、Apple Color Emoji）へフォールバックする。
2. **`TextLayoutCache`（シェーピング結果キャッシュ）**:
   - **キャッシュキー**: `(hash(source, spans, kerning_overrides, default_style, paragraph, box_mode, resolved_font_ids))`
   - **重要な設計上の利点**: レイヤー全体の `Transform`（位置・回転・スケール・不透明度）や `TextAnimator` の `position`/`opacity`/`rotation`/`scale` が毎フレーム変化しても、文字列やフォントサイズ・トラッキング・ボックス幅が変わらない限り **L2 キャッシュが 100% ヒット** し、コストの高い `harfrust` シェーピングと UAX #14 禁則改行を一切再実行せずに済む。
   - 容量上限: 例として最大 256 エントリ（LRU 回収）。
3. **`GlyphMaskCache`（ラスタライズマスクキャッシュ）**:
   - **キャッシュキー**: `(FontId, GlyphId, quantize_px(font_size * bake), quantize_mat2x2(post), variation_axes_hash, stroke_spec_hash)`
   - **量子化戦略**: 平行移動（`tx, ty`）のみが変化するアニメーションやパン操作では、アウトラインのサブピクセル位置を量子化なし（または 1/4px スナップの位相キー）にすることで、同じグリフマスクを複数フレーム・複数文字で再利用できる。回転やスケールが毎フレーム変化する場合はキャッシュヒット率が下がるため、LRU のメモリバジェット上限（例: 64 MiB）を厳格に設定してメモリ膨張を防止する。

### 6.2 スタイルプリセット & SRT 字幕インポート

#### スタイルプリセット (`TextStylePreset`)

よく使うテロップデザイン（白文字＋黒袋文字＋半透明座布団、縦書きシネマティック見出し等）をワンクリックで適用・保存できるプリセット形式を定義する。

- `TextStylePreset { name: String, style: CharacterStyle, paragraph: ParagraphStyle, appearance: TextAppearance }`
- テキスト文字列 (`source`) やタイムラインキー (`animation`) は上書きせず、デザイン属性のみを選択中のテキストレイヤーへ適用する（部分的適用フラグ: 文字/段落/アピアランス別チェック対応可能）。

#### SRT 字幕インポート (`nade_typography::srt`)

動画編集・テロップ制作ワークフロー向け標準字幕ファイル（`.srt`）のパーサーおよびインポート変換器を提供する。

1. **パース仕様**:
   - インデックス番号、`HH:MM:SS,mmm --> HH:MM:SS,mmm`（`.` 区切りにも対応）、複数行テキスト、UTF-8 BOM 自動除去、HTML 風タグ（`<b>`, `<i>`, `<font color="...">`）の `StyleSpan` へのベストエフォート変換（またはタグ除去オプション）。
2. **コンポジションへの 2 通りの取り込みモード**:
   - **モード A: 個別レイヤー展開（クリップ単位）**:
     各字幕エントリを個別の `Instance`（`start_time`, `duration`, `InstanceContent::Text`）として指定トラックへ配置する。タイムライン上での個別トリム・位置微調整・プリセットの個別適用に向く。
   - **モード B: 単一レイヤー `SourceTextTrack` 統合**:
     1 つのテキスト `Instance` を生成し、全字幕の切り替えを `SourceTextTrack` の Hold キー（無音・字幕空白区間は空文字キーを自動挿入）として格納する。全字幕に対してフォント変更・座布団・アニメーターを一括適用・修正したい場合に最適。

### 6.3 段階的実装ロードマップ (M1 〜 M6)

既存のビルド・テストを壊さずに段階的に機能を立ち上げるため、以下の 6 マイルストーンに分割して実装する。

| マイルストーン | スコープ | 主な成果物・受け入れ基準 |
| --- | --- | --- |
| **M1: クレート基盤 & 横書きシェーピング統合** | `crates/typography` 新設、`FontCatalog`、`TextDocument` コアモデル、横書き `harfrust` + `skrifa` + `zeno` パイプライン、`InstanceContent::Text(Box<TextDocument>)` 移行、v2 `.nade` 互換ロード | 既存テスト全通過。合字・カーニング・日本語フォントフォールバック・`TextAlign`/`BlockAlign`/`Area` 折り返しが動作。旧 `.nade` ファイルが無劣化で開ける。 |
| **M2: 日本語縦書き組版コア** | 論理軸 `(inline, block)` 完全導入、`WritingMode::VerticalRl`、`vert`/`vrt2`/`vpal`/`vkrn`、`VORG`/`vmtx`/`vhea` 原点計算、`TextOrientation` (`Mixed`/`Upright`/`Sideways`)、縦中横（スパン+自動数字）、UAX #14 禁則処理（追い出し・ぶら下げ） | 縦書き例文（漢字・仮名・約物・英数字混在・2桁数字縦中横）のゴールデン画像テスト通過。禁則文字が行頭/行末で適切に処理される。 |
| **M3: アピアランス・合成パイプライン** | オフスクリーン Premultiplied RGBA 4 パス合成、多重 `TextStroke` (`Outside`/`Center`, `Round`/`Miter`/`Bevel`, `PaintOrder`)、`TextBackdrop`（Block/PerLine、Squircle 角丸、枠線）、線形/放射グラデーション、装飾線 | 負のトラッキングや半透明文字＋`Outside` ストロークで侵食や二重濃化が発生しない。`LayerEffect` との併用テスト通過。 |
| **M4: モーショングラフィックス & キーフレーム** | `TextAnimation` 数値/色/可変軸カーブ評価、`SourceTextTrack` (Hold キー)、`TextAnimator` (`RangeSelector`, `AnchorGrouping`, 位置/回転/スケール/スキュー/不透明度/色)、`GlyphMaskCache` / `TextLayoutCache`、タイムライン & カーブエディタ連携 | レイヤー移動/分割/Easy Ease にテキストキーが追従。1文字ずつフェードイン・ポップアップするアニメーターが再生時に 60fps 目標内で動作。 |
| **M5: リッチテキスト & ビューア直接編集** | `StyleSpan` / `KerningOverride` の書記素クラスタ安全編集 API、`TextLayout::hit_test`・選択矩形生成、`nade_viewer_panel` インライン編集・IME プリエディット・ショートカット競合回避、`nade_inspector_panel` UI 拡張 | 絵文字・結合文字・縦書きテキスト上でのマウス範囲選択と IME 変換入力が破綻なく動作。編集中に Space/Delete 等がショートカット誤爆しない。 |
| **M6: ワークフロー・プリセット & SRT** | `TextStylePreset` 保存/適用 UI、`.srt` パーサーおよびインポート（個別クリップ展開 / `SourceTextTrack` 統合の 2 モード）、パフォーマンスプロファイリング・メモリ制限チューニング | 標準 `.srt` ファイルの読み込みと両モード変換テスト通過。長文テキスト（1000 文字超）および多数テロッププロジェクトでのキャッシュ効率・メモリ上限検証完了。 |
