//! Traffic-driven type inference: the [`Shape`] join-semilattice, the [`ShapeStore`] of observed
//! responses, and drift extraction into RFC 6902 patches.

pub mod drift;
pub mod observe;
pub mod shape;

pub use drift::{
    DriftKind, DriftOptions, DriftReport, NullableStyle, SkipReason, Skipped, diff, locate_raw,
    raw_document,
};
pub use observe::{BodyEntry, SampleCounts, ShapeEntry, ShapeKey, ShapeStore};
pub use shape::{MAX_TRACKED_PROPERTIES, ObjectShape, Shape, TypeMask, is_integral};
