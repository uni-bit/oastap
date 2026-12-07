//! Cycle-tolerant JSON Schema graph arena, pre-compiled `ValidatorSet`,
//! `instance_pointer -> spec_pointer` reverse locator, and `readOnly`/`writeOnly` walker.

pub mod annotate;
pub mod arena;
pub mod compile;
pub mod locate;

pub use annotate::{AnnotationHit, AnnotationKind, BranchMatcher, find_annotated_properties};
pub use arena::{AdditionalProperties, SchemaArena, SchemaId, SchemaNode};
pub use compile::{SchemaView, ValidatorKey, ValidatorSet};
pub use locate::locate_spec_pointer;
