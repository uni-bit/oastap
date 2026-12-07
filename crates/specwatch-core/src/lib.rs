//! Core synchronous library for `specwatch`.
//!
//! This crate intentionally excludes async runtimes and HTTP server/client I/O
//! (`tokio`, `hyper`, `hyper-util`, `flume`) so that parsing, normalization,
//! routing, schema validation, type inference, and patch generation remain pure
//! and deterministic.

pub mod aggregate;
pub mod check;
pub mod coverage;
pub mod infer;
pub mod patch;
pub mod pointer;
pub mod report;
pub mod router;
pub mod schema;
pub mod source;
pub mod spec;
pub mod traffic;

/// Crate version string from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_is_non_empty() {
        assert!(!VERSION.is_empty());
    }
}
