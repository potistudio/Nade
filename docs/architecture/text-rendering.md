# テキスト描画・エフェクト適用の設計

## 状態

設計合意済み（実装前）。本文書は、テキストのペイントとエフェクトの責務を分離し、
グリフ単位・スパン単位の任意エフェクトを可能にするための目標構造を定義する。
現行の `nade_typography::rasterizer` は移行完了までの暫定配置とする。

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
  ├─ nade_effect_model   EffectKind / EffectStack / EvaluatedEffect
  ├─ nade_typography     TextDocument / EvaluatedText / TextLayout / TextPaintList
  │    └─ nade_domain    Project / Instance / LayerEffect
  ├─ nade_effects        Surface に対するエフェクト実行
  └─ nade_renderer       Coverage ラスタライズ / Paint / Effects / 合成
```

### 3.2 変更点

- `nade_typography::rasterizer`、`TextLayer`、`GlyphMaskCache` を
  `nade_renderer`（または `nade_text_render`）へ移す。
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
