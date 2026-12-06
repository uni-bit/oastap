# コアアルゴリズム厳密仕様 (`algorithms.md`)

本書は、実装時の解釈の揺れを完全に排除するため、各コアモジュールのアルゴリズムとエッジケース処理を厳密に定義します。

---

## 1. YAML/JSON パースと `SpanIndex` (`source::yaml`, `source::span`)

### 1.1 `saphyr-parser` イベント変換と位置換算
- `saphyr-parser 0.3.4` を用い、YAML と JSON の双方を単一パーサーで処理する（YAML 1.2 は JSON の上位互換）。
- **文字→バイトオフセット変換（最重要の罠対策）**: `saphyr_parser::Marker::index()` が UTF-8 バイトオフセットではなく文字（`char`）インデックスである場合に備え、入力 `&str` から事前に `char_to_byte: Vec<usize>` を構築（または W1-01s スパイクで実測検証）し、すべての `Span { start, end }` を **UTF-8 バイトオフセット** に統一する。
- **複数ドキュメント扱い**: ドキュメント数 `0` は `SourceError::EmptyDocument`、ドキュメント数 `2 以上` は `SourceError::MultipleDocuments`（いずれも `exit 3`）。

### 1.2 スカラー解決規則（YAML 1.2 Core Schema）
| 入力 | 解決結果 |
| --- | --- |
| 平文 `null` / `Null` / `NULL` / `~` / 空スカラー | `Value::Null` |
| 平文 `true`/`True`/`TRUE` および `false`/`False`/`FALSE` | `Value::Bool`（`yes`, `no`, `on`, `off` は **`Value::String`** とする） |
| 平文 整数（10 進、`0o` 8 進、`0x` 16 進） | `i64` / `u64` 範囲なら `Value::Number`、範囲外は `SourceError` |
| 平文 浮動小数点 | `f64` 有限値なら `Value::Number`。`.inf` / `-.inf` / `.nan` は JSON 非互換のため `SourceError` |
| 単一引用符・二重引用符・リテラル(`|`)・折畳(`>`)・`!!str` タグ | 常に `Value::String` |
| マッピングのキー | **常に元スカラー文字列として文字列化**（例: `responses: { 200: ... }` → `"200"`） |
| 同一マッピング内の重複キー | `SourceError::DuplicateKey { key, first: Span, second: Span }` (`exit 3`) |

### 1.3 アンカー / エイリアス / マージキー (`<<`) 制限
- `LoadLimits` 既定値: `max_bytes = 32 * 1024 * 1024`、`max_alias_expansions = 10_000`、`max_depth = 128`。
- エイリアス展開ごとにカウンタを加算し上限超過で `SourceError::AliasLimitExceeded` (`exit 3`)。
- エイリアス経由で展開された全ノードおよび `<<` マージキーで取り込まれた全ノードには `NodeInfo.via_alias = true` を設定する（Week 3 のテキスト外科編集対象から安全に除外するため）。
- `<<` マージキーは直値マッピングまたはマッピング配列を受理し、**明示的キー > 配列先頭側のマージキー** の優先順位で未定義キーのみ補完する。

---

## 2. 構造 `$ref` 解決と 3.0 → 2020-12 正規化 (`spec::resolve`, `spec::normalize`)

### 2.1 `servers[*].url` からの `base_path` 導出
1. `--base-path <P>` が指定された場合、`servers` を無視し `normalize_base_path(P)` のみを採用。
2. 未指定時、`servers` 配列の各要素の `url` 文字列を取得し、`variables` があれば各 `{var}` を `variables[var].default` で置換する。
3. URL からパス部を抽出し（相対パスの場合はそのまま）、末尾スラッシュを除去したパス（ルートのみなら `""`）を重複排除し、長さ降順に保持する。
4. `servers` が空または未定義なら `base_paths = vec![""]`。

### 2.2 非スキーマ `$ref` 解決 (`spec::resolve`)
- 対象: `PathItem`, `Parameter`, `RequestBody`, `Response`, `Header`。
- 参照先が `#` で始まらない場合（例: `./other.yaml#/foo`、`https://...`）:
  - `--external-refs error` → `SpecError::ExternalRef` (`exit 3`)。
  - `--external-refs skip` → `SW-SPEC-UNSUPPORTED` (warning) を出し、該当構造をスキップまたはスキーマを Any (`true`) として扱う。
- 連鎖追跡: `visited: HashSet<JsonPointer>` を保持し、再訪で `SpecError::RefCycle`、深さ `32` 超過で `SpecError::RefDepthExceeded`（共に `exit 3`）。
- Path Item 階層と Operation 階層の `parameters` は `(name, in)` をキーとして統合し、Operation 側を優先する（Header 名は比較前に小文字正規化）。

### 2.3 OpenAPI 3.0 → JSON Schema Draft 2020-12 正規化 (`spec::normalize`)
基幹ドキュメント `Value` を再帰走査し、以下を適用する（3.1 の場合は `jsonSchemaDialect` チェックのみ実施）：
1. `nullable: true`:
   - `type: "<T>"` がある場合 → `type: ["<T>", "null"]` へ置換し、`nullable` を削除。
   - `type: [...]` 配列の場合 → `"null"` 未含なら追加し、`nullable` を削除。
   - `enum` があり `null` を含まない場合 → `enum` に `null` を追加。
   - `type` も `enum` も無い場合（`allOf`/`oneOf`/`anyOf` 等）→ `nullable` を削除し、元スキーマと `{"type": "null"}` を `anyOf` で合成する（`nullable: false` は単に削除）。
2. `exclusiveMaximum: true` + `maximum: n` → `exclusiveMaximum: n` とし旧 `maximum` を削除（`exclusiveMinimum` / `minimum` も同様）。
3. 3.0 仕様の `$ref` 兄弟キーワード: `$ref` キーと同一オブジェクトにある他キーワードを削除（3.1 では削除しない）。
4. 3.1 で `jsonSchemaDialect` が `https://json-schema.org/draft/2020-12/schema` 以外の場合 → `SW-SPEC-UNSUPPORTED` (warning) を出しつつ Draft 2020-12 として処理。

### 2.4 方向別（Request / Response）ビュー生成と `readOnly` / `writeOnly`
正規化済み文書から `request_doc` と `response_doc` の 2 つを複製生成する。

- **Request ビュー (`request_doc`)**:
  - すべてのスキーマオブジェクト（および 1 段親の `allOf` 枝）において、プロパティ `p` のスキーマ（`SchemaArena::deref` 後）が `readOnly: true` の場合、親の `required` 配列から `p` を除去する。`properties[p]` 本体は残す（送信された場合はバリデータが型検証を通した上で、`schema::annotate` ウォーカーが `SW-REQ-READONLY-SENT` warning を発火させるため）。
- **Response ビュー (`response_doc`)**:
  - すべてのスキーマオブジェクト（および 1 段親の `allOf` 枝）において、プロパティ `p` のスキーマ（`deref` 後）が `writeOnly: true` の場合、親の **`required` 配列からのみ `p` を除去し、`properties[p]` 本体は残す**。
  - これにより、（a）正常系で `password` 等が返らなくても `SW-RES-BODY-SCHEMA` エラーにならず、（b）誤って返された場合は `additionalProperties: false` との二重エラーを防ぎつつ `SW-RES-WRITEONLY-RETURNED` (warning) で正確に警告できる。

---

## 3. 循環許容 `SchemaArena` と事前コンパイル (`schema::arena`, `schema::compile`)

1. **予約先行 Intern**: `SchemaArena::intern(pointer)` はノード内容を埋める前に `SchemaId` を発行して `by_pointer` へ登録する。`Vec<(JsonPointer, SchemaId)>` のワークリストで展開するため、再帰構造（`Node -> children -> Node`）でもスタックオーバーフローせず有限時間でグラフ構築が完了する。
2. **純粋エイリアス循環の排除**: `ref_target.is_some()` かつ他スキーマキーワードを一切持たないノード群で閉路（`A -> B -> A`）が存在すれば `SpecError::PureAliasCycle` (`exit 3`)。
3. **停止性保証**: `annotate`（`readOnly`/`writeOnly` 検出）および `locate`（`spec_pointer` 逆引き）は必ず**インスタンス `serde_json::Value` の木構造に沿った下降（有限深さ）** のみを行う。
4. **`ValidatorSet` コンパイル**:
   - `request_doc` を `specwatch:///request.json`、`response_doc` を `specwatch:///response.json` として `jsonschema` Registry へ登録する。
   - 各利用点（`(View, resolved_pointer)` で重複排除）について `{"$ref": "specwatch:///request.json#<pointer>"}`（または `response.json`）を `Draft::Draft202012` でコンパイルする。

---

## 4. OpenAPI 仕様準拠・優先度付きセグメント Trie ルーター (`router`)

### 4.1 パス前処理と `Segment` 解析
1. 受信 URI からクエリ・フラグメントを除去し `path` 部のみ取り出す。
2. `base_paths`（長さ降順）のうち最初に前方一致し、かつ境界（完全一致または次文字が `/`）を満たすプレフィックスを除去する（空になったら `"/"`）。
3. 末尾スラッシュ判定: `raw_path == "/"` は `segments = []`, `trailing_slash = false`。それ以外で末尾 `/` なら `trailing_slash = true` として末尾の空文字を除いて `/` で分割。
4. **分割後の各セグメントに対してパーセント復号**を行う（`%2F` が `/` に化けてセグメント分割されるバグを防ぐため）。

### 4.2 テンプレート衝突検出と優先度探索
- 各テンプレートからパラメータ名を `{}` に潰した `shape_key`（例: `/pets/{}/toys/{}` + `trailing_slash`）を生成し、重複登録は両側の Span 付きで `SpecError::AmbiguousRoute` (`exit 3`)。
- 探索は各階層で **1. `Literal`（二分探索） → 2. `Partial`（固定文字数 `prefix.len() + suffix.len()` 降順、同長なら辞書順） → 3. `Param`** の順に深さ優先探索（行き止まりならバックトラック）する。
- 終端ノードに到達したら HTTP メソッドを検索する。`HEAD` が未定義で `GET` が定義済みの場合は `head_fallback = true` として `GET` に一致させる（[SHOULD]）。

---

## 5. 型推論の結び半束 (`Shape`) と RFC 6902 パッチ生成 (`infer`, `patch`)

### 5.1 結び半束 (`Join-Semilattice`) 定義

```rust
pub struct Shape {
    pub types: TypeMask,                 // ⊥ = empty
    pub object: Option<Box<ObjectShape>>,
    pub array_items: Option<Box<Shape>>, // 空配列 [] のみ観測時は None (⊥)
}
pub struct ObjectShape {
    pub props: BTreeMap<String, Shape>,  // 和集合: 各キーを join
    pub always: BTreeSet<String>,        // 積集合: 全サンプル共通キー（計数を持たない）
}
```

- **数値正規化**: `TypeMask` で `NUMBER` と `INTEGER` が同時に立った場合は `INTEGER` をクリアして `NUMBER` に統合する（`join(Integer, Number) = Number`）。
- **代数的法則（PBT 検証対象）**:
  - 可換律: `a.join(&b) == b.join(&a)`
  - 結合律: `a.join(&b).join(&c) == a.join(&b.join(&c))`
  - 冪等律: `a.join(&a) == a`（`always` に出現回数カウンタを持たせないことで厳密成立）
  - 抽象化単調性: すべての観測値 `v` について `Shape::of(v) <= joined_shape`

### 5.2 ドリフト抽出と RFC 6902 `PatchOp` 生成規則
対象は `2xx` レスポンスボディ（`SchemaArena` で `deref` した解決後 `JsonPointer` 単位）および未記載ステータスコードとする。

| ドリフト種別 | 生成ルール | スキップ条件 (`SkipReason`) |
| --- | --- | --- |
| `UndocumentedProperty` | `add <schema_ptr>/properties/<name>`（`properties` キー未存在なら親ごと `add`）。新規オブジェクト内 `required` は `--infer-required` 時のみ `always` から生成 | `additionalProperties` が `false` (`AdditionalPropertiesFalse`) またはスキーマ定義あり (`DictionaryLike`)、あるいは新規プロパティ数が `--max-new-properties` 超過 (`DictionaryLike`) |
| `NullNotAllowed` | 3.1 (`auto`/`type-array`): `replace <schema_ptr>/type` → 配列に `"null"` 追加。3.0 (`auto`/`nullable`): `add <schema_ptr>/nullable` → `true` | ノードが `type` を持たない `$ref` 終端 (`RefNeedsWrapping`) |
| `TypeWidened` | `replace <schema_ptr>/type` → 既存型と観測型の和（3.1 配列 / 3.0 混在は `x-specwatch-observed-types`） | 合成スキーマ `allOf`/`oneOf`/`anyOf` 配下 (`Composite`) |
| `RequiredNotAlwaysPresent` | `remove <schema_ptr>/required/<idx>`（**添字の降順にソートして生成**し、削除時のインデックスずれを防ぐ） | `--min-samples` 未満 (`TooFewSamples`) |
| `UndocumentedStatus` | `add <op_ptr>/responses/<code>`（`description: "TODO (specwatch)"` + `content["application/json"].schema`） | `--min-samples` 未満 |

### 5.3 YAML 外科編集 (`patch::yaml_edit`) [SHOULD]
- `SpanIndex` を参照し、対象親ノードが `BlockMap`（`Add`）・`Scalar`（`Replace`）・`BlockSeq`（`Remove`）かつ `via_alias == false` の場合のみバイト区間 `TextEdit` を計画する。
- 重複区間がないことを検証し、**バイト開始位置の降順**に文字列置換して適用することで後続 Span のズレを完全に防ぐ。
- 1 件でも編集非対応様式（`FlowMap`, `FlowSeq`, `via_alias` 等）に当たった場合は `EditError::Unsupported` を返し、該当コマンドのパッチ出力を RFC 6902 `json-patch` へフォールバックして stderr へ通知する。

---

## 6. 安定フィンガープリント計算式 (`check::finding`)

`std::collections::hash_map::DefaultHasher` は Rust バージョン間で非互換なため**使用禁止**。以下の FNV-1a 64-bit を自前実装する。

- **初期値 (`offset_basis`)**: `0xcbf2_9ce4_8422_2325_u64`
- **素数 (`prime`)**: `0x0000_0100_0000_01b3_u64`
- **入力バイト列**（各フィールド間を `0x00` バイトで区切る）:
  1. `rule.meta().code`（例: `"SW-RES-BODY-SCHEMA"`）
  2. `method`（例: `"GET"`、未一致時は `""`）
  3. `path_template`（例: `"/pets/{petId}"`、未一致時は `""`）
  4. `location.part` 文字列（例: `"response.body"`）
  5. `location.spec_pointer`（存在すれば文字列、なければ `""`）
  6. `location.instance_pointer` について、RFC 6901 各トークンが非負整数（`0` または `[1-9][0-9]*`）であれば `*` に置換した正規化ポインタ（例: `/items/3/tag` → `/items/*/tag`）
- **出力**: `format!("{hash:016x}")`（小文字 16 桁 hex）。
