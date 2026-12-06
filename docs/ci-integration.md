# CI/CD・リリース配布・利用者ワークフロー仕様 (`ci-integration.md`)

---

## 1. リポジトリ開発用 GitHub Actions 構成

すべてのサードパーティ GitHub Action は **コミット SHA でピン留め** し、Dependabot（`cargo` と `github-actions`、月次グループ化）で更新します。

| ワークフロー | トリガ | 実行内容 |
| --- | --- | --- |
| `.github/workflows/ci.yml` | `push` / `pull_request` | `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked`（`ubuntu-latest`, `macos-latest`, `windows-latest`）、MSRV ジョブ（Rust `1.85.0` で `cargo check`）、`cargo deny check` |
| `.github/workflows/release.yml` | `v*` タグ | `cargo-dist` (`dist init`) が生成したリリースワークフロー |
| `.github/workflows/release-plz.yml` | `main` への `push` | バージョン更新 PR、CHANGELOG 生成、マージ時の crates.io 公開（`specwatch-core` → `specwatch`）とタグ作成（※） |
| `.github/workflows/audit.yml` | 週次 `cron` | `cargo deny check advisories`（失敗時は自動 Issue 起票） |
| `.github/workflows/demo.yml` | `workflow_dispatch` | `charmbracelet/vhs-action` で `demo/demo.tape` から GIF 再生成し PR 作成 |

> **※ 注意**: `GITHUB_TOKEN` で作成したタグは他ワークフローを起動しないため、`release-plz` から `release.yml` を連鎖起動するには GitHub App トークンまたは細粒度 PAT を設定する。

---

## 2. ビルドターゲットと `cargo-dist` / `deny.toml`

### 2.1 ビルドターゲット

| ターゲット | ランナー | 方式 | Tier |
| --- | --- | --- | :---: |
| `x86_64-unknown-linux-musl` | `ubuntu-latest` | ネイティブ + `musl-tools`（静的リンク） | 1 |
| `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` | ネイティブ ARM64 ランナー | 1 |
| `aarch64-apple-darwin` | `macos-latest` | ネイティブ | 1 |
| `x86_64-apple-darwin` | `macos-latest` | クロスビルド（`rustup target add`） | 2 |
| `x86_64-pc-windows-msvc` | `windows-latest` | ネイティブ | 1 |

`crates/specwatch/Cargo.toml` には `[package.metadata.binstall]` を設定し、`cargo binstall specwatch` を無保守でサポートする。

### 2.2 `deny.toml` 必須禁止リスト（原則 P3）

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

## 3. 利用者向け GitHub Actions 導入例 (`examples/github-actions/specwatch.yml`)

### 3.1 透過プロキシ + SARIF + Step Summary 統合例

```yaml
name: api-contract
on: [pull_request]
permissions:
  contents: read
  security-events: write

jobs:
  contract:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@<COMMIT_SHA>
      - name: Install specwatch
        run: curl --proto '=https' --tlsv1.2 -LsSf https://github.com/<owner>/specwatch/releases/latest/download/specwatch-installer.sh | sh
      - name: Start upstream API
        run: docker compose up -d api # http://localhost:3000
      - name: Run integration tests via specwatch
        run: |
          specwatch proxy --spec openapi.yaml --upstream http://localhost:3000 \
            --listen 127.0.0.1:0 --export-env BASE_URL \
            --report sarif=specwatch.sarif \
            --report markdown="$GITHUB_STEP_SUMMARY" \
            --min-coverage 70 -- npm test
      - uses: github/codeql-action/upload-sarif@<COMMIT_SHA>
        if: always()
        with:
          sarif_file: specwatch.sarif
          category: specwatch
```

> 補足: GitHub Code Scanning (`upload-sarif`) は公開リポジトリでは無償、非公開リポジトリでは GitHub Advanced Security が必要です。

### 3.2 Playwright HAR 検証例

```ts
const context = await browser.newContext({
  recordHar: { path: 'traffic.har', content: 'embed' }
});
```

```bash
specwatch verify --spec openapi.yaml --base-url http://localhost:3000/api traffic.har
```
