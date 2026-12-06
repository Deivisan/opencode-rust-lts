//! Bounds on what one built-in may build (the timeout only fires between interpreter steps).

use super::errors::{range_error, JsResult};

/// Longest string a built-in or operator may produce.
pub const MAX_STRING_LENGTH: usize = 1 << 24;
/// Longest array a built-in may create or grow to.
pub const MAX_ARRAY_LENGTH: usize = 10_000_000;
/// Most promises that may be pending at once.
pub const MAX_PENDING_PROMISES: usize = 10_000;
/// Deepest nesting a value may have when it crosses to or from the host, or `JSON.stringify` copies it: Code Mode's
/// `limits.maxValueDepth` (2.4.5, psychoscript's most; real JSON such as accessibility trees nests past its default of
/// 32). The walk for a result holding a promise or a `toJSON`, and `JSON.stringify` with a replacer, allow
/// max(100, this).
pub const MAX_VALUE_DEPTH: usize = 256;
/// Deepest program call nesting.
pub const MAX_CALL_DEPTH: usize = 10_000;

pub fn check_string_length(length: usize) -> JsResult<()> {
    if length > MAX_STRING_LENGTH {
        return Err(range_error("Invalid string length"));
    }
    Ok(())
}

pub fn check_array_length(length: f64) -> JsResult<()> {
    if length > MAX_ARRAY_LENGTH as f64 {
        return Err(range_error("Invalid array length"));
    }
    Ok(())
}
