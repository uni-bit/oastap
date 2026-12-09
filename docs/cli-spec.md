# CLI 仕様・終了コード・出力フォーマット (`cli-spec.md`)

---

## 1. コマンド体系

```text
specwatch <COMMAND> [OPTIONS]

COMMANDS:
  verify       HAR 1.2 ファイルを OpenAPI 仕様書に照合し契約違反・カバレッジを報告
  proxy        透過 HTTP/1.1 リバースプロキシとしてライブ通信を検証
  patch        HAR 1.2 から仕様ドリフトを推論し RFC 6902 JSON Patch / YAML Diff を生成
  coverage     HAR 1.2 から仕様カバレッジのみを集計（verify のプリセット）
  explain      ルール ID の解説を表示                                      [SHOULD]
  completions  シェル補完スクリプト（bash/zsh/fish/powershell）を stdout へ出力
```

**ストリーム規約**:
- `stdout`: 指定された `--format` のレポート、または `patch` のパッチ本体、`completions` のスクリプトのみを出力する。`-f json | jq` が常に安全に動作しなければならない。
- `stderr`: ログ（`tracing`）、進捗、プロキシ `--live` 出力、`--write` や縮退時の警告メッセージ。

---

## 2. 値パーサの厳密仕様（隠れ前提の排除）

### 2.1 サイズパーサ（`--max-body-size`, `--max-har-size`, `--capture-budget`）
- 大文字・小文字を区別しない。前後の空白はトリム。
- 数値（正の整数 `u64`）＋単位（任意。省略時はバイト）。
  - `b`: `× 1`
  - `k`, `kb`: `× 1_000` / `kib`: `× 1_024`
  - `m`, `mb`: `× 1_000_000` / `mib`: `× 1_048_576`
  - `g`, `gb`: `× 1_000_000_000` / `gib`: `× 1_073_741_824`
- オーバーフロー・負数・未知の単位は `clap` バリデーションエラー（`exit 2`）。

### 2.2 時間パーサ（`--upstream-timeout`, `--drain-timeout`, `--max-duration`）
- 数値（正の整数 `u64`、0 不可）＋単位（必須）: `ms`, `s`, `m`, `h`。
- 0 や未知単位・オーバーフローは `exit 2`。

---

## 3. 共通オプション（`CommonArgs`）

`verify`, `proxy`, `patch`, `coverage` で共通して受け付ける引数群。

| フラグ | 環境変数 | 既定値 | 説明 |
| --- | --- | --- | --- |
| `-s, --spec <PATH>` | `SPECWATCH_SPEC` | （必須） | OpenAPI 仕様書パス（`.yaml` / `.yml` / `.json`） |
| `--base-path <PATH>` | `SPECWATCH_BASE_PATH` | `servers[*].url` から自動導出 | ルーティング前に除去する接頭辞。指定時は `servers` 由来を上書き |
| `-f, --format <FMT>` | — | `terminal` | stdout 形式: `terminal` / `json` / `sarif` / `markdown` |
| `--report <FMT>=<PATH>` | — | — | 追加ファイル出力（複数指定可）。例: `--report sarif=out.sarif` |
| `--fail-on <LEVEL>` | `SPECWATCH_FAIL_ON` | コマンド別（注1） | 失敗判定しきい値: `error` / `warning` / `info` / `never` |
| `--min-coverage <PCT>` | — | なし | オペレーションカバレッジ下限（`0.0..=100.0`）。未達で `SW-COV-BELOW-THRESHOLD` |
| `--min-response-coverage <PCT>` | — | なし | レスポンスステータスカバレッジ下限（`0.0..=100.0`） |
| `--ignore-rule <RULE>` | — | — | 複数指定可。完全一致または末尾 `*` の接頭辞一致（例: `SW-RES-*`） |
| `--skip-path <PREFIX>` | — | — | 検証・カバレッジ対象外とするパス接頭辞（複数可、例: `/health`）。`skipped` 計数へ加算 |
| `--validate-formats` | — | `false` | JSON Schema `format` をアサーションとして検証 |
| `--max-body-size <SIZE>` | — | `1MiB` | 1 メッセージあたりのボディ記録上限 |
| `--max-errors-per-body <N>` | — | `20` | 1 ボディあたりのスキーマ検証エラー最大件数（`1..=1000`） |
| `--external-refs <POLICY>` | — | `error` | 外部 `$ref` ポリシー: `error`（exit 3）/ `skip`（Any 扱い＋warning） |
| `--lenient-spec` | — | `false` | スキーマコンパイル失敗を exit 3 にせず warning 降格し該当利用点をスキップ |
| `--color <WHEN>` | `NO_COLOR` | `auto` | `auto` / `always` / `never`（`NO_COLOR` 非空時は `never`） |
| `-q, --quiet` / `-v...` | `SPECWATCH_LOG` | — | ログ詳細度（`-q` で警告抑制、`-v` で全 Finding 展開＋info ログ） |

出力ファイル（`--report`、`--har-out`、`--ready-file`、`--patch-out`）が仕様書・入力 HAR・他の出力と重複する場合は、書き込み前に `exit 2`。シンボリックリンクやハードリンクによる別名も、同じファイルを指していれば拒否する。

> **注1 (`--fail-on` 既定値)**: `verify` と `proxy` は `error`、`coverage` は `never`、`patch` は `--fail-on` を受け付けない（`patch` は `--check` 指定時のみドリフト有無で exit 1 / 0）。

---

## 4. 各サブコマンド詳細

### 4.1 `specwatch verify`

```text
specwatch verify --spec <SPEC> [COMMON_ARGS] [OPTIONS] <HAR>...
```

- `<HAR>...`: 1 個以上の HAR 1.2 ファイル。`-` は標準入力（1 回のみ指定可）。
- `--base-url <URL>`: 対象エントリの URL 接頭辞フィルタ（複数指定可、OR 一致）。例: `--base-url http://localhost:3000`。一致しないエントリは `exchanges_skipped` として計数。
- `--require-complete`: CI 用。全入力を通してフィルタ適用後の検証対象が 0 件、または選択したエントリのキャプチャ欠落・本文切り捨て・復号失敗などで検証が不完全なら、`--fail-on never` や `--ignore-rule` にかかわらずレポートは `fail`、終了コードは 1。対象が残っていれば意図的な除外は失敗扱いにしない。既定では 0 件でも従来の終了コードを維持し、標準エラーに警告を出す（`--quiet` で抑制）。
- `--include-preflight`: `OPTIONS` かつ `Access-Control-Request-Method` ヘッダを持つ CORS プリフライトを検証対象に含める（既定は除外し `exchanges_skipped` へ計数）。
- `--max-har-size <SIZE>`: 既定 `512MiB`。超過時は `exit 4`。

### 4.2 `specwatch proxy`

```text
specwatch proxy --spec <SPEC> --upstream <URL> [COMMON_ARGS] [OPTIONS] [-- <CMD> [ARGS]...]
```

- `--upstream <URL>`: 必須。`http://host[:port]` のみ（`https://`・パス/クエリ付きは `exit 2`）。
- `--listen <ADDR>`: 既定 `127.0.0.1:8787`。`127.0.0.1:0` 指定時は OS 割り当てポートを使用。
- `--ready-file <PATH>`: バインド完了直後に実待受 URL（例: `http://127.0.0.1:54321`、末尾改行なし）を原子的書込（一時ファイル→rename）で書き出す。
- `--preserve-host`: `Host` ヘッダを上流 authority へ書き換えず維持する。
- `--upstream-timeout <DUR>`: 既定 `60s`。
- `--workers <N>`: 既定 `min(available_parallelism, 4)`。
- `--queue-capacity <N>`: 既定 `1024`。
- `--capture-budget <SIZE>`: 既定 `256MiB`。
- `--max-pending <N>`: 既定 `65536`。
- `--drain-timeout <DUR>`: 既定 `10s`。
- `--max-duration <DUR>`: 指定時間経過後に自動シャットダウン。
- `--live <MODE>`: `violations`（既定: error/warning のみ stderr へ逐次出力）/ `all` / `off`。
- `--har-out <PATH>`: [SHOULD] 観測通信を HAR 1.2 として保存。
- `--redact-header <NAME>`: 既定 `authorization`, `cookie`, `set-cookie`, `proxy-authorization`（大小文字不問、複数指定で追加）。
- `--no-default-redactions`: 既定の伏字ヘッダリストを空にする。
- `--patch-out <PATH>`: 停止時に推論パッチを書き出す。
- `--patch-format <FMT>`: `proxy --patch-out` 時の形式（`diff` / `json-patch`）。省略時は拡張子が `.json` なら `json-patch`、それ以外は `diff`（YAML外科編集不可時は `json-patch` へフォールバック）。
- `--export-env <NAME>`: `-- <CMD>` 実行時にプロキシ実 URL を設定する環境変数名（複数可、既定 `SPECWATCH_PROXY_URL`）。
- `-- <CMD>` の子プロセスは、`specwatch` の標準入力がパイプやリダイレクトならそれを継承し、端末なら空入力（null）で起動する。子の標準出力は `specwatch` の標準エラーへ送る（標準出力はレポート専用）。子は Unix では独立したプロセスグループ、Windows では Job Object に入れ、`specwatch` 側から停止するときは孫プロセスごと終了させる。

### 4.3 `specwatch patch`

```text
specwatch patch --spec <SPEC> [OPTIONS] <HAR>...
```

- `--patch-format <FMT>`: `diff`（既定）/ `json-patch` / `patched`。YAML 外科編集不可時は `json-patch` へフォールバックし stderr に警告。JSON 仕様書に `diff` 指定時は `similar` Unified JSON Diff を生成。
- `--write`: 仕様書へ直接適用（同一ディレクトリに一時ファイル作成 → `fs::rename` による原子的置換）。`--check` とは排他（同時指定は `exit 2`）。
- `--check`: 適用可能なドリフト（`ops` が非空）が 1 件以上あれば `exit 1`、0 件なら `exit 0`。ファイルは書き換えない。
- `--only <KINDS>`: カンマ区切りで生成対象を限定（`property`, `nullable`, `type`, `required`, `status`）。
- `--nullable-style <STYLE>`: `auto`（既定: 3.0→`nullable: true`, 3.1→`type: [..., "null"]`）/ `type-array` / `nullable`。
- `--min-samples <N>`: 提案に必要な最小サンプル数（既定 `1`）。
- `--max-new-properties <N>`: 1 オブジェクトあたりの追加プロパティ上限（既定 `50`、超過時は辞書型とみなし `SkipReason::DictionaryLike` でスキップ）。
- `--infer-required`: 新規オブジェクト追加時に全サンプル共通キーから `required` を生成（既定 `false`）。
- `--base-url`, `--include-preflight`, `--max-har-size`: `verify` と同仕様。

### 4.4 `specwatch coverage`

- `verify` と同一入力を受理し、`--fail-on` 既定値を `never`、出力をカバレッジ中心にするプリセット。
- `--show-uncovered`: 未通過オペレーション一覧を表示（terminal/markdown で出力）。

---

## 5. 終了コード一覧と優先順位

| コード | Variant | 発生条件 |
| :---: | --- | --- |
| `0` | `Ok` | 正常終了（閾値超過 Finding なし / `--check` ドリフトなし / カバレッジ閾値達成） |
| `1` | `Failed` | `--fail-on` 以上の Finding あり / `--require-complete` 条件未達 / `patch --check` でドリフトあり / `--min-coverage`・`--min-response-coverage` 未達 |
| `2` | `Usage` | CLI 引数構文エラー、`https://` やパス付き `--upstream`、`--write` と `--check` の同時指定 |
| `3` | `Spec` | 仕様書ファイル読込失敗、YAML/JSON 構文エラー、重複キー、未対応バージョン、未解決/外部 `$ref`、純粋エイリアス循環、曖昧パス、スキーマコンパイル失敗 |
| `4` | `Input` | HAR ファイル読込・構文エラー、`--max-har-size` 超過、プロキシ待受 bind 失敗、出力ファイル書込失敗 |
| `5` | `ChildFailed` | `proxy -- <CMD>` の子プロセスが非 0 で終了（`input.child_exit_code` に実コードを格納） |
| `130` | — | シャットダウン中の 2 回目 Ctrl-C による強制中断（レポート未出力） |
| `101` | — | 予期しないパニック（panic hook で issue 報告先を stderr 出力） |

**優先順位**: `2 > 3 > 4 > 5 > 1 > 0`
（5 と 1 が同時に成立した場合は `5` を返し、レポート本文には両方記録する）。

---

## 6. 出力フォーマット仕様（4 形式）

### 6.1 Terminal (`--format terminal`)
- 同一 `fingerprint` の Finding は 1 ブロックに集約し、`×N (first: #seq)` 形式で表示（`-v` で全件展開）。
- `miette::NamedSource` + `SpanIndex` により、YAML/JSON 仕様書の該当行・列をハイライト抜粋表示。
- 末尾に `Coverage` 行と `Result PASS|FAIL` サマリ行を出力。

### 6.2 JSON (`--format json`)
- 形式スキーマは [`report.schema.json`](report.schema.json) で厳密定義（`schema_version: "1"`）。
- `findings[].exchanges` は決定論的に `seq` 昇順の先頭 **最大 20 件** を保持し、総数は `occurrences` に記録。

### 6.3 SARIF 2.1.0 (`--format sarif`)
- `runs[0].tool.driver.rules` は `RuleId::ALL` から全件生成（`id`, `shortDescription`, `fullDescription`, `defaultConfiguration.level`, `helpUri`）。
- `results[].level`: `error`→`error`, `warning`→`warning`, `info`→`note`。
- `results[].locations[0].physicalLocation`: `artifactLocation.uriBaseId = "%SRCROOT%"`、`region` は 1-origin `startLine` / `startColumn`（`spec_pointer` が解決不能なら所属 `Operation` の位置へ縮退）。
- `results[].partialFingerprints`: `{ "specwatch/v1": "<16桁hex>" }`。
- `exit 3` 時も `--report sarif=...` が指定されていれば `invocations[0].executionSuccessful = false` かつ `toolExecutionNotifications` に仕様エラーを記録してファイルを生成する（GitHub `upload-sarif` がファイル不在で失敗するのを防ぐ）。

### 6.4 Markdown (`--format markdown`)
- `$GITHUB_STEP_SUMMARY` や PR コメント向けに、サマリ表＋`<details>` 折りたたみ＋未カバーオペレーション一覧を出力。1 セクションあたり最大件数超過時は省略件数を明記。
