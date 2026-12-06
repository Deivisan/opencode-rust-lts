use crate::text::js_len;
use crate::types::LatexError;

pub const DEFAULT_MAX_SOURCE_LENGTH: usize = 100_000;
pub const DEFAULT_MAX_NESTING_DEPTH: usize = 256;

pub fn resolve_positive_integer(value: Option<i64>, fallback: usize, option_name: &str) -> Result<usize, LatexError> {
    match value {
        None => Ok(fallback),
        Some(v) if !(1..=9_007_199_254_740_991).contains(&v) => Err(LatexError::range(format!("{option_name} must be a positive safe integer"))),
        Some(v) => Ok(v as usize),
    }
}

pub fn assert_source_length(source: &str, maximum: usize, label: &str) -> Result<(), LatexError> {
    if js_len(source) > maximum {
        return Err(LatexError::parse(format!("{label} exceeds the {maximum}-character limit"), maximum));
    }
    Ok(())
}

pub fn assert_nesting_depth(source: &str, maximum: usize) -> Result<(), LatexError> {
    let mut depth = 0usize;
    let mut slash_run = 0usize;
    for (index, ch) in source.chars().enumerate() {
        if ch == '\\' {
            slash_run += 1;
            continue;
        }
        let escaped = slash_run % 2 == 1;
        slash_run = 0;
        if ch == '{' && !escaped {
            depth += 1;
            if depth > maximum {
                return Err(LatexError::parse(format!("LaTeX nesting exceeds the {maximum}-level limit"), index));
            }
        } else if ch == '}' && !escaped {
            depth = depth.saturating_sub(1);
        }
    }
    Ok(())
}
