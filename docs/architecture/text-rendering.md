# テキスト描画・エフェクト適用の設計

## 状態

実装済み（Phase 1〜5）。本文書は、テキストのペイントとエフェクトの責務を分離し、
グリフ単位・スパン単位の任意エフェクトを可能にするための構造を定義する。
実装で確定した事項は [8. 実装メモ](#8-実装メモ) にまとめる。

## 1. 背景

現行構成では、テキストに関する次の 2 つが同じクレートに置かれている。

- モデル・評価・シェーピング・レイアウト（`TextDocument`, `EvaluatedText`, `TextLayout`）
- グリフのラスタライズ、Fill / Stroke の描画、テキストレイヤーの合成
  (`nade_typography::rasterizer`, `TextLayer`, `GlyphMaskCache`)

また `TextAppearance` は Fill / Stroke / 背景ボックス / 装飾という固定のペイント集合で、
任意のエフェクトをグリフやスパンに付ける表現を持たない。`nade_effects` はレイヤー全体の
`Surface` に対する後処理に限定されているため、テキストのグリフ単位エフェクトを扱えない。

## 2. 決定

テキストを次の 3 層に分ける。

| 層 | 責務 | 例 |
| --- | --- | --- |
| Coverage | どのピクセルが文字の形に入るか | グリフ輪郭、Faux Bold の膨張、Stroke の内外拡張、装飾線、背景ボックス |
| Paint | Coverage にどの色を乗せるか | Fill の単色 / グラデーション、Stroke 色、装飾色、描画順 |
| Effects | ペイント済みノードに何をするか | Blur、Glow、Drop Shadow、色変換など |

- Fill / Stroke はエフェクトではなくペイントである。
- Stroke は Coverage（拡張量・位置・結合）と Paint（色）の両方を持つ。
- エフェクトは Coverage / Paint のどちらでもなく、ペイント結果に対するノード処理である。
- シェーピング、字送り、改行、配置は Coverage の前段のレイアウト責務である。
- Text はレイアウトとペイント記述（Coverage + Paint + Effects）を出力し、
  ラスタライズ・ペイント実行・エフェクト適用・合成は Renderer が行う。

### 2.1 レンダーノード

任意の描画対象を `PaintNode` とし、エフェクトはノードに付く。

```rust
PaintNode {
    coverage: GlyphRun | ExpandedOutline | Box | Line,
    paint: Solid | Gradient,
    effects: EffectStack,
    transform: Affine,
    opacity: f32,
    blend: BlendMode,
}
```

- レイヤーエフェクトはレイヤーノードの `effects` になる。
- テキストのスパン / グリフエフェクトは、その `PaintNode` の `effects` になる。
- 複数のグリフを同一 Coverage / Paint / Effects でまとめられる場合は 1 ノードにバッチし、
  グリフごとに異なる場合だけグリフ単位に分割する。

### 2.2 実行順序

```text
TextDocument
  → evaluate(time)
  → TextLayout（グリフ位置・字体・スパン）
  → TextPaintList（PaintNode の列）

Renderer:
  Coverage をラスタライズ
    → Paint を適用
    → PaintNode の Effects を適用
    → 親ノード / レイヤーの Effects を適用
    → 合成
```

エフェクトは `nade_effects::apply_stack` のような Surface 処理として実行され、
グリフやスパンの概念を知らない。テキスト側は「どのノードにどのエフェクトスタックを付けるか」
だけを記述する。

## 3. クレート境界

### 3.1 目標依存グラフ

```text
nade_core
  ├─ nade_effect_model   EffectKind / LayerEffect / EffectStack / EvaluatedEffect
  │    ├─ nade_effects   Surface に対するエフェクト実行
  │    └─ nade_typography  TextDocument / EvaluatedText / TextLayout / TextPaintList
  │         ├─ nade_domain       Project / Instance（EffectStack を保持）
  │         └─ nade_text_render  Coverage ラスタライズ / Paint / TextLayer / GlyphMaskCache
  └─ nade_renderer       PaintNode ごとの描画 / Effects / 合成
```

### 3.2 変更点

- `nade_typography::rasterizer`、`TextLayer`、`GlyphMaskCache` を
  `nade_text_render` へ移す（`nade_renderer` が利用する）。
- `EffectKind` / `EffectStack` / `EvaluatedEffect` を `nade_domain` から
  下位の `nade_effect_model` へ移す。
- `nade_effects` は Surface 処理専用とし、テキストやドメインに依存しない。
- `nade_typography` はモデル・評価・レイアウト・ペイント記述のみを持つ。

`CharacterStyle` / `StyleSpan` にエフェクトスタックを追加する場合、エフェクト定義が
`nade_typography` より下にある必要がある。これが `nade_effect_model` を置く理由である。

## 4. データモデル

- `TextAppearance` の Fill / Stroke は Paint 記述として維持する。
- 任意エフェクトは `EffectStack` としてスパン / グリフ / ペイントノードに付ける。
- `EffectStack` は `TextDocument` 内で完結してシリアライズできるようにする。
- 既存プロジェクトは空のエフェクトスタックとして読み込む（スキーマ移行）。
- エフェクトパラメータのアニメーションは、まず静的なスタックから開始し、
  後続で既存の Effect カーブまたは Text Animator チャンネルへ接続する。

## 5. 移行計画

1. **Phase 1: ラスタライザ移設**
   - `rasterizer` / `TextLayer` / `GlyphMaskCache` を Renderer へ移す。
   - `nade_typography` はレイアウトとペイント記述までにする。
   - 見た目と既存テスト結果は変えない。
2. **Phase 2: エフェクトモデル分離**
   - `nade_effect_model` を新設し、`EffectKind` / `EffectStack` / `EvaluatedEffect` を移す。
   - `nade_effects` と `nade_domain` の依存を更新する。
3. **Phase 3: レンダーノード**
   - `PaintNode` と `TextPaintList` を導入する。
   - 既存のレイヤーエフェクトをレイヤーノードのスタックとして表現する。
   - 既存のテキスト描画を 1 つの `PaintNode` として包み、出力を一致させる。
4. **Phase 4: スパン / グリフエフェクト**
   - スパン / グリフに `EffectStack` を追加する。
   - Renderer で同一スタック単位のバッチ描画とエフェクト適用を実装する。
5. **Phase 5: UI / プロジェクト移行**
   - Effects セクションに対象（Layer / Text Span / Glyph）を追加する。
   - プロジェクトファイルの移行と Undo を整備する。

## 6. 未決事項

- グリフ単位エフェクトのバッチ粒度と、重なり・半透明の合成順。
- Blur / Drop Shadow のための Surface 余白と描画境界。
- 「Fill だけにエフェクト、Stroke には掛けない」を許すか。
  許す場合は Fill / Stroke を別 `PaintNode` に分割する。
- エフェクトパラメータのアニメーションを Effect カーブと Text Animator のどちらで駆動するか。
- エフェクト込みの描画境界と、既存のレイアウト境界 / ギズモの分離。
- 既存 `TextAppearance` のプリセット・シリアライズとの互換性。

## 7. 却下した代替案

- **Fill / Stroke を Effects へ移動する**: スパン単位のペイント、グリフ単位グラデーション、
  複数ストロークの描画順が失われる。
- **Text のデータだけを Effects へ渡す**: Effects はグリフ形状・マスク・スパンを知らないため、
  テキストラスタライザを兼ねることになる。Coverage の所有は Renderer に置く。
- **レイヤーエフェクトの延長でテキストエフェクトを表現する**: エフェクト対象がレイヤー単位に
  固定され、グリフ / スパン単位の自由度を提供できない。

## 8. 実装メモ

### 8.1 クレート

- ラスタライザは新設の `nade_text_render` に置いた。ピクセルテストが大きいため
  `nade_renderer` から独立させ、`nade_renderer` はそれを呼ぶ合成側に徹する。
- 汎用 LRU は `nade_typography::lru` として公開し、`TextLayoutCache` と
  `nade_text_render::GlyphMaskCache` が共有する。
- `nade_effect_model` は `EffectStack`（ID 採番・並べ替え・評価）を持つ。
  `Instance::effects` も `EffectStack` で、`Vec<LayerEffect>` と同じ形でシリアライズする。
  `nade_domain` は互換のため型を再エクスポートする。

### 8.2 レンダーノード

- `PaintNode` は `coverage: TextCoverage`（クラスタ選択＋背景ボックスを描くか）、
  `effects`、`transform`、`opacity`、`blend` を持つ。Paint は独立フィールドにせず、
  `EvaluatedText` の `TextAppearance`（スパン上書き・アニメーター込み）を参照する。
- Coverage の GlyphRun / ExpandedOutline / Line は選択クラスタのグリフ・ストローク・装飾、
  Box は背景ボックスに対応する。グラデーションはテキスト全体基準のままなので、
  ノードを跨いでも連続する。
- レイヤーノードは `nade_renderer::SceneLayer` で、その `effects` がレイヤーエフェクト。

### 8.3 バッチ規則（6 章「バッチ粒度」の決定）

`TextPaintList::new` はクラスタを有効なエフェクトスタックで分ける。

- エフェクトの無いクラスタと背景ボックス: 最下層の素のノード 1 つ。
  エフェクトの無いテキストは素のノード 1 つだけになり、従来の高速パスで描かれる。
- `TextEffectScope::Span`: 同じスタックを持つクラスタは離れていても 1 ノードにまとめる。
- `TextEffectScope::Glyph`: クラスタごとに 1 ノード。
- エフェクトノードは先頭クラスタ順に重ね、ノード内は従来の 5 パス合成、
  ノード間は各ノードの不透明度・描画モードで float のグループへ合成し、
  グループをレイヤーの不透明度・描画モードでキャンバスへ合成する。

### 8.4 データモデル

- `CharacterStyle` / `CharacterStylePatch` に `effects: EffectStack` と
  `effect_scope: TextEffectScope` を追加した。空・既定値はシリアライズしない。
- エフェクトはレイアウトに影響しない。`LayoutCacheKey` に含めず、エフェクトだけが
  異なるスタイル区間は 1 つのシェーピングランとして扱う（カーニング・合字が切れない）。
- プロジェクト形式を 4 に上げた。形式 3 以前は空のスタックとして読み、
  旧バージョンは形式 4 を拒否する（テキストエフェクトを黙って捨てない）。

### 8.5 UI

- インスペクタの Effects セクションに Target（Layer / Text Span / Glyph）を追加した。
  テキスト対象は選択範囲があればそのスパン、無ければテキスト全体（既定スタイル）を編集する。
- 編集は通常の Undo チェックポイントに乗る。
- テキストエフェクトは当面静的で、キーフレーム操作は拒否する
  （キーがタイムライン上のレイヤー移動に追従しないため。6 章のアニメーション駆動は未決のまま）。

### 8.6 残課題

- エフェクト付きノードはキャンバス全体の `Surface` で処理する。
  余白付きの局所 Surface（6 章「Surface 余白と描画境界」）は未実装で、
  グリフ単位エフェクトを多数のグリフへ掛けると重い。
- Fill / Stroke を別ノードに分けるかは未決のまま（現状は同一ノード）。

## 9. カラーグリフ

カラーフォント（`COLR` v0 / v1、`SVG `、`sbix`、`CBDT`）のグリフは `nade_text_render::color` が
RGBA 画像として描き、**そのアルファを Fill の Coverage として** 通常のグリフと同じ合成に流す。
重なりの max-union、不透明度、アニメーター、ペイントノード、GPU 合成は通常のグリフと共通である。

- **優先順位**: 1 つのグリフに複数の形式があれば `COLR` → `SVG ` → `sbix` → `CBDT`。
  拡大できる形式を優先する。
- **描画**: `COLR` は `skrifa` の `ColorPainter` で自前描画（グラデーション、合成モードを含む）。
  レイヤーは中身を外側のクリップで切らず、合成するときに一度だけ切る（縁のアンチエイリアスを二重に
  掛けない）。グラデーションの補間はブラウザと同じく sRGB で行う。
  `SVG ` は `resvg`（文書内の `var(--colorN)` は先に色へ置き換え、文字色はルート要素の `color` として
  渡すので、`currentColor` は途中の要素の `color` に従う。外部ファイルは読まない）。
  1 文書に多数のグリフが入るので、使わないグリフの要素を除いた文書だけを解析する（参照先の中にある
  グリフは残す）。
  ビットマップは最大のストライクを縮小画像つきで補間し、片方向だけの縮小ではもう片方の細部を残す。
- **上限**: フォントは信頼できない入力として扱う。`COLR` のレイヤーとクリップは 1 グリフ 1 GiB、`SVG `
  文書は展開後 64 MiB、`var()` の代替色の入れ子は 16 段まで。超えたグリフは描かない（代替色は `none`）。
  画像は一辺 4096 px まで、`SVG ` に埋め込めるのは PNG、JPEG、SVG だけ（圧縮した SVG は、1 文書の合計で展開後 64 MiB まで）。グレーのビットマップは色を持たないので、カラーグリフとして数えない。
- **ストローク**: 画像のアルファからなぞった輪郭（内側の穴を含む）に掛ける。形式によらず見た目どおりの
  形を囲み、レイヤーの継ぎ目に線は出ない。ストロークがあるとき、半透明の内側は「全面を覆う半透明の
  色」として扱い、下のストロークを透けさせない（半透明の Fill を持つ通常のグリフと同じ）。
  グリフが重なるピクセルでは、ストロークの有無によらず、アルファまで含めて最も濃いグリフの色を使う。
- **色**: `ColorGlyphPaint` がピクセルごとに決める（[typography.md](typography.md) 参照）。`COLR` の
  前景色 (`0xFFFF`) と `currentColor` は文字の Fill 色で、グラデーションなら中央の色になる。
- **Faux Bold** は掛からない（太らせる輪郭がない）。`Fill` で塗り、グリフに通常の輪郭があるときは
  その輪郭を使うので掛かる。面積のない輪郭（カラーフォントが枠を示すために置く点や線）は輪郭と
  みなさず、画像を使う。
- **キャッシュ**: `GlyphMaskCache` に描画済み画像の LRU を加えた。マスクと同じく 1/4 px 位相で共有し、
  推定 512×512 px を超えるものは保存せず見える範囲だけを描く。
  フォントのデータは画像を描くときだけ読み、画像がキャッシュにあれば使う色と境界だけで足りる。
  解析済みの SVG はグリフごとに直近 4 配色まで持ち、なぞった輪郭は通常の輪郭と同じ LRU に実際の大きさで数える。
- **テスト**: 形式ごとの小さな合成フォントを `crates/typography/tests/fonts/generate.py` で作る。
