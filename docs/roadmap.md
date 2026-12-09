# 開発ロードマップ・Day 1 スパイク・テスト仕様 (`roadmap.md`)

個人開発 **3 週間（約 80〜90 時間）＋ 予備 Week 4** で `v0.1.0` を公開するためのタスク分解と完了条件（DoD）です。

---

## 1. クリティカルパス

```text
W1-01 (骨格+CI+dist空打ち) & W1-01s (Day 1 スパイク)
  └─▶ W1-02 (pointer + YAML/SpanIndex)
        └─▶ W1-03 (version + resolve + normalize + model)
              ├─▶ W1-04 (Router + PBT)
              └─▶ W1-05 (SchemaArena + ValidatorSet + locate)
                    ├─▶ W1-06 (HAR + Engine v1 + verify CLI)
                    │     ├─▶ W2-01..03 (Proxy + TeeBody + Budget + Shutdown)
                    │     └─▶ W2-05 (JSON/SARIF/MD Reporter + coverage CLI)
                    └─▶ W2-04 (方向別ビュー + annotate + Coverage + 否定系降格)
                          └─▶ W3-01 (Shape 結び半束 + PBT)
                                └─▶ W3-02 (drift + JSON Patch + patch CLI)
                                      ├─▶ W3-03 (YAML 外科編集 + diff) [SHOULD]
                                      └─▶ W3-05 (v0.1.0 リリース)
```

---

## 2. Week 1：基盤とオフライン検証 (`verify`)

| ID | タスク | 依存 | 見積 | 完了成果物 |
| --- | --- | --- | :-: | --- |
| `W1-01` | ワークスペース骨格、ライセンス、`ci.yml`、`deny.toml`、**`dist init` と `v0.0.1-alpha.1` 空打ちリリース** | — | 4h | 3 OS CI 緑・配布経路開通 |
| `W1-01s` | **Day 1 スパイク（必須）**: ① `saphyr-parser 0.3.4` の `Marker::index()` が文字数かバイト数か実測確認 ② `jsonschema 0.64.0` (`default-features = false`) の `Registry`/`Resource` API 確定 ③ 大規模 500 ops OpenAPI のコンパイル時間実測（目標 `< 2s`） ④ `ValidationError` の出力項目確認 | — | 4h | `docs/adr/0001-crate-spike.md` |
| `W1-02` | `pointer.rs`, `source::yaml` (Core Schema, 重複キー, エイリアス上限, `<<`), `SpanIndex`, `LineIndex` | `W1-01s` | 7h | 単体テスト + `insta` Span スナップショット |
| `W1-03` | `version`, `resolve` (構造 `$ref`), `normalize` (3.0→2020-12), `model`, `SpecError` 収集表示 | `W1-02` | 8h | petstore 3.0/3.1・循環 `$ref` フィクスチャ読込 |
| `W1-04` | `router` (`PathTemplate`, `Router` Trie, 曖昧性検出, `base_path`, `HEAD` フォールバック) + `proptest` | `W1-03` | 5h | ルーター PBT・単体テスト |
| `W1-05` | `SchemaArena` (予約先行 intern, ワークリスト, 純粋エイリアス循環検出), `ValidatorSet`, `locate` | `W1-03` | 6h | 循環スキーマ検証テスト |
| `W1-06` | HAR 1.2 モデル/変換, `Engine v1`, `Finding`/`RuleId`, Terminal/JSON 出力 v1, `ExitStatus`, `verify` CLI | `W1-04`, `W1-05` | 8h | `assert_cmd` E2E（exit 0/1/3/4） |

### Week 1 DoD（完了条件）
- `specwatch verify --spec tests/fixtures/petstore-3.1.yaml tests/fixtures/drift.har` が違反を JSON Pointer 付きで検出し `exit 1`（正常 HAR は `exit 0`）。
- 3.0 と 3.1 の同一意味仕様で同一結果となる。
- 構文エラー・未解決 `$ref`・曖昧パスで `miette` 行列抜粋を出して `exit 3`。
- 循環 `$ref`（構造再帰）が正常ロードされ無限ループせず停止する。
- **カットライン**: クエリ配列展開と `HEAD` フォールバックは Week 2 初日繰越可。`SpanIndex` は **繰越不可**。

---

## 3. Week 2：透過プロキシ・方向別検証・カバレッジ・レポート

| ID | タスク | 依存 | 見積 | 完了成果物 |
| --- | --- | --- | :-: | --- |
| `W2-01` | `proxy::server` / `forward` (http1, legacy client, hop-by-hop, Host, 502/504, `--ready-file`, `:0`) | `W1-06` | 6h | ローカル上流統合テスト |
| `W2-02` | `TeeBody`, `CaptureBudget`, `assemble`, `flume` キュー, ワーカー OS スレッド, `catch_unwind`, `Aggregate::merge`, ライブ表示 | `W2-01` | 8h | 10MiB バイト一致テスト、打ち切り記録テスト |
| `W2-03` | GracefulShutdown, TaskTracker, `--max-duration`, `-- <cmd>` ラップ [S], `--har-out` + 伏字 [S], gzip/deflate [S] | `W2-02` | 6h | 処理中リクエストありシャットダウン無欠損テスト |
| `W2-04` | Request/Response ビュー生成, `ValidatorSet` 2系統化, `annotate`, 否定系 4xx 降格, `Coverage`, `--min-coverage`, `discriminator` 診断 [S] | `W1-05` | 6h | 方向別・否定系テスト一式 |
| `W2-05` | `report::model` 確定, JSON/SARIF/Markdown Reporter, `--report FMT=PATH`, `--fail-on`, `--ignore-rule`, `coverage` CLI | `W1-06` | 6h | `insta` 全形式スナップショット、SARIF 2.1.0 + `report.schema.json` 自己検証 |

### Week 2 DoD（完了条件）
- プロキシ経由のレスポンスが直結時とバイト一致（Content-Length / chunked 両方）。
- ワーカー遅延負荷時もクライアント応答遅延が悪化せず `truncated` / `dropped` が計数される。
- `readOnly` 送信・`writeOnly` 返却が `warning`、4xx 時 `SW-REQ-*` が `info` 降格。
- SARIF が公式 2.1.0 スキーマ検証を通過し、JSON 出力が `docs/report.schema.json` を通過する。
- 全終了コード（0/1/2/3/4/5）の E2E テストが揃っている。
- **カットライン**: `-- <cmd>`, `--har-out`, `discriminator` 診断改善は Week 4 へ繰越可。

---

## 4. Week 3：型推論ラティス・パッチ・ベンチマーク・リリース

| ID | タスク | 依存 | 見積 | 完了成果物 |
| --- | --- | --- | :-: | --- |
| `W3-01` | `Shape` / `ObjectShape` / `join`, `observe`, `proptest` (可換・結合・冪等・`of(v) <= join`) | `W2-04` | 5h | 束法則 PBT |
| `W3-02` | `drift::diff` → `PatchOp`, `SkipReason`, `patch` CLI (`json-patch`, `--check`, `--only`, `--nullable-style`), `proxy --patch-out` | `W3-01` | 7h | Round-trip PBT & 順序非依存 PBT |
| `W3-03` | `emit`, `yaml_edit`, `diff` (Unified Diff), `--write` (原子的置換) [S] | `W3-02` | 6h | 編集等価性 PBT & コメント残存スナップショット |
| `W3-04` | `criterion` ベンチ, `bench/e2e.sh` (`oha`), `examples/drift-demo`, `demo/demo.tape` (15秒 GIF), README 完成 | `W2-03` | 6h | GIF デモ・実測ベンチ表 |
| `W3-05` | `dist` 確定 (musl/arm64), `v0.1.0` タグ, crates.io 公開 (`core` → `bin`), インストーラ実機確認 | `W3-03`, `W3-04` | 4h | GitHub Release v0.1.0, crates.io |

### Week 3 DoD（完了条件）
- `PROPTEST_CASES=10000` で全 PBT がパスすること（CI 常設は 256 ケース）。
- **カットライン**: `W3-03` (YAML 外科編集) が間に合わなければ JSON Patch (`--patch-format json-patch`) を既定としてリリースし、`W3-03` は Week 4 / `v0.1.1` へ送る。`W3-02` は **繰越不可**。

---

## 5. `proptest` 不変条件テスト仕様（必須）

1. **Router PBT**: ランダムなテンプレート群と具象パスを生成し、一致したテンプレートが生成元または仕様上それ以上の優先度を持つこと。
2. **Lattice PBT**: `arb_shape` に対し `join` の可換律・結合律・冪等律、`Shape::of(v) <= join`。
3. **Patch Round-trip PBT**:
   - `arb_simple_schema(depth <= 3)`（`object`/`array`/プリミティブ）と、意図的ドリフト（未知フィールド、`null` 混入、型拡大、`required` 欠落）を含むインスタンス列 `1..=8` 件を生成。
   - **順序非依存**: インスタンス列の任意順列で `drift::diff()` 出力の `Vec<PatchOp>` が完全一致。
   - **収束**: `json_patch::patch` 適用後の仕様を再ロードし同一インスタンス列を再検証したとき、パッチ対象ルール（`SW-RES-BODY-SCHEMA`）違反が **0 件** になること。
4. **YAML Edit 等価性 PBT**（`W3-03`）: テキスト編集適用後に再パースした `Value` が、元 `Value` に `json_patch::patch` を直接適用した `Value` と完全一致すること。

---

## 6. ベンチマーク計測仕様 (`bench/e2e.sh`)

- **マイクロベンチ (`criterion`)**: `router_match` (1,000 テンプレート), `validate_small_json`, `infer_join`, `decode_body_gzip`（`TeeBody` は bin クレート側にあり、コアのマイクロベンチ対象外）。
- **E2E レイテンシ比較**: `./bench/e2e.sh` で `examples/drift-demo` の直結とプロキシ経由を固定 10,000 req/s、64 接続、30 秒 × 3 ペアで比較。順番を交互にし、各ペアの p99 差と中央値を記録する。`STRICT=1` は全ペアで追加 p99 `< 1 ms` を要求する。
- musl の標準アロケータはマルチスレッド性能が低いため、ベンチマークは gnu ターゲットで計測し条件を README に明記する。
