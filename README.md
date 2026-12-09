# specwatch

> **OpenAPI 3.1 native contract verification proxy & traffic-driven spec patch CLI (single Rust binary, zero C dependencies)**

`specwatch` observes real HTTP traffic—either offline from **HAR 1.2** files or live through a **transparent HTTP/1.1 reverse proxy**—to:

1. **Verify** requests and responses against **OpenAPI 3.0 / 3.1** (JSON Schema Draft 2020-12 native) with `readOnly` / `writeOnly` directional views and negative-test (`4xx`) auto-downgrading.
2. **Measure** operation and response status coverage (`--min-coverage`, `--min-response-coverage`).
3. **Generate minimal spec patches** (RFC 6902 JSON Patch or comment-preserving Unified YAML Diff via `--patch-format diff` / `--write`).
4. **Report** deterministically in **Terminal** (`miette` source snippets), **JSON** (`schema_version: "1"`), **SARIF 2.1.0**, and **Markdown** (`$GITHUB_STEP_SUMMARY`).

## Installation

Install from a checkout of the revision you intend to use. No release installer or registry publication is required.

### From source (Rust 1.88+, Edition 2024)

```bash
cargo install --locked --path crates/specwatch
specwatch --version
```

## Quick Start

```bash
# 1. Verify an offline HAR 1.2 capture against an OpenAPI 3.0/3.1 spec
specwatch verify --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har

# 2. Wrap your existing integration tests behind the transparent reverse proxy
specwatch proxy \
  --spec openapi.yaml \
  --upstream http://127.0.0.1:3000 \
  --listen 127.0.0.1:0 \
  --export-env BASE_URL \
  --report sarif=specwatch.sarif \
  --report markdown="$GITHUB_STEP_SUMMARY" \
  --patch-out drift.diff \
  -- pytest -q

# 3. Generate a comment-preserving YAML diff (or CI check mode) from HAR traffic
specwatch patch --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har
specwatch patch --spec examples/drift-demo/openapi.yaml --check examples/drift-demo/drift.har

# 4. Inspect coverage or explain any of the 24 built-in rule codes
specwatch coverage --spec openapi.yaml --show-uncovered traffic.har
specwatch explain SW-RES-BODY-SCHEMA
```

See [`examples/drift-demo/`](examples/drift-demo/) for a runnable demo server and [`examples/github-actions/specwatch.yml`](examples/github-actions/specwatch.yml) for a GitHub Actions template. Set its `SPECWATCH_REV` repository variable to a reviewed full commit SHA and adapt its upstream service and test command. The runner needs read access to the source repository.

## Design Principles

- **Zero hot-path interference**: The proxy never validates, locks, or waits for queues on the HTTP response path; overload degrades gracefully via bounded capture budgets and drop counters.
- **Deterministic output**: Identical inputs always produce byte-identical reports, fingerprints (64-bit FNV-1a), and patches regardless of worker scheduling.
- **Zero C dependencies / zero network**: Pure Rust runtime (`flate2` `rust_backend`, `jsonschema` with `default-features = false`); remote references are never fetched. Building the tests and benchmarks needs a C compiler, because the dev-only Criterion dependency pulls in `alloca`; the released binary does not.
- **No silent skips**: Unsupported OpenAPI constructs, truncated bodies, and incomplete HAR entries are explicitly surfaced as findings.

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

## Documentation

| Document | Contents |
| --- | --- |
| [`AGENTS.md`](AGENTS.md) | Engineering principles (P1–P6), toolchain rules (MSRV 1.88, Edition 2024), module boundaries |
| [`NON_GOALS.md`](NON_GOALS.md) | Explicit MVP non-goals and permanent non-goals |
| [`docs/requirements.md`](docs/requirements.md) | Functional & non-functional requirements and acceptance criteria |
| [`docs/architecture.md`](docs/architecture.md) | Workspace layout, IR models, proxy pipeline, graceful shutdown |
| [`docs/cli-spec.md`](docs/cli-spec.md) | Subcommands, flags, env vars, size/duration parsers, exit codes, 4 output formats |
| [`docs/algorithms.md`](docs/algorithms.md) | YAML/SpanIndex, `$ref` resolution, 3.0→2020-12 normalization, trie router, join-semilattice |
| [`docs/rules.md`](docs/rules.md) | Full catalog of all 24 `SW-*` rules, negative-test downgrade rules, fingerprints |
| [`docs/report.schema.json`](docs/report.schema.json) | Formal JSON Schema (Draft 2020-12) for `--format json` |
| [`docs/ci-integration.md`](docs/ci-integration.md) | CI, release (`cargo-dist`), audit, and user GitHub Actions integration |

See the [source and crate release checks](docs/release-checklist.md) to verify a release candidate without publishing it.

## Benchmarks

- Micro-benchmarks: `cargo bench -p specwatch-core`
- End-to-end proxy overhead (Linux GNU target recommended; requires `oha` with `--worker-threads` and Python 3): `./bench/e2e.sh`. Runs three 30-second direct/proxy pairs at 10,000 requests/s over 64 HTTP/1.1 keep-alive connections, after warmup.
- The script reports each paired p99 difference and the median. It rejects runs with less than 99% of the requested rate, HTTP errors, or dropped/skipped verification. Use `STRICT=1 ./bench/e2e.sh` to fail when any pair misses the +1 ms goal. `RATE`, `ROUNDS`, `DURATION`, `CONCURRENCY`, `OHA_THREADS`, and `WARMUP` can be adjusted for diagnostics; report changes alongside results.

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE))
- MIT License ([`LICENSE-MIT`](LICENSE-MIT))

at your option.
