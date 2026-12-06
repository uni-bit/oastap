# 機能要件・非機能要件仕様 (`requirements.md`)

本書は `specwatch` v0.1.0（MVP）の要件を定義します。すべての要件は優先度（`MUST` / `SHOULD` / `NON-GOAL` / `NEVER`）と検証可能な受入基準を持ちます。

---

## 1. 優先度定義

- **MUST**: v0.1.0 リリースに必須。1 つでも未完ならリリースを延期する。
- **SHOULD**: v0.1.0 で実装を目指すが、Week 3 のカットライン判断で v0.1.x / Week 4 へ延期可能。
- **NON-GOAL / NEVER**: [`../NON_GOALS.md`](../NON_GOALS.md) を参照。

---

## 2. 機能要件一覧

### 2.1 OpenAPI 仕様書ロード・正規化 (`REQ-SPEC`)

| ID | 区分 | 要件 | 受入基準・境界条件 |
| --- | --- | --- | --- |
| `REQ-SPEC-01` | MUST | OpenAPI `3.0.x` および `3.1.x` の単一ファイル（`.yaml` / `.yml` / `.json`）を読み込めること | `openapi` フィールドが `3.0.*` / `3.1.*` 以外（`2.0`、`3.2.0`、欠落）の場合は `SpecError::UnsupportedVersion` で exit 3 |
| `REQ-SPEC-02` | MUST | YAML 1.2 Core Schema 準拠および重複キー・エイリアス爆発防御を行うこと | `on`/`yes` は文字列扱い。`responses: {200: ...}` の整数キーを `"200"` へ変換。重複キーは `exit 3`。`max_bytes = 32MiB`, `max_alias_expansions = 10_000`, `max_depth = 128` 超過で `exit 3` |
| `REQ-SPEC-03` | MUST | バイト位置・行列番号・YAML スタイルを保持する `SpanIndex` を構築すること | UTF-8 マルチバイト文字を含む仕様書でも `miette` 抜粋と SARIF `region`（1-origin 行・列）が 1 文字もズレないこと |
| `REQ-SPEC-04` | MUST | ローカル `$ref`（`#/...`）を解決し、構造再帰を許容しつつ純粋エイリアス循環を検出すること | Parameter/Response 等は最大 32 段で解決し循環は `exit 3`。Schema 内 `$ref` の構造再帰（例: `Node.children -> Node`）は正常ロードし無限ループしない。`A -> B -> A` の純粋エイリアス循環は `exit 3` |
| `REQ-SPEC-05` | MUST | 外部 `$ref`（`#` 以外で開始）を `--external-refs` ポリシーで制御すること | `error`（既定）で `exit 3`、`skip` で該当スキーマを Any 扱いとし `SW-SPEC-UNSUPPORTED` (warning) を発行 |
| `REQ-SPEC-06` | MUST | OpenAPI 3.0 構文を JSON Schema Draft 2020-12 へ正規化すること | `nullable: true`、`exclusiveMaximum: true`、`3.0` の `$ref` 兄弟無視を変換。3.1 の `jsonSchemaDialect` が 2020-12 以外なら warning を出しつつ 2020-12 としてコンパイル |
| `REQ-SPEC-07` | MUST | Request 用と Response 用の 2 系統でスキーマを事前コンパイルすること | 起動時に全利用点をプリコンパイルし、コンパイル失敗は `exit 3`（`--lenient-spec` 時のみ warning 降格） |

### 2.2 ルーティング (`REQ-ROUTE`)

| ID | 区分 | 要件 | 受入基準・境界条件 |
| --- | --- | --- | --- |
| `REQ-ROUTE-01` | MUST | OpenAPI パス優先度規則に従うセグメント Trie ルーターを提供すること | `/pets/mine` が `/pets/{petId}` より常に優先されること。部分一致（`v{version}.json`）は固定文字数降順 > `{param}` |
| `REQ-ROUTE-02` | MUST | 同一形状の曖昧テンプレートをロード時に静的エラーとすること | `/pets/{id}` と `/pets/{petId}` の併存は両箇所の Span を伴い `exit 3` |
| `REQ-ROUTE-03` | MUST | `--base-path` および `servers[*].url` パス部からの最長一致プレフィックス除去を行うこと | `servers` 未記載時は `"/"` 扱い。パス照合は末尾スラッシュを厳密に区別する |
| `REQ-ROUTE-04` | MUST | パスパラメータのセグメント分割後パーセント復号を行うこと | `/items/a%2Fb` を `{id} = "a/b"` として 1 セグメントに解決すること |
| `REQ-ROUTE-05` | SHOULD | `HEAD` リクエストの `GET` フォールバック（`GET` 定義済みのとき `HEAD` 未定義でも `GET` に照合し `info` を出す） | `head_fallback` 時、レスポンスボディ検証をスキップすること |

### 2.3 契約検証エンジン (`REQ-CHECK`)

| ID | 区分 | 要件 | 受入基準・境界条件 |
| --- | --- | --- | --- |
| `REQ-CHECK-01` | MUST | パス・クエリ・ヘッダの必須チェックと型変換＋スキーマ検証を行うこと | `integer`/`number`/`boolean` の厳格パース（`"123"`, `"true"`/`"false"`）。配列クエリ（`form` + `explode`）の展開 |
| `REQ-CHECK-02` | MUST | リクエスト／レスポンスの `Content-Type`（`MediaRange` 特異性）および JSON ボディ（`application/json`, `*+json`）を検証すること | 未定義メディアタイプは `SW-REQ-CONTENT-TYPE` / `SW-RES-CONTENT-TYPE`。JSON 構文エラーは `*-BODY-UNPARSEABLE` |
| `REQ-CHECK-03` | MUST | `readOnly` / `writeOnly` の方向別検証を行うこと | リクエストで `readOnly` 送信 → `SW-REQ-READONLY-SENT` (warning)。レスポンスで `writeOnly` 返却 → `SW-RES-WRITEONLY-RETURNED` (warning)。どちらも省略は許容 |
| `REQ-CHECK-04` | MUST | ステータスコード解決（`Exact > Range(2XX) > Default`）と `required` レスポンスヘッダ検証を行うこと | 未定義ステータスは `SW-RES-STATUS-UNDOCUMENTED` (error) |
| `REQ-CHECK-05` | MUST | 否定系テスト（4xx 応答）時の `SW-REQ-*` 自動降格を行うこと | 応答が 4xx なら `SW-REQ-*` を `info` へ降格。不正リクエストに 2xx 応答なら降格せず `details.accepted_invalid_request = true` を付与 |
| `REQ-CHECK-06` | SHOULD | `discriminator` に基づく診断位置の改善 | `oneOf` + `discriminator.propertyName` 使用時、該当バリアント側の `spec_pointer` を指すこと |

### 2.4 トラフィック入力・プロキシ (`REQ-TRAFFIC`)

| ID | 区分 | 要件 | 受入基準・境界条件 |
| --- | --- | --- | --- |
| `REQ-TRAF-01` | MUST | HAR 1.2 ファイル（複数ファイル・`-` stdin・`--base-url` フィルタ）を読み込めること | `--max-har-size` 既定 `512MiB`。Playwright `_file` や `status: 0` で落ちず `SW-HAR-ENTRY-INCOMPLETE` を記録 |
| `REQ-TRAF-02` | MUST | HTTP/1.1 透過リバースプロキシ（`specwatch proxy`）を提供すること | 応答経路での待機・ロック・検証ゼロ。Content-Length / chunked 枠組みとボディが直結時とバイト一致 |
| `REQ-TRAF-03` | MUST | プロキシのメモリ予算・キュー上限・グレースフルシャットダウンを備えること | `--capture-budget`（256MiB）、`--max-pending`（65536）、`--drain-timeout`（10s）、2回目 Ctrl-C で即時 `exit 130` |
| `REQ-TRAF-04` | SHOULD | `proxy -- <CMD>` 実行ラップ、`:0` ポート自動選択＋`--ready-file`、環境変数注入 | 子プロセスが非 0 終了したら `exit 5` |
| `REQ-TRAF-05` | SHOULD | `--har-out` による HAR 1.2 書き出し（既定ヘッダ伏字 `[REDACTED]` 付き） | 対象ヘッダ: `authorization`, `cookie`, `set-cookie`, `proxy-authorization` |
| `REQ-TRAF-06` | SHOULD | プロキシ受信ボディの `gzip` / `deflate` 復号（`flate2` 純 Rust バックエンド） | 非対応符号化（`br`, `zstd` 等）は `SW-BODY-UNDECODABLE` (info) |

### 2.5 カバレッジ・推論・パッチ・レポート (`REQ-PATCH`, `REQ-REPORT`)

| ID | 区分 | 要件 | 受入基準・境界条件 |
| --- | --- | --- | --- |
| `REQ-COV-01` | MUST | オペレーションおよびステータスコード単位のカバレッジ集計と閾値判定 | `default` は分母から除外。未達時は `SW-COV-BELOW-THRESHOLD` (error) |
| `REQ-PATCH-01` | MUST | Join-Semilattice による型推論と RFC 6902 JSON Patch 生成 (`specwatch patch`) | サンプル入力順序を変えても出力 `PatchOp` 列がバイト単位で一致。Round-trip 後に違反 0 件 |
| `REQ-PATCH-02` | SHOULD | `SpanIndex` を用いた YAML 最小テキスト差分（Unified Diff）生成と `--write` 原子的更新 | コメントと `description` を保持。`via_alias` や `FlowMap` は `EditError::Unsupported` で JSON Patch へフォールバック |
| `REQ-REP-01` | MUST | `terminal` / `json` / `sarif` / `markdown` の 4 形式出力と `--report FMT=PATH` 同時出力 | stdout はレポート専用、stderr はログ・ライブ表示専用。JSON は `report.schema.json` 準拠、SARIF は公式 2.1.0 Schema 検証通過 |
| `REQ-REP-02` | SHOULD | `specwatch explain <RULE_ID>` によるルール解説表示 | `RuleId::ALL` と整合すること |

---

## 3. 非機能要件・品質基準

- **性能目標**: ループバック HTTP/1.1 keep-alive 10,000 req/s 負荷時（gnu ターゲット計測）、プロキシ経由の追加 P99 レイテンシ `< 1 ms`。500 オペレーション規模の OpenAPI 仕様書コンパイル時間 `< 2 s`。
- **テスト網羅**:
  - `proptest`（10,000 ケース手動検証 / CI 256 ケース）でルーター優先度・束法則・順序非依存性・パッチ Round-trip 不変条件を検証。
  - `insta` スナップショットで 4 形式レポート・`miette` 診断・`SpanIndex` を検証。
  - `assert_cmd` で全終了コード（`0, 1, 2, 3, 4, 5`）の E2E テストを実施。
- **配布**: Linux (`x86_64` / `aarch64` musl 静的リンク)、macOS (`aarch64` / `x86_64`)、Windows (`x86_64` MSVC) の単一バイナリリリース。
