# specwatch

> **OpenAPI 3.1 ネイティブ契約検証プロキシ ＆ トラフィック仕様パッチ生成 CLI（Rust / 単一バイナリ）**

`specwatch` は、既存の結合テストや E2E テストで流れる HTTP トラフィック（HAR 1.2 ファイル、または透過リバースプロキシ経由のライブ通信）を観測し、**OpenAPI 3.0 / 3.1 仕様書との契約違反（ドリフト）を厳密に検出**するとともに、**仕様カバレッジ計測**および**最小差分の OpenAPI 仕様パッチ（RFC 6902 JSON Patch / Unified YAML Diff）の生成**を単一バイナリで行う CLI ツールです。

---

## なぜ `specwatch` を作るのか

2024年末〜2026年初頭にかけて、REST API 契約テスト領域の定番 OSS が相次いでアーカイブ・非 OSI ライセンス化しました。

- `apiaryio/dredd`: 2024年11月アーカイブ（OpenAPI 3 対応は experimental のまま終了）
- `opticdev/optic`: 2026年1月アーカイブ（`optic capture --update` に相当する成熟した OSI 準拠 OSS 後継が不在）
- `pb33f/wiretap`: 継続更新されているがライセンスが **BSL 1.1**（非 OSI 準拠）
- `stoplightio/prism`: OpenAPI 3.1 の `$schema` 欠落時に AJV Draft-07 へフォールバックする不具合（`#2797`）、`discriminator` 未対応（`#2345`）、`linux/arm64` Docker イメージ未配信（`#2786`）等を抱える

`specwatch` は **MIT OR Apache-2.0（純 OSI）**・**外部ランタイム / C ライブラリ非依存**・**OpenAPI 3.1 (JSON Schema Draft 2020-12) ネイティブ** でこの空白を埋めます。

---

## 設計・仕様ドキュメント

本リポジトリでは、実装時の解釈の揺れや暗黙の前提をなくすため、アーキテクチャ・CLI 契約・コアアルゴリズム・非目標を以下のドキュメントに集約しています。開発・コントリビュート時は [`AGENTS.md`](AGENTS.md) から順に参照してください。

| ドキュメント | 役割 |
| --- | --- |
| [`AGENTS.md`](AGENTS.md) | **最初に読むファイル**。設計原則（P1〜P6）、作業順序、禁止事項、境界条件 |
| [`NON_GOALS.md`](NON_GOALS.md) | スコープ肥大化・保守負荷を防ぐための明示的 Non-Goals（v0.2 以降 / 恒久非目標） |
| [`docs/requirements.md`](docs/requirements.md) | MUST / SHOULD / NON-GOAL / NEVER 要件一覧、入力境界値、非機能要件・受入基準 |
| [`docs/architecture.md`](docs/architecture.md) | 2 クレート Cargo ワークスペース構成、`Cargo.toml` 確定版、IR・プロキシパイプライン設計 |
| [`docs/cli-spec.md`](docs/cli-spec.md) | 全サブコマンド・フラグ・環境変数・サイズ/時間文字列パーサ仕様・終了コード・4形式出力仕様 |
| [`docs/algorithms.md`](docs/algorithms.md) | YAML/SpanIndex（char→byte変換）、`$ref` 循環対策、3.0→3.1正規化、Segment Trie、型推論半束、パッチ生成 |
| [`docs/rules.md`](docs/rules.md) | 全 `RuleId` カタログ、既定重大度、発火条件、否定系テスト自動降格ルール、指紋計算式 |
| [`docs/report.schema.json`](docs/report.schema.json) | `specwatch` JSON 出力（`schema_version: "1"`）の形式 JSON Schema (Draft 2020-12) |
| [`docs/ci-integration.md`](docs/ci-integration.md) | 開発用 CI / Release (`cargo-dist`) / Audit および利用者向け GitHub Actions 例 |
| [`docs/roadmap.md`](docs/roadmap.md) | Week 1〜3（＋予備 Week 4）のタスク分解、Day 1 スパイク手順、各週 DoD、PBT 仕様 |

---

## クイックスタート（目標 UX）

> 注: 以下は MVP v0.1.0 完成時点の利用イメージです。

```bash
# 1. オフライン HAR 1.2 ファイルを OpenAPI 仕様書に対して検証
specwatch verify --spec openapi.yaml traffic.har

# 2. 透過リバースプロキシ経由で既存テストを実行し、ライブ検証 + カバレッジ + パッチ生成
specwatch proxy --spec openapi.yaml --upstream http://localhost:3000 \
  --listen 127.0.0.1:0 --export-env BASE_URL \
  --patch-out drift.diff -- pytest -q

# 3. HAR から仕様ドリフトの最小差分パッチを生成（CI チェックモード）
specwatch patch --spec openapi.yaml --check traffic.har
```

---

## ライセンス

Dual-licensed under either of:

- Apache License, Version 2.0 (`LICENSE-APACHE`, W1-01 で配置)
- MIT License (`LICENSE-MIT`, W1-01 で配置)

at your option.
