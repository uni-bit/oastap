# Contributing to specwatch

Thank you for your interest in contributing to `specwatch`!

## Prerequisites

- **Rust 1.88+** (Edition 2024; see [`rust-toolchain.toml`](rust-toolchain.toml))
- A C compiler is only needed when building dev benchmarks (`criterion` -> `alloca`); the release binary has zero C dependencies.

## Development Workflow

1. Fork the repository and create a branch from `main`.
2. Make your changes with tests covering new behavior or bug fixes.
3. Run the local verification checks before opening a pull request:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

If you modify workspace dependencies or `Cargo.toml`, also verify dependency policies if `cargo-deny` is installed:

```bash
cargo deny check
```

## Architecture & Guidelines

Before making non-trivial changes, please review:

- [`NON_GOALS.md`](NON_GOALS.md) — Explicit scope boundaries *(Japanese)*
- [`docs/architecture.md`](docs/architecture.md) — Workspace and module boundaries *(Japanese)*
- [`AGENTS.md`](AGENTS.md) — Engineering principles (P1–P6), MSRV, and determinism rules *(Japanese)*

### Key Invariants

- **No `.unwrap()` / `.expect()` in production code** (`crates/*/src` outside tests).
- **Deterministic outputs** — Reports, fingerprints, and patches must be byte-identical for identical inputs.
- **Zero C dependencies / zero network access** in the released binary (`deny.toml` enforces banned crates).

## Reporting Issues

- For bugs, include your `specwatch --version`, OS, and a minimal OpenAPI spec + HAR snippet if possible.
- For security issues, see [`SECURITY.md`](SECURITY.md) instead of opening a public issue.

## License

By contributing, you agree that your contributions will be dual-licensed under **MIT OR Apache-2.0**, matching the repository license.
