# Changelog

All notable changes to `specwatch` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-10

### Added

- **OpenAPI 3.0 & 3.1 native contract verification** (`specwatch verify`) against offline HAR 1.2 captures with JSON Schema Draft 2020-12 compilation, `readOnly` / `writeOnly` directional views, and automatic negative-test (`4xx`) downgrading.
- **Transparent HTTP/1.1 reverse proxy** (`specwatch proxy`) with zero hot-path interference, bounded capture budgets, graceful shutdown, and `--export-env` child process wrapping.
- **Traffic-driven minimal spec patching** (`specwatch patch`) emitting RFC 6902 JSON Patch or comment-preserving Unified YAML Diff (`--patch-format diff`, `--check`, `--write`).
- **Operation & response coverage reporting** (`specwatch coverage`, `--min-coverage`, `--min-response-coverage`) and built-in rule documentation (`specwatch explain`, 24 `SW-*` rules).
- **Deterministic multi-format reporting**: Terminal (`miette` source snippets), JSON (`schema_version: "1"`), SARIF 2.1.0, and Markdown (`$GITHUB_STEP_SUMMARY`).
- **Shell completions** (`specwatch completions`) and runnable drift demo (`examples/drift-demo/`).
