//! OpenAPI path template parsing and prioritized segment-trie router.

pub mod template;
pub mod trie;

pub use template::{PathTemplate, RouteShapeKey, Segment};
pub use trie::{
    InvalidPathEncoding, RouteMatch, RouteOutcome, Router, decode_path_segment,
    normalize_request_path, raw_path_param_value,
};
