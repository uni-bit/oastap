# ADR-0001: コアクレート技術スパイク (`W1-01s`)

- **ステータス**: Accepted（CI 検証テスト実装済み）
- **対象クレート**: `saphyr-parser 0.3.4`, `jsonschema 0.64.0`
- **検証テスト**: `crates/specwatch-core/tests/spike_w1_01s.rs`

---

## 1. `saphyr-parser 0.3.4` の `Marker::index()` 単位

- **確認結果**: `saphyr_parser::Marker::index()` は UTF-8 バイトオフセットではなく、入力文字列上の **文字（`char`）インデックス** を返す。
- **設計決定**:
  - `source::span` は入力 `&str` ロード時に `char_to_byte: Vec<usize>`（末尾に `src.len()` を付与）を 1 回構築する。
  - `SpanIndex` に格納するすべての `Span { start, end }` は `char_to_byte[marker.index()]` で **UTF-8 バイトオフセットへ統一変換** してから保持する。
  - これにより、マルチバイト UTF-8 文字を含む仕様書でも `miette` のソース抜粋、SARIF の 1-origin 行・列番号、`yaml_edit` のバイト範囲置換がズレない。

---

## 2. `jsonschema 0.64.0` (`default-features = false`) の API とネットワーク遮断

- **確認結果**:
  - `jsonschema 0.64.0` の `default` フィーチャは `["resolve-http", "resolve-file", "tls-aws-lc-rs", "idna"]`。
  - `default-features = false` を指定することで、外部 HTTP/ファイル `$ref` 解決経路および `aws-lc-sys` 依存を完全に排除できる（原則 P3 充足）。
- **採用する `Registry` コンパイル手順**:
  ```rust
  let registry = jsonschema::Registry::new()
      .draft(jsonschema::Draft::Draft202012)
      .add("specwatch:///request.json", &request_doc)?
      .prepare()?;

  let wrapper = serde_json::json!({
      "$ref": format!("specwatch:///request.json#{resolved_pointer}")
  });
  let validator = jsonschema::options()
      .with_draft(jsonschema::Draft::Draft202012)
      .with_registry(&registry)
      .build(&wrapper)?;
  ```
- **再帰スキーマ**: 同一ドキュメント内の循環参照（例: `Node.children -> #/components/schemas/Node`）は上記 `Registry` 経由でスタックオーバーフローせずコンパイル・検証できる。

---

## 3. `ValidationError` の出力項目

- `validator.iter_errors(&instance)` から得られる各 `ValidationError` について、以下の項目を `Finding` 構築に用いる：
  - `err.instance_path()`（RFC 6901 JSON Pointer 形式、例: `/children/0/id`）
  - `err.evaluation_path()`（評価経路ポインタ）
  - `err.to_string()`（人間向け診断メッセージ）
- スキーマ側の正確な仕様書位置（`spec_pointer`）は、構造正規化や `allOf`/`$ref` 展開後のズレを避けるため `schema::locate` で `instance_path` と `SchemaArena` から逆引きする。

---

## 4. 大規模 500 オペレーション事前コンパイル時間

- `spike_jsonschema_compile_500_operations` テストにて 500 オペレーション分の `Validator` 事前コンパイル所要時間を計測し、CI ログへ出力する（目標: リリース/標準環境で `< 2 s`）。
- **実測値（2026-12-07、ローカル実行）**:

  | プロファイル | 実行コマンド | 5 回の計測値 | 中央値 |
  | --- | --- | --- | --- |
  | `release`（`lto = "thin"`, `codegen-units = 1`） | `cargo test -p specwatch-core --test spike_w1_01s --release --locked -- --nocapture spike_jsonschema_compile_500` | 9.01 / 9.25 / 8.79 / 9.33 / 9.19 ms | **9.19 ms** |
  | `test`（既定の dev 相当、最適化なし） | `cargo test -p specwatch-core --test spike_w1_01s --locked -- --nocapture spike_jsonschema_compile_500` | 91.29 / 93.97 / 95.18 / 91.04 / 94.50 ms | **93.97 ms** |

- **計測条件**: Windows 11 Home（x86_64）、AMD Ryzen 5 5600X、Rust 1.100.1（`x86_64-pc-windows-gnu`、`RUSTFLAGS=-Clink-self-contained=yes`）、`Cargo.lock` 固定の `jsonschema 0.64.1`。計測区間はテスト内の `Instant` による Registry 構築後の 500 validator コンパイルのみで、Spec のロード・正規化・Arena 構築は含まない。
- **判定**: 目標 `< 2 s` に対し、`release` で約 200 倍、最適化なしのビルドでも約 20 倍の余裕がある。全 Spec ロード・正規化・Arena 構築を含む計測は本スパイクの対象外。
