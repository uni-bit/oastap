# specwatch

[![CI](https://github.com/uni-bit/specwatch/actions/workflows/ci.yml/badge.svg)](https://github.com/uni-bit/specwatch/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/uni-bit/specwatch)](https://github.com/uni-bit/specwatch/releases/latest)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![MSRV: 1.88](https://img.shields.io/badge/MSRV-1.88%2B-orange.svg)](rust-toolchain.toml)

**OpenAPI 3.1 native contract verification proxy & traffic-driven spec patch CLI.**  
Single Rust binary. Pure Rust runtime with zero C dependencies.

`specwatch` observes real HTTP traffic—offline from **HAR 1.2** captures or live through a **transparent HTTP/1.1 reverse proxy**—so you can catch API drift in CI and generate minimal, comment-preserving OpenAPI patches.

## Features

- **OpenAPI 3.0 & 3.1 native verification** — Validates requests and responses against JSON Schema Draft 2020-12 with `readOnly` / `writeOnly` directional views and automatic negative-test (`4xx`) downgrading.
- **Zero-interference live proxy** — Wraps your existing integration tests without locking, validating, or blocking on the HTTP hot path.
- **Comment-preserving spec patches** — Infers minimal drift patches as RFC 6902 JSON Patch or Unified YAML Diff (`--patch-format diff` / `--write`) while preserving your YAML comments and formatting.
- **Coverage & CI-ready reports** — Tracks operation and response status coverage (`--min-coverage`, `--min-response-coverage`) and outputs deterministically in **Terminal** (`miette` snippets), **JSON** (`schema_version: "1"`), **SARIF 2.1.0**, and **Markdown** (`$GITHUB_STEP_SUMMARY`).

## See It in Action

### 1. Detect contract drift with source-pinned diagnostics

```bash
specwatch verify --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har
```

```text
SW-RES-BODY-SCHEMA

  × GET /pets — "pet-1" is not of type "integer" [×1, first: #0]
    ╭─[examples/drift-demo/openapi.yaml:66:11]
 65 │         id:
 66 │           type: integer   # numeric identifier
    ·           ──────────────────┬─────────────────
    ·                             ╰── /components/schemas/Pet/properties/id
 67 │         name:
    ╰────
  help: instance pointer: /0/id (part: response.body)

...

Coverage: operations 3/3 (100.0%), responses 2/3 (66.7%)
Result: FAIL (4 errors, 0 warnings, 0 infos; checked 4 / 4 exchanges)
```

### 2. Generate a comment-preserving minimal YAML diff

```bash
specwatch patch --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har
```

```diff
--- a/examples/drift-demo/openapi.yaml
+++ b/examples/drift-demo/openapi.yaml
@@ -60,11 +71,13 @@
       type: object
       required:
         - id
-        - name
       properties:
         id:
-          type: integer   # numeric identifier
+          type: [integer, string]   # numeric identifier
         name:
           type: string
         nickname:
-          type: string
+          type: [string, "null"]
+        color:
+          x-specwatch-observed:
+            type: string
```

## Installation

Prebuilt binaries for Linux (`x86_64` / `aarch64` musl), macOS (`aarch64` / `x86_64`), and Windows (`x86_64`) are published on [GitHub Releases](https://github.com/uni-bit/specwatch/releases).

### Prebuilt binary (recommended)

**macOS / Linux:**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/uni-bit/specwatch/releases/latest/download/specwatch-installer.sh | sh
```

**Windows (PowerShell):**

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/uni-bit/specwatch/releases/latest/download/specwatch-installer.ps1 | iex"
```

### From source (Rust 1.88+, Edition 2024)

```bash
git clone https://github.com/uni-bit/specwatch.git
cd specwatch
cargo install --locked --path crates/specwatch
specwatch --version
```

Or install a pinned commit SHA (recommended for CI):

```bash
cargo install --locked \
  --git https://github.com/uni-bit/specwatch.git \
  --rev <40-CHAR-COMMIT-SHA> \
  specwatch
```

## Quick Start

### Verify an offline HAR 1.2 capture

```bash
specwatch verify --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har
```

### Wrap existing integration tests behind the reverse proxy

```bash
specwatch proxy \
  --spec openapi.yaml \
  --upstream http://127.0.0.1:3000 \
  --listen 127.0.0.1:0 \
  --export-env BASE_URL \
  --report sarif=specwatch.sarif \
  --report markdown="$GITHUB_STEP_SUMMARY" \
  --patch-out drift.diff \
  -- pytest -q
```

### Generate or check minimal spec patches

```bash
# Print a comment-preserving YAML diff to stdout
specwatch patch --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har

# Fail with exit code 1 if drift is detected (CI check mode)
specwatch patch --spec examples/drift-demo/openapi.yaml --check examples/drift-demo/drift.har
```

### Inspect coverage or explain any rule

```bash
specwatch coverage --spec openapi.yaml --show-uncovered traffic.har
specwatch explain SW-RES-BODY-SCHEMA
```

For a runnable demo server and sample fixtures, see [`examples/drift-demo/`](examples/drift-demo/).  
For CI setup, see [`examples/github-actions/specwatch.yml`](examples/github-actions/specwatch.yml) (set the `SPECWATCH_REV` repository variable to a reviewed 40-character commit SHA and adapt the upstream service and test command; the runner needs read access to the source repository).

## Design Principles

- **Zero hot-path interference** — The proxy never validates, locks, or waits for queues on the HTTP response path. Overload degrades gracefully via bounded capture budgets and explicit drop counters.
- **Deterministic output** — Identical inputs always produce byte-identical reports, 64-bit FNV-1a fingerprints, and patches regardless of worker scheduling.
- **Pure Rust runtime, zero network** — Uses `flate2` (`rust_backend`) and `jsonschema` (`default-features = false`) with zero C dependencies in the released binary, and never fetches remote `$ref` URLs. *(Building dev tests/benchmarks requires a C compiler because Criterion pulls in `alloca`.)*
- **No silent skips** — Unsupported OpenAPI constructs, truncated bodies, and incomplete HAR entries are explicitly surfaced as findings.

## Exit Codes

| Code | Meaning |
| :---: | --- |
| `0` | Pass (no findings above `--fail-on`, coverage thresholds met, or no drift under `patch --check`) |
| `1` | Contract violation, coverage threshold failure, or drift detected (`patch --check`) |
| `2` | CLI usage / argument validation error |
| `3` | OpenAPI specification load / syntax / `$ref` / schema compile error |
| `4` | Input/output error (HAR read/parse, bind failure, write failure) |
| `5` | Wrapped child command (`proxy -- <CMD>`) exited non-zero |
| `130` | Second interrupt received during graceful shutdown |

Precedence: `2 > 3 > 4 > 5 > 1 > 0`.

## Benchmarks

- **Micro-benchmarks:**
  ```bash
  cargo bench -p specwatch-core
  ```
- **End-to-end proxy overhead:**
  ```bash
  ./bench/e2e.sh
  ```
  Runs three 30-second direct vs. proxy pairs at 10,000 req/s over 64 HTTP/1.1 keep-alive connections after warmup (Linux GNU recommended; requires `oha` with `--worker-threads` and Python 3). Rejects runs below 99% of target rate, HTTP errors, or dropped/skipped verification. Use `STRICT=1 ./bench/e2e.sh` to enforce the `+1 ms` p99 overhead goal. Diagnostic knobs (`RATE`, `ROUNDS`, `DURATION`, `CONCURRENCY`, `OHA_THREADS`, `WARMUP`) can be overridden via environment variables.

## Documentation

### Guides & Reference

| Document | Contents |
| --- | --- |
| [`examples/drift-demo/`](examples/drift-demo/) | Runnable demo server and pre-recorded HAR fixture with intentional drift |
| [`examples/github-actions/specwatch.yml`](examples/github-actions/specwatch.yml) | GitHub Actions workflow template for proxy-based contract checks |
| [`docs/report.schema.json`](docs/report.schema.json) | Formal JSON Schema (Draft 2020-12) for `--format json` output |
| [`docs/release-checklist.md`](docs/release-checklist.md) | Source and crate verification checklist prior to publishing |
| [`docs/cli-spec.md`](docs/cli-spec.md) | Subcommands, flags, env vars, exit codes, and 4 output formats *(Japanese)* |
| [`docs/rules.md`](docs/rules.md) | Full catalog of all 24 `SW-*` rules, negative-test downgrades, and fingerprints *(Japanese)* |
| [`docs/ci-integration.md`](docs/ci-integration.md) | CI, release targets, `cargo-deny`, and GitHub Actions integration *(Japanese)* |

### Architecture & Contributor Specs

| Document | Contents |
| --- | --- |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Local development workflow, test commands, and contribution guidelines |
| [`SECURITY.md`](SECURITY.md) | Private vulnerability reporting and proxy/report security considerations |
| [`NON_GOALS.md`](NON_GOALS.md) | Explicit MVP and permanent non-goals *(Japanese)* |
| [`docs/requirements.md`](docs/requirements.md) | Functional & non-functional requirements and acceptance criteria *(Japanese)* |
| [`docs/architecture.md`](docs/architecture.md) | Workspace layout, IR models, proxy pipeline, graceful shutdown *(Japanese)* |
| [`docs/algorithms.md`](docs/algorithms.md) | YAML/SpanIndex, `$ref` resolution, 3.0→2020-12 normalization, trie router, join-semilattice *(Japanese)* |
| [`AGENTS.md`](AGENTS.md) | Engineering principles (P1–P6), MSRV/Edition rules, module boundaries *(Japanese)* |

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE))
- MIT License ([`LICENSE-MIT`](LICENSE-MIT))

at your option.
