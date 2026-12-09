# CI/CD・リリース配布・利用者ワークフロー仕様 (`ci-integration.md`)

---

## 1. リポジトリ開発用 GitHub Actions 構成

すべてのサードパーティ GitHub Action は **コミット SHA でピン留め** し、Dependabot（`cargo` と `github-actions`、月次グループ化）で更新します。

| ワークフロー | トリガ | 実行内容 |
| --- | --- | --- |
| `.github/workflows/ci.yml` | `push` / `pull_request` | `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --locked`（`ubuntu-latest`, `macos-latest`, `windows-latest`）、MSRV ジョブ（Rust `1.88.0` で `cargo check`）、`cargo deny check` |
| `.github/workflows/release.yml` | `pull_request` / SemVer タグ `push` | `cargo-dist`（`v0.34.0`）によるリリース計画検証（PR 時 `dist plan`）および 5 ターゲットのバイナリ・アーカイブ・shell/PowerShell インストーラ・SHA-256 チェックサムのビルドと GitHub Release 作成（タグ push 時） |

crates.io 公開、週次監査、デモ再生成のワークフローは未設定です。バイナリ配布物は GitHub Releases（`v0.1.0` 以降）で SHA-256 チェックサム付きで公開されますが、コード署名は未設定です。

---

## 2. ビルドターゲットと `cargo-dist` / `deny.toml`

### 2.1 設定上のビルドターゲット（配布実績ではありません）

| ターゲット | ランナー | 方式 | Tier |
| --- | --- | --- | :---: |
| `x86_64-unknown-linux-musl` | `ubuntu-latest` | ネイティブ + `musl-tools`（静的リンク） | 1 |
| `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` | ネイティブ ARM64 ランナー | 1 |
| `aarch64-apple-darwin` | `macos-latest` | ネイティブ | 1 |
| `x86_64-apple-darwin` | `macos-latest` | クロスビルド（`rustup target add`） | 2 |
| `x86_64-pc-windows-msvc` | `windows-latest` | ネイティブ | 1 |

`crates/specwatch/Cargo.toml` には `[package.metadata.binstall]` がありますが、対応する公開済みリリースが必要です。リリース前は README のソースインストール手順を使ってください。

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

### 3.1 透過プロキシを使った CI 例

[実行例の YAML](../examples/github-actions/specwatch.yml) を基準にしてください。使う側の Actions 変数 `SPECWATCH_REV` に、確認済みの SpecWatch の完全なコミット SHA（40 桁）を指定します。ソースにアクセスできるランナーと Rust が必要です。非公開リポジトリの場合、別リポジトリの通常の `GITHUB_TOKEN` だけではそのソースへのアクセス権は付与されません。外部からの PR に認証情報を渡さないでください。サービス名、仕様ファイル、テストコマンドは利用側に合わせてください。例はレポートをランナー内の一時ファイルにのみ保存し、Step Summary への書き込みや SARIF アップロードは行いません。アップロードを追加する場合は、合成データを使うか、URL・ヘッダー・本文に由来する値を共有してよいか事前に確認してください。アプリやテスト自体のログは別途確認が必要です。

### 3.2 Playwright HAR 検証例

```ts
const context = await browser.newContext({
  recordHar: { path: 'traffic.har', content: 'embed' }
});
```

```bash
specwatch verify --require-complete --spec openapi.yaml --base-path /api traffic.har
```
