# システムアーキテクチャ・クレート構成 (`architecture.md`)

---

## 1. Cargo ワークスペース設計

`specwatch` は **2 クレート構成の Cargo ワークスペース** を採用します。

1. `crates/specwatch-core`: 同期・純粋ロジック専用ライブラリ（`tokio` / `hyper` / `flume` 非依存）。
2. `crates/specwatch`: CLI エントリポイント、端末描画（`miette` fancy）、非同期 HTTP/1.1 プロキシ。

### 1.1 ディレクトリ構成

```text
specwatch/
├── Cargo.toml                        # [workspace] + workspace.dependencies + profile
├── Cargo.lock                        # バイナリ再現性のためコミット必須
├── dist-workspace.toml               # cargo-dist 設定
├── deny.toml                         # cargo-deny（ライセンス/脆弱性/C依存禁止）
├── rust-toolchain.toml               # 開発用 stable 固定
├── README.md / AGENTS.md / NON_GOALS.md
├── CHANGELOG.md / LICENSE-MIT / LICENSE-APACHE
├── crates/
│   ├── specwatch-core/
│   │   ├── Cargo.toml
│   │   ├── benches/                  # criterion: router, validate, infer, gzip decode
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── pointer.rs            # RFC 6901 JsonPointer
│   │       ├── source/
│   │       │   ├── mod.rs            # SourceFile
│   │       │   ├── yaml.rs           # saphyr-parser イベント -> Value + SpanIndex
│   │       │   └── span.rs           # Span, NodeInfo, SpanIndex, LineIndex
│   │       ├── spec/
│   │       │   ├── mod.rs            # Spec (IRルート), load_spec()
│   │       │   ├── version.rs        # OasVersion
│   │       │   ├── resolve.rs        # 非スキーマ $ref 解決
│   │       │   ├── refs.rs           # スキーマ $ref の文書ルート基準への正規化 ($id / $anchor)
│   │       │   ├── normalize.rs      # 3.0 -> 2020-12 正規化, Request/Response ビュー
│   │       │   ├── model.rs          # Operation, Parameter, RequestBody, Responses, MediaRange
│   │       │   ├── media.rs          # MediaRange マッチング
│   │       │   └── error.rs          # SpecError (thiserror + miette::Diagnostic)
│   │       ├── schema/
│   │       │   ├── arena.rs          # SchemaArena / SchemaNode (循環許容グラフ)
│   │       │   ├── compile.rs        # ValidatorSet (jsonschema Registry, 事前コンパイル)
│   │       │   ├── locate.rs         # instance_pointer -> spec_pointer 逆引き
│   │       │   └── annotate.rs       # readOnly / writeOnly 検出ウォーカー
│   │       ├── router/
│   │       │   ├── template.rs       # PathTemplate / Segment
│   │       │   └── trie.rs           # Router (優先度付きセグメントTrie)
│   │       ├── traffic/
│   │       │   ├── exchange.rs       # Exchange, RequestRecord, ResponseRecord, CapturedBody
│   │       │   ├── har.rs            # HAR 1.2 serde モデル + Exchange 変換
│   │       │   ├── har_write.rs      # HAR 1.2 ストリーミング書き出し (伏字付き)
│   │       │   ├── decode.rs         # Content-Encoding 復号 (gzip/deflate)
│   │       │   └── params.rs         # query/path パラメータ展開・型変換
│   │       ├── check/
│   │       │   ├── engine.rs         # Engine::check(&Exchange) -> CheckOutcome
│   │       │   ├── request.rs / response.rs
│   │       │   ├── rules.rs          # RuleId::ALL と RuleMeta カタログ
│   │       │   └── finding.rs        # Finding, Severity, FindingLocation, FNV-1a Fingerprint
│   │       ├── coverage.rs           # Coverage (可換マージ)
│   │       ├── aggregate.rs          # Aggregate (absorb / merge / finish)
│   │       ├── infer/
│   │       │   ├── shape.rs          # Shape / ObjectShape (結び半束)
│   │       │   ├── observe.rs        # Exchange -> ShapeStore
│   │       │   └── drift.rs          # ShapeStore x SchemaArena -> DriftItem / PatchOp
│   │       ├── patch/
│   │       │   ├── ops.rs            # PatchOp (RFC 6902)
│   │       │   ├── emit.rs           # 最小 YAML ブロックエミッタ
│   │       │   ├── yaml_edit.rs      # SpanIndex ベーステキスト外科編集
│   │       │   └── diff.rs           # similar Unified Diff
│   │       └── report/
│   │           ├── mod.rs            # Reporter trait
│   │           ├── model.rs          # Report (schema_version: "1")
│   │           ├── json.rs / sarif.rs / markdown.rs
│   └── specwatch/
│       ├── Cargo.toml
│       ├── tests/                    # assert_cmd E2E テスト
│       └── src/
│           ├── main.rs               # エントリ, panic hook, ExitCode 変換
│           ├── cli.rs                # clap derive 定義
│           ├── exit.rs               # ExitStatus 優先順位
│           ├── term.rs               # 端末レンダラ (miette fancy + anstream)
│           ├── cmd/{verify,proxy,patch,coverage,explain,completions}.rs
│           └── proxy/
│               ├── server.rs         # TCP accept ループ + http1 serve_connection
│               ├── forward.rs        # URI書換, hop-by-hop除去, 502/504生成
│               ├── tee.rs            # TeeBody<B>
│               ├── budget.rs         # CaptureBudget (Semaphore, 1 permit = 1KiB)
│               ├── pipeline.rs       # assemble タスク, flume キュー, 検証ワーカースレッド
│               ├── shutdown.rs       # GracefulShutdown + TaskTracker + ドレイン
│               └── exec.rs           # `-- <cmd>` 子プロセス管理
├── tests/fixtures/                   # petstore-3.0.yaml, petstore-3.1.yaml, sarif-2.1.0.json 等
├── examples/
│   ├── drift-demo/                   # 意図的ドリフト付きデモ用上流サーバー
│   └── github-actions/specwatch.yml
├── bench/e2e.sh                      # oha による直結 vs プロキシ経由比較
├── demo/demo.tape                    # VHS 録画スクリプト
└── docs/
```

---

## 2. ルート `Cargo.toml` 確定版

```toml
[workspace]
members = ["crates/specwatch-core", "crates/specwatch", "examples/drift-demo"]
resolver = "3"  # MSRV-aware: lockfile picks versions compatible with `rust-version`

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "MIT OR Apache-2.0"
rust-version = "1.88"

[workspace.dependencies]
# --- core (同期・純粋・C依存ゼロ) ---
serde = { version = "1", features = ["derive"] }
serde_json = { version = "1", features = ["preserve_order"] }
saphyr-parser = "0.4.1"
jsonschema = { version = "0.64.0", default-features = false }
http = "1"
bytes = "1"
indexmap = "2"
thiserror = "2"
miette = "7.6.0"
form_urlencoded = "1"
percent-encoding = "2"
flate2 = { version = "1", default-features = false, features = ["rust_backend"] }
base64 = "0.23"
bitflags = "2"
similar = "3"
json-patch = "5.0.0"

# --- bin (CLI・非同期I/O) ---
clap = { version = "4.6.10", features = ["derive", "env", "wrap_help"] }
clap_complete = "4"
tokio = { version = "1", features = ["rt-multi-thread", "net", "signal", "macros", "process", "time", "sync", "io-util"] }
hyper = { version = "1.13.0", features = ["http1", "server", "client"] }
hyper-util = { version = "0.1.21", features = ["tokio", "server-graceful", "client-legacy", "http1"] }
http-body = "1"
http-body-util = "0.1"
pin-project-lite = "0.2"
tokio-util = { version = "0.7", features = ["rt"] }
flume = "0.12"
anstream = "1.0"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }

# --- dev ---
proptest = "1.11.0"
insta = { version = "1", features = ["json", "yaml"] }
assert_cmd = "2"
predicates = "3"
tempfile = "3"
# Dev-only exception to the zero-C-dependency rule: criterion -> alloca needs a C compiler.
criterion = "0.8.2"

[profile.release]
lto = "thin"
codegen-units = 1
strip = true
# 重要: panic = "unwind" を維持（検証ワーカーで catch_unwind するため abort 禁止）
```

### クレート `features` 指定上の必須ルール

- `specwatch-core/Cargo.toml`: `miette = { workspace = true }`（`fancy` フィーチャは有効化しない）。
- `specwatch/Cargo.toml`: `miette = { workspace = true, features = ["fancy"] }`。
- `jsonschema`: `default-features = false` を厳守する（Day 1 スパイク `W1-01s` で `0.64.0` における `default-features = false` 下のコンパイル可否と `Registry` API を最初に検証する）。

---

## 3. モジュール依存グラフ

```mermaid
graph LR
  pointer --> source
  source --> spec
  pointer --> spec
  spec --> schema
  spec --> router
  traffic
  schema --> check
  router --> check
  traffic --> check
  check --> coverage
  check --> aggregate
  coverage --> aggregate
  schema --> infer
  traffic --> infer
  infer --> aggregate
  infer --> patch
  source --> patch
  aggregate --> report
  patch --> report
  subgraph specwatch_bin
    cli --> cmd
    cmd --> proxy
    cmd --> term
  end
  cmd --> report
  proxy --> traffic
  proxy --> check
```

---

## 4. 主要 IR・データモデル定義 (`specwatch-core`)

### 4.1 仕様書ロード IR (`spec::model`)

```rust
pub struct Spec {
    pub version: OasVersion,
    pub source: SourceFile,              // path: PathBuf, text: Arc<str>, spans: SpanIndex
    pub base: Arc<serde_json::Value>,    // Draft 2020-12 正規化済み基幹文書
    pub base_paths: Vec<String>,         // servers[*].url パス部（重複排除済）
    pub operations: Vec<Operation>,      // OperationId(u32) で O(1) 参照
    pub router: Router,
    pub schemas: SchemaArena,
    pub validators: ValidatorSet,
    pub warnings: Vec<SpecWarning>,      // SW-SPEC-UNSUPPORTED 等
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OasVersion {
    V30 { patch: u8 },
    V31 { patch: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OperationId(pub u32);

pub struct Operation {
    pub id: OperationId,
    pub method: http::Method,
    pub template: PathTemplate,
    pub operation_id: Option<String>,
    pub pointer: JsonPointer,            // 例: "/paths/~1pets~1{petId}/get"
    pub parameters: Vec<Parameter>,      // PathItem + Operation 階層を (name, location) で統合（Operation 優先）
    pub request_body: Option<RequestBody>,
    pub responses: Responses,
    pub deprecated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StatusKey {
    Exact(u16),
    Range(u8),                           // 1..=5 ("1XX".."5XX")
    Default,
}
```

### 4.2 トラフィック正規化 (`traffic::exchange`)

```rust
pub struct Exchange {
    pub seq: u64,                        // 0-origin 連番（決定論的ソートキー）
    pub origin: ExchangeOrigin,
    pub request: RequestRecord,
    pub response: Option<ResponseRecord>,
}

pub enum ExchangeOrigin {
    Har { file: u16, entry: u32 },
    Proxy { conn: u64 },
}

pub enum CapturedBody {
    Empty,
    Complete(bytes::Bytes),
    Truncated { reason: TruncateReason, seen: u64 },
    Aborted,
}

pub enum TruncateReason {
    SizeLimit,
    BudgetExhausted,
}
```

### 4.3 検証エンジンと集計 (`check::engine`, `aggregate`)

```rust
pub struct Engine {
    spec: Arc<Spec>,
    opts: CheckOptions,
}

impl Engine {
    pub fn new(spec: Arc<Spec>, opts: CheckOptions) -> Self;
    /// 純粋関数: 副作用・I/O・グローバル状態変更なし
    pub fn check(&self, ex: &Exchange) -> CheckOutcome;
}

#[derive(Default)]
pub struct Aggregate {
    pub findings: Vec<Finding>,
    pub coverage: Coverage,
    pub shapes: ShapeStore,
    pub stats: Stats,
}

impl Aggregate {
    pub fn absorb(&mut self, outcome: CheckOutcome, infer: bool);
    /// ワーカー間の可換・結合的マージ
    pub fn merge(&mut self, other: Aggregate);
    /// seq 順ソート・指紋集約・Report 生成
    pub fn finish(self, spec: &Spec) -> Report;
}
```

---

## 5. 透過リバースプロキシ・パイプライン (`specwatch::proxy`)

```text
                    ┌──────────────── tokio マルチスレッドランタイム（I/O 専用） ────────────────┐
 client ──TCP──▶ accept loop ──▶ http1::serve_connection(svc) ──▶ handle(req)
                    │                     │                         │ ① RequestMeta 複製
                    │                     │                         │ ② req_body = TeeBody(Incoming, req_cap)
                    │                     │                         │ ③ client.request(rewritten) ──▶ upstream
                    │                     │                         │ ④ res_body = TeeBody(Incoming, res_cap)
 client ◀────────── stream frames ◀───────┘◀── Response(Either<TeeBody, Full>) ◀──┘
                    │                                               │ ⑤ tracker.spawn(assemble)
                    │                         assemble task: join(req_cap_rx, res_cap_rx)
                    │                         → flume::Sender::send_async(Exchange)   ← 待機は応答経路の外
                    └──────────────────────────────────────────┬───────────────────────────────────┘
                                                               ▼  bounded(queue_capacity)
                    ┌──────────── OS スレッド × N（CPU 処理専用。tokio ワーカーと分離） ───────────┐
                    │ worker_i: rx.recv() → catch_unwind(engine.check) → local Aggregate.absorb   │
                    │           → live printer (stderr) / HAR writer チャネル (SHOULD)            │
                    └──────────────────────────────── join 時に Aggregate::merge ──────────────────┘
```

### 5.1 転送・透過性契約（`proxy::forward`）

- **上流 URL 制約**: MVP では `http://` スキームのみ許可し、クエリ・フラグメント・非ルートパスを持つ `--upstream`（例: `http://localhost:3000/api`）は `exit 2` で拒否する（パスプレフィックスの曖昧性を排除。API 側のパスプレフィックスは `--base-path` / `servers` で扱う）。`https://` も `exit 2`。
- **hop-by-hop ヘッダ除去**: RFC 9110 §7.6.1 に従い `Connection`, `Keep-Alive`, `Proxy-Connection`, `TE`, `Trailer`, `Transfer-Encoding`, `Upgrade` および `Connection` が列挙するヘッダ名を双方向で除去する。
- **Host 書換**: 既定では上流の `authority`（例: `localhost:3000`）へ書き換える。`--preserve-host` 指定時はクライアントの `Host` を維持。
- **`X-Forwarded-*`**: 既定では付与しない。
- **Upgrade / WebSocket**: `501 Not Implemented` を返し、`SW-SPEC-UNSUPPORTED` (warning) を記録。
- **上流エラー**: 接続失敗 → `502 Bad Gateway`、タイムアウト（`--upstream-timeout` 既定 `60s`）→ `504 Gateway Timeout`。本文 `specwatch: upstream error: <detail>`、`Exchange.response = None`、`SW-PROXY-UPSTREAM-ERROR` (warning)。 ルーティングに先立って報告し、仕様カバレッジには加算しない。下流クライアントのボディ読み取りが失敗した場合は上流エラーと区別し、未完了の記録として計数する。
- **`TeeBody<B>` と `CaptureBudget`**:
  - `CaptureBudget` は `Semaphore`（1 permit = `1 KiB`、`bytes.div_ceil(1024)` で切り上げ確保）で総記録ボディメモリを制限する。
  - `try_acquire_many_owned` のみを使用し**絶対に `.await` しない**。
  - `TeeBody::drop` 時に未完了（`capture.is_some()`）なら、`this.inner.is_end_stream()` が `true` の場合は `CapState::Complete`、`false` の場合は `CapState::Aborted` とする。

### 5.2 グレースフルシャットダウン順序

トリガ: `SIGINT` / `SIGTERM`（Windows は `ctrl_c` + `ctrl_break`）/ ラップ子プロセス終了 / `--max-duration` 到達。

1. `TcpListener` を drop し accept を停止。
2. `hyper_util::server::graceful::GracefulShutdown::shutdown()` を `--drain-timeout`（既定 `10s`）で待機。超過時は強制切断。
3. `TaskTracker::close()` + `wait()`（`assemble` タスク完了待機、残余時間内）。
4. 全 `flume::Sender` を drop してキュー閉鎖。
5. 全検証 OS スレッドを `join()` し、`Aggregate::merge` で統合。
6. （`--har-out` 有効時）HAR ライタを閉鎖（`]}}` 書き込み）→ Report 生成 → `--report` / `--patch-out` 出力 → 終了コード決定。
7. シャットダウン中に **2 回目の Ctrl-C** が来た場合はレポートを出力せず即時 `exit 130`。
