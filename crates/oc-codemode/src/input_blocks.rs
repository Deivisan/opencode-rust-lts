//! Raw text input blocks (`// @input: name <<'TAG'` … `TAG`), and preparing a program to run. Port of
//! `packages/core/src/codemode/input-blocks.ts` and `CodeModeTool.prepare` (2.4.5, #67579, #68369, #67627).

use crate::codemode::compile;
use crate::interp::errors::{format_location, Diagnostic, DiagnosticKind, Location};
use crate::number::is_js_whitespace;

/// A program with its input blocks taken out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    /// The program, each block replaced by empty lines so line numbers in errors still match the source.
    pub code: String,
    /// The blocks' text by name, in order; `None` without blocks, so a program without any sees no `inputs`.
    pub inputs: Option<Vec<(String, String)>>,
    /// A program line equal to a block's tag: if the program fails to parse, that block may have ended there early.
    pub collision: Option<Collision>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Collision {
    pub line: usize,
    pub opener: usize,
}

/// A program ready to run: its code without the blocks, which parses, and the blocks' text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub code: String,
    pub inputs: Option<Vec<(String, String)>>,
}

impl Prepared {
    /// The `inputs` binding as a JSON object, when the program has blocks.
    pub fn inputs_value(&self) -> Option<serde_json::Value> {
        self.inputs.as_ref().map(|inputs| {
            serde_json::Value::Object(inputs.iter().map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone()))).collect())
        })
    }
}

fn is_ws(c: char) -> bool {
    (c as u32) < 0x10000 && is_js_whitespace(c as u16)
}

fn trim_start(s: &str) -> &str {
    s.trim_start_matches(is_ws)
}

fn ident(s: &str) -> Option<(&str, &str)> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    let end = chars.find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '$')).map(|(i, _)| i).unwrap_or(s.len());
    Some((&s[..end], &s[end..]))
}

/// `/^\s*\/\/\s*@input:\s*([A-Za-z_$][\w$]*)\s*<<\s*(['"]?)([A-Za-z_$][\w$]*)\2\s*$/`: lenient about spacing and the
/// tag's quotes, as shell heredocs are, since a near miss would otherwise run its text as code.
fn opener(line: &str) -> Option<(&str, &str)> {
    let rest = trim_start(line).strip_prefix("//")?;
    let rest = trim_start(rest).strip_prefix("@input:")?;
    let (name, rest) = ident(trim_start(rest))?;
    let rest = trim_start(rest).strip_prefix("<<")?;
    let rest = trim_start(rest);
    let (quote, rest) = match rest.chars().next() {
        Some(q @ ('\'' | '"')) => (Some(q), &rest[1..]),
        _ => (None, rest),
    };
    let (tag, mut rest) = ident(rest)?;
    if let Some(q) = quote {
        rest = rest.strip_prefix(q)?;
    }
    rest.chars().all(is_ws).then_some((name, tag))
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn diagnostic(line: usize, message: String) -> Diagnostic {
    let location = Location { line: line as u32, column: 1 };
    Diagnostic {
        kind: DiagnosticKind::ParseError,
        message: format!("SyntaxError: {message}{}", format_location(Some(location))),
        location: Some(location),
        suggestions: None,
    }
}

/// Removes `// @input: <name> <<'TAG'` ... `TAG` blocks from a program and returns their text by name. A block's text
/// runs up to the first line equal to its tag. Blocks may stand anywhere; once program code has started, an opener
/// without a closing line is a plain comment.
pub fn parse(source: &str) -> Result<Parsed, Diagnostic> {
    let lines: Vec<&str> = source.split('\n').collect();
    let mut inputs: Vec<(String, String)> = Vec::new();
    let mut openers: Vec<(&str, usize)> = Vec::new();
    let mut program: Vec<&str> = Vec::new();
    let mut started = false;
    let mut index = 0;
    while index < lines.len() {
        let matched = opener(strip_cr(lines[index]));
        let close = matched.and_then(|(_, tag)| (index + 1..lines.len()).find(|&at| strip_cr(lines[at]) == tag));
        let (name, tag) = match (matched, close) {
            (Some(m), Some(_)) => m,
            (Some(m), None) if !started => m,
            _ => {
                if !lines[index].trim_matches(is_ws).is_empty() {
                    started = true;
                }
                program.push(lines[index]);
                index += 1;
                continue;
            }
        };
        if inputs.iter().any(|(n, _)| n == name) {
            return Err(diagnostic(index + 1, format!("duplicate input block name \"{name}\"")));
        }
        let Some(close) = close else {
            return Err(diagnostic(index + 1, format!("input block \"{name}\" has no closing {tag} line")));
        };
        // The last body line's \r belongs to the line break before the closing tag.
        inputs.push((name.to_string(), strip_cr(&lines[index + 1..close].join("\n")).to_string()));
        openers.push((tag, index));
        program.extend(std::iter::repeat_n("", close - index + 1));
        index = close + 1;
    }
    let collision = program.iter().enumerate().find_map(|(index, line)| {
        openers
            .iter()
            .rev()
            .find(|(tag, at)| *tag == strip_cr(line) && *at < index)
            .map(|(_, at)| Collision { line: index + 1, opener: at + 1 })
    });
    Ok(Parsed { code: program.join("\n"), inputs: (!inputs.is_empty()).then_some(inputs), collision })
}

/// A program's parse failure, with a hint when an input block may have ended early. The hint goes after the error's
/// text and before its `    at <program>:line:col` line, when it has one.
pub fn explain(parsed: &Parsed, error: Diagnostic) -> Diagnostic {
    let Some(collision) = parsed.collision.filter(|_| error.kind == DiagnosticKind::ParseError) else { return error };
    let (text, stack) = match error.message.find("\n    at ") {
        Some(at) => error.message.split_at(at),
        None => (error.message.as_str(), ""),
    };
    let message = format!(
        "{text}{} Line {line} equals the tag of the input block opened at line {opener}; if the block ended early before line {line}, pick a tag the text doesn't contain.{stack}",
        if text.ends_with('.') { "" } else { "." },
        line = collision.line,
        opener = collision.opener,
    );
    Diagnostic { message, ..error }
}

/// `CodeModeTool.prepare(code)`: the program `code` runs, its input blocks taken out and the rest checked to compile,
/// or the diagnostic it fails with before running.
pub fn prepare(code: &str) -> Result<Prepared, Diagnostic> {
    let blocks = parse(code)?;
    compile(&blocks.code).map_err(|error| explain(&blocks, error))?;
    Ok(Prepared { code: blocks.code, inputs: blocks.inputs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openers_are_lenient_about_spacing_and_quotes() {
        assert_eq!(opener("// @input: a <<'EOF'"), Some(("a", "EOF")));
        assert_eq!(opener("//@input:tight<<'EOF'"), Some(("tight", "EOF")));
        assert_eq!(opener("  // @input: b <<EOF  "), Some(("b", "EOF")));
        assert_eq!(opener("// @input: c << \"EOF\""), Some(("c", "EOF")));
        assert_eq!(opener("// @input: d <<'EOF"), None);
        assert_eq!(opener("// @input: d <<EOF'"), None);
        assert_eq!(opener("// @input: d <<'EOF\""), None);
        assert_eq!(opener("// @input: 1d <<EOF"), None);
        assert_eq!(opener("// input: d <<EOF"), None);
    }

    // codemode-input-blocks.test.ts (2.4.5)
    fn parsed() -> Parsed {
        parse(&["// @input: script <<'EOF'", "cat <<EOF", "EOF", "echo done", "EOF"].join("\n")).unwrap()
    }
    const HINT: &str = "Line 5 equals the tag of the input block opened at line 1; if the block ended early before line 5, pick a tag the text doesn't contain.";

    #[test]
    fn puts_the_hint_before_the_stack_line_a_syntax_error_ends_with() {
        let error = Diagnostic {
            kind: DiagnosticKind::ParseError,
            message: "SyntaxError: Unexpected token. Code must be plain JavaScript written as a program body.\n    at <program>:4:6".into(),
            location: Some(Location { line: 4, column: 6 }),
            suggestions: None,
        };
        assert_eq!(
            explain(&parsed(), error).message,
            format!("SyntaxError: Unexpected token. Code must be plain JavaScript written as a program body. {HINT}\n    at <program>:4:6")
        );
    }

    #[test]
    fn appends_the_hint_to_a_message_with_no_stack_line() {
        let error = Diagnostic::new(DiagnosticKind::ParseError, "SyntaxError: Unexpected token");
        assert_eq!(explain(&parsed(), error).message, format!("SyntaxError: Unexpected token. {HINT}"));
    }

    #[test]
    fn only_parse_errors_get_the_hint() {
        let error = Diagnostic::new(DiagnosticKind::ExecutionFailure, "Error: x");
        assert_eq!(explain(&parsed(), error.clone()), error);
    }
}
