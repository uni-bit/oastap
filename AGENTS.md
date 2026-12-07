# AGENTS.md — 開発・実装ガイドライン

このファイルは、開発者およびコーディングエージェントが **`specwatch` を暗黙の推測なしで実装・検証するための行動規範と設計契約** です。

---

## 0. 最初に必ず読む順序

1. 本ファイル（`AGENTS.md`）
2. [`NON_GOALS.md`](NON_GOALS.md)（実装してはいけないもの・後回しにするものの確認）
3. [`docs/requirements.md`](docs/requirements.md)（MUST/SHOULD 区分と受入基準）
4. [`docs/architecture.md`](docs/architecture.md)（ワークスペース構成・クレート版・モジュール境界）
5. [`docs/algorithms.md`](docs/algorithms.md)（各コアアルゴリズムの厳密仕様）
6. [`docs/cli-spec.md`](docs/cli-spec.md) および [`docs/rules.md`](docs/rules.md)（外部インターフェース契約）
7. [`docs/roadmap.md`](docs/roadmap.md)（着手順序と Day 1 スパイク）

---

## 1. 絶対原則（P1〜P6）

実装上の迷いが生じた場合は、常に以下の 6 原則に立ち返ってください。

| ID | 原則 | 実装上の具体的ルール |
| --- | --- | --- |
| **P1** | **ホットパス非干渉** | プロキシの応答経路（`handle` → 上流転送 → `TeeBody::poll_frame`）で**検証・キュー待機・ブロッキングロックを一切行わない**。過負荷時は待機せず `SizeLimit` / `BudgetExhausted` でボディ記録を打ち切り、または `dropped` を計数して縮退する。 |
| **P2** | **決定論的出力** | 同一入力（順不同の並列テスト等）に対して**常に同一バイト列**を出力する。出力・指紋・パッチ生成に `std::collections::HashMap` や `DefaultHasher` の反復順・ハッシュ値を混入させない。必ず `BTreeMap` / `BTreeSet` / `Ord` ソート / 固定シード FNV-1a を用いる。 |
| **P3** | **ゼロ C 依存・ゼロネットワーク** | `openssl-sys`, `native-tls`, `ring`, `aws-lc-sys` を依存に含めない（`deny.toml` で CI 禁止）。`jsonschema` は `default-features = false` とし、仕様書内の外部 URL `$ref` への HTTP フェッチ経路を物理的に遮断する。 |
| **P4** | **コアの純粋同期性** | `crates/specwatch-core` には `tokio`, `hyper`, `hyper-util`, `flume` を**依存させない**。コアは純粋な同期関数・データ構造のみで構成し、単体テストと `proptest` の対象を集約する。 |
| **P5** | **サイレントスキップ禁止** | スキーマコンパイル失敗や不正 `$ref` を黙って無視しない（起動時 `exit 3`）。未対応構文（例: `deepObject`、フォーム送信等）に遭遇した場合は必ず `SW-SPEC-UNSUPPORTED` 等の Finding（`info` 以上）として出力に残す。 |
| **P6** | **非目標の遵守** | [`NON_GOALS.md`](NON_GOALS.md) に列挙された機能は MVP で実装しない。勝手な拡張（モック機能、HTTPS MITM 等）を入れない。 |

---

## 2. 環境・ツールチェーンの前提（隠れ前提の排除）

- **Rust Toolchain**: **1.88.0 以上**（Rust Edition `2024`）。`if let ... && let ...`（let chains, Rust 1.88 で安定化）を使用しているため MSRV は 1.88.0。依存側も `jsonschema = "0.64.0"` / `hyper-util = "0.1.21"` が 1.85.0 以上、`criterion = "0.8.2"` が 1.86 以上を要求する。
- **使用禁止クレート**:
  - `serde_yaml`（`RUSTSEC-2024-0449` 対象・非保守のため禁止）
  - `openssl-sys`, `native-tls`, `ring`, `aws-lc-sys`（C 依存回避のため禁止）
  - `openapiv3`（OpenAPI 3.0.x 専用で 3.1 非対応のため禁止）
- **JSON キー順序**: `serde_json` は必ず `features = ["preserve_order"]` を有効化する。無効化すると JSON Patch 出力・フォーマット適用後のキー順が壊れる。
- **リリースプロファイル**: `[profile.release]` で `panic = "abort"` を設定してはならない（プロキシ検証ワーカー内で `std::panic::catch_unwind` を使用するため `panic = "unwind"` を維持する）。

---

## 3. モジュール境界ルール（厳守）

`crates/specwatch-core` 内の依存方向は一方向（DAG）を維持してください。

- `pointer` は最下層であり、他モジュールへ依存しない。
- `source` は `pointer` のみに依存し、`spec` 以上へ依存しない。
- `traffic` は `spec`, `schema`, `router`, `check` へ依存しない（仕様非依存の HTTP/HAR 正規化表現）。
- `spec`, `schema`, `router` は `traffic` や `check` へ依存しない。
- `check` は 1 `Exchange` を受け取る純粋関数 `Engine::check(&self, ex: &Exchange) -> CheckOutcome` のみを提供し、`infer`/`patch`/`report` へ依存しない。
- `report`（core 側）は端末の色制御や `anstream` / `miette` Fancy レンダリングに依存しない（端末描画は `crates/specwatch/src/term.rs` に隔離）。

---

## 4. 実装で踏みがちな罠（事前注意リスト）

以下は過去の設計レビューで特定された具体的落とし穴です。必ず [`docs/algorithms.md`](docs/algorithms.md) の指定どおりに実装してください。

1. **`saphyr-parser` の `Marker` 単位**: バイトオフセットではなく **文字（char）インデックス** の場合がある。マルチバイト UTF-8（日本語 `description` 等）で行・列・テキスト編集がズレないよう、最初に `char_idx -> byte_offset` 変換表（または実挙動確認）を構築すること（W1-01s スパイクで確認）。
2. **`jsonschema` の部分スキーマ `$ref` 解決**: `#/components/schemas/Pet` は OpenAPI 文書ルート基準であるため、部分 `Value` を単体で `jsonschema::validator_for` に渡すと `$ref` 解決が失敗する。必ず文書全体を `specwatch:///request.json` / `specwatch:///response.json` として Registry に登録し、`{"$ref": "specwatch:///request.json#<pointer>"}` ラッパーをコンパイルすること。
3. **Request / Response ビューの `writeOnly` 扱い**: Response ビューでは `writeOnly: true` プロパティを **`required` 配列からのみ除去し、`properties` からは削除しない**。`properties` ごと消すと `additionalProperties: false` のスキーマで `SW-RES-BODY-SCHEMA` と `SW-RES-WRITEONLY-RETURNED` が二重発火するため。
4. **URL パスセグメントのパーセント復号順序**: まず `/` で文字列分割し、**分割後の各セグメントに対してパーセント復号**を行う。分割前に復号すると `%2F` がパス区切りと誤認される。
5. **`TeeBody` の未 poll 破棄**: 空ボディ等で 1 度も `poll_frame` されずに `Drop` された場合、無条件に `Aborted` にしてはならない。`this.inner.is_end_stream()` が `true` なら `Complete` とみなす。

---

## 5. 実装手順とチェックリスト

作業は [`docs/roadmap.md`](docs/roadmap.md) の **W1-01 → W1-01s（スパイク）→ W1-02 〜 W3-05** の順で進めてください。

各 PR / コミット完了前に、以下を必ず実行しパスすることを確認してください：

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo deny check
```
