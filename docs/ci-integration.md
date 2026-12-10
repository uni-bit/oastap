# CI/CD・リリース配布・利用者ワークフロー仕様 (`ci-integration.md`)

---

## 1. リポジトリ開発用 GitHub Actions 構成

すべてのサードパーティ GitHub Action は **コミット SHA でピン留め** し、Dependabot（`cargo` と `github-actions`、月次グループ化）で更新します。

| ワークフロー | トリガ | 実行内容 |
| --- | --- | --- |
| `.github/workflows/ci.yml` | `push` / `pull_request` | `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked`（`ubuntu-latest`, `macos-latest`, `windows-latest`）、MSRV ジョブ（Rust `1.88.0` で `cargo check`）、`cargo deny check` |

GitHub Releases はソースのみを公開します。検証済みコミットにタグを付け、そのタグの GitHub Release を作成します。GitHub が生成するソース ZIP / tar.gz を使い、ビルド済みバイナリやインストーラーは添付しません。導入は [README のソースビルド手順](../README.md#installation) を参照してください。

---

## 2. 依存関係チェック

### 2.1 `deny.toml` 必須禁止リスト（原則 P3）

```toml
[bans]
multiple-versions = "warn"
deny = [
  { name = "openssl-sys" },
  { name = "native-tls" },
  { name = "ring" },
  { name = "aws-lc-sys" },
  { name = "serde_yaml" },
  { name = "openapiv3" },
]

[licenses]
allow = ["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Unicode-3.0", "Zlib"]
```

---

## 3. 利用者向け GitHub Actions 導入例 (`examples/github-actions/oastap.yml`)

### 3.1 透過プロキシを使った CI 例

[実行例の YAML](../examples/github-actions/oastap.yml) を基準にしてください。使う側の Actions 変数 `OASTAP_REV` に、確認済みの oastap の完全なコミット SHA（40 桁）を指定します。ソースにアクセスできるランナーと Rust が必要です。非公開リポジトリの場合、別リポジトリの通常の `GITHUB_TOKEN` だけではそのソースへのアクセス権は付与されません。外部からの PR に認証情報を渡さないでください。サービス名、仕様ファイル、テストコマンドは利用側に合わせてください。例はレポートをランナー内の一時ファイルにのみ保存し、Step Summary への書き込みや SARIF アップロードは行いません。アップロードを追加する場合は、合成データを使うか、URL・ヘッダー・本文に由来する値を共有してよいか事前に確認してください。アプリやテスト自体のログは別途確認が必要です。

### 3.2 Playwright HAR 検証例

```ts
const context = await browser.newContext({
  recordHar: { path: 'traffic.har', content: 'embed' }
});
```

```bash
oastap verify --require-complete --spec openapi.yaml --base-path /api traffic.har
```
