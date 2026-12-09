//! Specification-independent HTTP traffic representation, HAR 1.2 parser,
//! `Content-Encoding` decoding, and parameter coercion utilities.

pub mod decode;
pub mod exchange;
pub mod har;
pub mod har_write;
pub mod params;

pub use decode::{DecodeError, decode_body};
pub use exchange::{
    CapturedBody, Exchange, ExchangeOrigin, HarIssue, RequestRecord, ResponseRecord, TruncateReason,
};
pub use har::{HarError, HarReadOptions, HarReadResult, read_har_file, read_har_reader};
pub use har_write::{DEFAULT_REDACTED_HEADERS, HarEntryTiming, HarWriter, REDACTED};
pub use params::{
    CoerceError, CoerceType, coerce_param_value, decode_query_component, parse_query_params,
    parse_raw_query_params, split_delimited,
};
