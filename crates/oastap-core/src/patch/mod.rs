//! RFC 6902 patch operations and their rendering: JSON Patch, comment-preserving YAML edits,
//! and Unified Diff.

pub mod diff;
pub mod emit;
pub mod ops;
pub mod yaml_edit;

pub use diff::unified_diff;
pub use ops::{ApplyError, PatchOp, apply, to_json_patch};
pub use yaml_edit::{EditError, TextEdit, edit_yaml};
