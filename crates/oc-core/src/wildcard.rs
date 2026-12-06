//! `core/src/util/wildcard.ts`

pub fn to_regex(pattern: &str) -> regex::Regex {
    to_regex_case(pattern, cfg!(windows))
}

/// [`to_regex`] that ignores case exactly when `ignore_case` (2.4.5: the flag overrides the Windows default).
pub fn to_regex_case(pattern: &str, ignore_case: bool) -> regex::Regex {
    let mut escaped = String::with_capacity(pattern.len() * 2);
    for ch in pattern.replace('\\', "/").chars() {
        match ch {
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            '*' => escaped.push_str(".*"),
            '?' => escaped.push('.'),
            c => escaped.push_str(&regex::escape(&c.to_string())),
        }
    }
    if let Some(stripped) = escaped.strip_suffix(" .*") {
        escaped = format!("{stripped}( .*)?");
    }
    let flags = if ignore_case { "(?si)" } else { "(?s)" };
    regex::Regex::new(&format!("{flags}^{escaped}$")).unwrap_or_else(|_| regex::Regex::new("$^").unwrap())
}

pub fn matches(input: &str, pattern: &str) -> bool {
    matches_case(input, pattern, cfg!(windows))
}

/// `Wildcard.match(input, pattern, ignoreCase)`: Windows matches without case by default; `ignore_case` overrides
/// that per call (macOS file rules, or Linux sandboxes on Windows; 2.4.5).
pub fn matches_case(input: &str, pattern: &str, ignore_case: bool) -> bool {
    to_regex_case(pattern, ignore_case).is_match(&input.replace('\\', "/"))
}

#[cfg(test)]
mod tests {
    use super::matches;
    #[test]
    fn basics() {
        assert!(matches("read", "*"));
        assert!(matches("/a/b.env", "*.env"));
        assert!(!matches("/a/b.env.example", "*.env"));
        assert!(matches("git status", "git *"));
        assert!(matches("git", "git *"));
        assert!(matches("a.b", "a?b"));
        assert!(!matches("axb", "a.b"));
    }
}
