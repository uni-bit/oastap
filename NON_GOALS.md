# Non-Goals（非目標定義）

`specwatch` を個人開発で高品質に保ち、不要な仕様膨張と保守負荷を防ぐため、**意図的に実装しない領域**を以下に明文化します。

---

## 1. v0.1.0（MVP）の非目標（v0.2 以降で再検討）

MVP では以下を実装しません。これらを含む OpenAPI 仕様書・トラフィックが渡された場合、**サイレントに無視せず、明示的なエラー（exit 3/2）または `SW-SPEC-UNSUPPORTED` / `SW-HAR-ENTRY-INCOMPLETE` 等の Finding を出力します**（原則 P5）。

| カテゴリ | 非目標項目 | MVP での挙動 |
| --- | --- | --- |
| **参照解決** | 外部ファイル `$ref`（`./common.yaml#/...`）、HTTP/HTTPS URL `$ref` | 既定 `--external-refs error` で exit 3。`--external-refs skip` 指定時は該当スキーマを Any 扱いとし `SW-SPEC-UNSUPPORTED` (warning) を出力 |
| **ボディ形式** | `multipart/form-data`, `application/x-www-form-urlencoded`, XML, Protobuf, バイナリのボディ検証 | JSON（`application/json` および `+json` 接尾辞）のみ検証。対象外メディアタイプはボディスキーマ検証を行わず `SW-SPEC-UNSUPPORTED` (info) を出力 |
| **TLS / HTTP2 / 特殊メソッド** | 上流 `https://` 接続（TLS クライアント）、HTTPS MITM プロキシ（CA 自動生成）、HTTP/2 / h2c、WebSocket / Upgrade、`CONNECT` トンネリング | `--upstream https://...` は exit 2 で拒否。Upgrade および `CONNECT` リクエストには `501 Not Implemented` を返し warning を出力 |
| **HTTP 細部制約** | HTTP `Trailer` ヘッダの中継・検証、HTTP 1xx 中間応答の個別検証、`304 Not Modified` の条件付きボディ省略特例 | `Trailer` は RFC 9110 §7.6.1 に従い hop-by-hop として除去。1xx / 304 等の特殊応答は通常ステータス照合に従う |
| **パラメータ様式** | `deepObject`, `matrix`, `label`, `spaceDelimited`, `pipeDelimited` スタイル、1 セグメント内複数パラメータ（`/files/{name}.{ext}`）、Cookie 値スキーマ検証 | 検出時は該当パラメータの検証をスキップし `SW-SPEC-UNSUPPORTED` (info) を出力 |
| **OpenAPI 拡張機能** | `callbacks`, `webhooks`, `securitySchemes` の認証検証、OpenAPI 3.2+ | `3.2+` や `2.0 (Swagger)` は exit 3 (`UnsupportedVersion`)。`callbacks`/`webhooks`/`security` は検証対象外 |
| **カバレッジ詳細** | フィールド（プロパティ）単位の仕様カバレッジ | MVP はオペレーション単位およびステータスコード単位のみ |
| **パッチ推論高度化** | リクエスト側ドリフトのパッチ生成、未知パスのテンプレート推論（`/pets/123` → `/pets/{id}`）、`format` 推論（`uuid`/`date-time` 等）、`$ref` を `anyOf` で包む nullable 化、合成スキーマ（`allOf`/`oneOf`/`anyOf`）内部へのパッチ生成 | レスポンスボディおよび未記載ステータスコードの推論のみ対象。スキップした箇所は `skipped` 理由付きでレポートに記録 |
| **設定・配布** | 設定ファイル（`specwatch.toml`）、重大度カスタマイズ、Homebrew tap | CLI フラグと環境変数で完結させる |

---

## 2. NEVER（恒久的な非目標）

製品方針として、`specwatch` のスコープ外と恒久的に定義する機能です。専用ツールとの役割分担を維持します。

| 非目標 | 理由・代替ツール |
| --- | --- |
| **モックサーバー機能** | `mockforge` 等と機能肥大化競争を行わない。`specwatch` は「検証・カバレッジ・仕様パッチ」に一点集中する |
| **リクエスト生成 / ファジング** | テストの実行主体は既存の `pytest`, `playwright`, `vitest`, `curl` 等に委ねる |
| **仕様書ファイル同士の破壊的変更比較** | `oasdiff` 等の既存 OSS が成熟しているため再実装しない |
| **Web 管理 UI / ダッシュボード** | 単一 CLI バイナリ + 標準出力（Terminal / JSON / SARIF / Markdown）で完結させる |
| **テレメトリ送信 / 常駐デーモン化** | ネットワーク送信ゼロ・ステートレス CLI 実行を貫く |
| **プラグイン機構（Wasm / Lua 等）** | メンテナンスと ABI 互換の負荷を負わない |
