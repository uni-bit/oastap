//! Pure synchronous contract verification engine, 24-rule catalog, and FNV-1a fingerprinting.

pub mod engine;
pub mod finding;
pub mod rules;

pub use engine::{CheckOptions, CheckOutcome, Engine, ObservedResponseJson};
pub use finding::{
    ExchangeRef, Finding, FindingLocation, MessagePart, OperationRef, compute_fingerprint,
};
pub use rules::{RuleId, RuleMeta, Severity};
