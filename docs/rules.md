# ルールカタログおよび診断仕様 (`rules.md`)

`specwatch` のすべての実行時 Finding（`check::rules::RuleId`）を網羅します。`RuleId::ALL` は本ドキュメントと 1 対 1 で一致しなければなりません。

---

## 1. `RuleId` 全一覧（24 ルール）

| # | `RuleId` Variant | Code (`meta().code`) | 既定重大度 | `location.part` | 発火条件 |
| :-: | --- | --- | --- | --- | --- |
| 1 | `RouteUndocumentedPath` | `SW-ROUTE-UNDOCUMENTED-PATH` | `error` | `route` | `--skip-path` 対象外かつルーターに一致するパスが存在しない（末尾スラッシュ違いの候補があれば `details.hint` に付与） |
| 2 | `RouteUndocumentedMethod` | `SW-ROUTE-UNDOCUMENTED-METHOD` | `error` | `route` | パスは一致したが HTTP メソッドが未定義（`HEAD`→`GET` フォールバック対象外の場合） |
| 3 | `RouteHeadFallback` | `SW-ROUTE-HEAD-FALLBACK` | `info` | `route` | `HEAD` が未定義で `GET` にフォールバック照合し、レスポンスボディ検証をスキップした |
| 4 | `ReqParamMissing` | `SW-REQ-PARAM-MISSING` | `error` | `request.path` / `request.query` / `request.header.<name>` | `required: true` のパラメータがリクエストに存在しない |
| 5 | `ReqParamInvalid` | `SW-REQ-PARAM-INVALID` | `error` | `request.path` / `request.query` / `request.header.<name>` | パラメータ値の型変換（integer/number/boolean）または JSON Schema 検証に失敗 |
| 6 | `ReqContentType` | `SW-REQ-CONTENT-TYPE` | `error` | `request.body` | `requestBody` が定義されているのにリクエスト `Content-Type` が未定義、または許可メディアタイプに一致しない |
| 7 | `ReqBodyMissing` | `SW-REQ-BODY-MISSING` | `error` | `request.body` | `requestBody.required == true` かつボディが `Empty` |
| 8 | `ReqBodyUnparseable` | `SW-REQ-BODY-UNPARSEABLE` | `error` | `request.body` | JSON メディアタイプであるにもかかわらず JSON パースに失敗 |
| 9 | `ReqBodySchema` | `SW-REQ-BODY-SCHEMA` | `error` | `request.body` | リクエスト JSON ボディが Draft 2020-12 Request ビューのスキーマ検証に失敗 |
| 10 | `ReqReadonlySent` | `SW-REQ-READONLY-SENT` | `warning` | `request.body` | `readOnly: true` 属性を持つプロパティがリクエストボディに含まれて送信された |
| 11 | `ResStatusUndocumented` | `SW-RES-STATUS-UNDOCUMENTED` | `error` | `response.status` | レスポンスのステータスコードが `Exact` / `Range` / `default` のいずれにも一致しない |
| 12 | `ResContentType` | `SW-RES-CONTENT-TYPE` | `error` | `response.body` | 該当レスポンス定義の `content` に一致する `Content-Type` が無い（`content` が空でない場合） |
| 13 | `ResBodyUnparseable` | `SW-RES-BODY-UNPARSEABLE` | `error` | `response.body` | JSON メディアタイプであるにもかかわらずレスポンス JSON パースに失敗 |
| 14 | `ResBodySchema` | `SW-RES-BODY-SCHEMA` | `error` | `response.body` | レスポンス JSON ボディが Draft 2020-12 Response ビューのスキーマ検証に失敗 |
| 15 | `ResWriteonlyReturned` | `SW-RES-WRITEONLY-RETURNED` | `warning` | `response.body` | `writeOnly: true` 属性を持つプロパティ（例: `password`）がレスポンスボディで返却された |
| 16 | `ResHeaderMissing` | `SW-RES-HEADER-MISSING` | `warning` | `response.header.<name>` | `responses[status].headers` で `required: true` のレスポンスヘッダが欠落 |
| 17 | `BodyTruncated` | `SW-BODY-TRUNCATED` | `info` | `request.body` / `response.body` | `--max-body-size` または `--capture-budget` 超過、あるいは途中切断（`Aborted`）によりボディ検証をスキップした |
| 18 | `BodyUndecodable` | `SW-BODY-UNDECODABLE` | `info` | `request.body` / `response.body` | 非対応の `Content-Encoding`（`br`, `zstd` 等）または `gzip`/`deflate` 展開失敗・上限超過 |
| 19 | `HarEntryIncomplete` | `SW-HAR-ENTRY-INCOMPLETE` | `info` | `response.status` / `response.body` | HAR エントリの `status == 0`、レスポンス本文欠落、または Playwright `_file` 参照（`recordHar: { content: 'embed' }` を案内） |
| 20 | `SpecUnsupported` | `SW-SPEC-UNSUPPORTED` | `info` (※注) | `route` / `request.*` / `response.*` | 非対応パラメータスタイル（`deepObject` 等）、非 JSON ボディ、Upgrade 501、非 2020-12 `jsonSchemaDialect` 等（※`--external-refs skip` および非 2020-12 dialect は `warning`） |
| 21 | `ProxyUpstreamError` | `SW-PROXY-UPSTREAM-ERROR` | `warning` | `response.status` | 上流接続失敗（502）または `--upstream-timeout` 超過（504） |
| 22 | `ProxyDropped` | `SW-PROXY-DROPPED` | `warning` | `route` | `--max-pending` 超過等で破棄された Exchange がある場合にサマリとして 1 件出力（`details.dropped_count` 付与） |
| 23 | `CovBelowThreshold` | `SW-COV-BELOW-THRESHOLD` | `error` | `route` | `--min-coverage` または `--min-response-coverage` 下限未達（`aggregate.finish` で生成） |
| 24 | `Internal` | `SW-INTERNAL` | `error` | `route` | ワーカー内で `catch_unwind` により捕捉された予期しないパニック |

> 起動時エラー（`exit 3`）として扱われる仕様書エラー（`SW-SPEC-SCHEMA-COMPILE`, `SW-SPEC-REF-CYCLE`, `SW-SPEC-ROUTE-AMBIGUOUS` 等）は `SpecError` カタログに属します。`--lenient-spec` 指定時のみ `SW-SPEC-SCHEMA-COMPILE` が `SpecWarning`（レポート上 `SW-SPEC-UNSUPPORTED` 相当の `warning`）へ降格されます。

---

## 2. 否定系テスト（Negative Test）自動降格ルール

統合テストがバリデーション確認のために意図的に不正なリクエストを送り、サーバーが `4xx`（`400..=499`）を返却する正常な異常系テストを誤検知しないためのルール（`CheckOptions::downgrade_negative_tests = true` 既定）：

1. 対象ルール: `SW-REQ-PARAM-MISSING`, `SW-REQ-PARAM-INVALID`, `SW-REQ-CONTENT-TYPE`, `SW-REQ-BODY-MISSING`, `SW-REQ-BODY-UNPARSEABLE`, `SW-REQ-BODY-SCHEMA`, `SW-REQ-READONLY-SENT`（`SW-REQ-*` 全般）。
2. 条件 A（**`response.status` が `400..=499`**）:
   - 当該 Exchange から発生した上記 `SW-REQ-*` Finding の重大度を **`Severity::Info`** へ降格し、`details.downgraded_reason = "4xx_response"` を付与する。
3. 条件 B（**`response.status` が `200..=299`** かつ `SW-REQ-*` の `Error` が 1 件以上発生）:
   - 降格は行わず、`details.accepted_invalid_request = true` を付与する（サーバー側が不正入力を受け入れてしまったドリフト兆候として強調）。

---

## 3. `FindingLocation.part` シリアライズ文字列規約

JSON レポート (`docs/report.schema.json`) および SARIF 出力では、`MessagePart` を以下の固定文字列としてシリアライズする：

- `Route` → `"route"`
- `RequestPath` → `"request.path"`
- `RequestQuery` → `"request.query"`
- `RequestHeader(name)` → `format!("request.header.{name}")`（`name` は小文字化）
- `RequestBody` → `"request.body"`
- `ResponseStatus` → `"response.status"`
- `ResponseHeader(name)` → `format!("response.header.{name}")`（`name` は小文字化）
- `ResponseBody` → `"response.body"`
