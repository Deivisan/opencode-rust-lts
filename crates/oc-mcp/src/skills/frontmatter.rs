//! The `SKILL.md` frontmatter reader of MCP Skills (SEP-2640), as `@modelcontextprotocol/core-internal` 2.4.0's
//! `ext/skills/frontmatter.ts` reads it: the YAML subset real skills use (block mappings and sequences; plain, quoted
//! and block scalars; one-line flow collections; comments) with YAML 1.2 core-schema typing. Anything outside the
//! subset fails instead of being read differently from a full YAML parser.

use serde_json::{Map, Value};

/// Why a frontmatter could not be read (`FrontmatterError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterError(pub String);

impl std::fmt::Display for FrontmatterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn error(message: impl Into<String>, line: Option<usize>) -> FrontmatterError {
    let message = message.into();
    FrontmatterError(match line {
        Some(line) => format!("line {line}: {message}"),
        None => message,
    })
}

type Result<T> = std::result::Result<T, FrontmatterError>;

const MAX_DEPTH: usize = 32;
const TAB_INDENT: &str = "tabs cannot be used for indentation";
const UNCLOSED_QUOTE: &str = "a quoted value must close on the same line (multi-line quoted values are not supported)";
const UNCLOSED_FLOW: &str = "a flow collection must close on the same line";

/// A JavaScript line terminator, which `$` and `^` match around under the `m` flag.
fn line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `splitFrontmatter`: the YAML between the opening and closing `---` lines (LF line endings), and the markdown after.
pub fn split_frontmatter(markdown: &str) -> Result<(String, String)> {
    let mut text = markdown.replace("\r\n", "\n");
    if text.starts_with('\u{FEFF}') {
        text = text['\u{FEFF}'.len_utf8()..].to_string();
    }
    let Some(rest) = text.strip_prefix("---\n") else {
        return Err(error("SKILL.md must begin with a \"---\" line", Some(1)));
    };
    // `/^---[\t ]*$/m`: the first line of `rest` that is `---` and trailing blanks.
    let mut start = 0;
    let mut close = None;
    loop {
        let end = rest[start..].find(line_terminator).map(|i| start + i).unwrap_or(rest.len());
        let line = &rest[start..end];
        if let Some(tail) = line.strip_prefix("---")
            && tail.chars().all(|c| c == ' ' || c == '\t')
        {
            close = Some((start, end));
            break;
        }
        if end >= rest.len() {
            break;
        }
        start = end + rest[end..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    let Some((at, end)) = close else { return Err(error("frontmatter has no closing \"---\" line", None)) };
    let mut body = &rest[end..];
    if let Some(stripped) = body.strip_prefix('\n') {
        body = stripped;
    }
    Ok((rest[..at].to_string(), body.to_string()))
}

/// `parseSkillMarkdown`: splits and parses `SKILL.md`. Line numbers in errors count from the file's first line.
pub fn parse_skill_markdown(markdown: &str) -> Result<(Map<String, Value>, String)> {
    let (yaml, body) = split_frontmatter(markdown)?;
    Ok((parse_frontmatter_yaml(&yaml, 2)?, body))
}

/// `parseFrontmatterYaml`: frontmatter YAML as a JSON object. `first_line` numbers the first YAML line in errors.
pub fn parse_frontmatter_yaml(yaml: &str, first_line: usize) -> Result<Map<String, Value>> {
    let mut raws: Vec<&str> = yaml.split('\n').collect();
    if raws.last() == Some(&"") {
        raws.pop();
    }
    let lines = raws
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            let raw: Vec<char> = raw.chars().collect();
            let indent = raw.iter().take_while(|c| **c == ' ').count();
            Line { no: first_line + index, indent, text: trim_white_start(&raw).to_vec(), raw }
        })
        .collect();
    Parser { lines, index: 0 }.parse_document()
}

#[derive(Clone)]
struct Line {
    no: usize,
    /// Leading spaces only: a tab ends the indentation.
    indent: usize,
    /// The line after its leading spaces and tabs.
    text: Vec<char>,
    raw: Vec<char>,
}

fn is_skippable(line: &Line) -> bool {
    line.text.is_empty() || line.text[0] == '#'
}

fn is_tab_indented(line: &Line) -> bool {
    line.raw.get(line.indent) == Some(&'\t')
}

/// `/^-(?:[\t ]|$)/`.
fn is_sequence_item(text: &[char]) -> bool {
    text.first() == Some(&'-') && matches!(text.get(1), None | Some(' ' | '\t'))
}

fn skip_spaces(text: &[char], index: usize) -> usize {
    let mut position = index;
    while matches!(text.get(position), Some(' ' | '\t')) {
        position += 1;
    }
    position
}

fn trim_white_start(text: &[char]) -> &[char] {
    &text[skip_spaces(text, 0).min(text.len())..]
}

fn trim_white_end(text: &[char]) -> &[char] {
    let mut end = text.len();
    while end > 0 && matches!(text[end - 1], ' ' | '\t') {
        end -= 1;
    }
    &text[..end]
}

fn string(text: &[char]) -> String {
    text.iter().collect()
}

/// `/[\t ]#/`: where a comment starts.
fn comment_at(text: &[char]) -> Option<usize> {
    (1..text.len()).find(|&i| text[i] == '#' && matches!(text[i - 1], ' ' | '\t')).map(|i| i - 1)
}

struct Parser {
    lines: Vec<Line>,
    index: usize,
}

impl Parser {
    fn parse_document(&mut self) -> Result<Map<String, Value>> {
        let Some(first) = self.peek()? else { return Ok(Map::new()) };
        // YAML drops a BOM before the first content, so reading it into the first key would differ: fail closed.
        if first.text.first() == Some(&'\u{FEFF}') {
            return Err(error("a byte order mark inside the frontmatter is not supported", Some(first.no)));
        }
        if is_sequence_item(&first.text) || match_key(&first.text, first.no)?.is_none() {
            return Err(error("frontmatter must be a mapping of keys to values", Some(first.no)));
        }
        let map = self.parse_mapping(first.indent, 0)?;
        if let Some(extra) = self.peek()? {
            return Err(error("unexpected content", Some(extra.no)));
        }
        Ok(map)
    }

    fn peek(&mut self) -> Result<Option<Line>> {
        while self.index < self.lines.len() && is_skippable(&self.lines[self.index]) {
            self.index += 1;
        }
        let Some(line) = self.lines.get(self.index) else { return Ok(None) };
        if is_tab_indented(line) {
            return Err(error(TAB_INDENT, Some(line.no)));
        }
        Ok(Some(line.clone()))
    }

    fn current_no(&self) -> Option<usize> {
        self.lines.get(self.index).map(|l| l.no)
    }

    fn parse_mapping(&mut self, indent: usize, depth: usize) -> Result<Map<String, Value>> {
        assert_depth(depth, self.current_no())?;
        let mut map = Map::new();
        while let Some(line) = self.peek()? {
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return Err(error("unexpected indentation", Some(line.no)));
            }
            if is_sequence_item(&line.text) {
                break;
            }
            let Some((key, rest)) = match_key(&line.text, line.no)? else {
                return Err(error("expected \"key: value\"", Some(line.no)));
            };
            if map.contains_key(&key) {
                return Err(error(format!("duplicate key \"{key}\""), Some(line.no)));
            }
            self.index += 1;
            let value = self.parse_value(&rest, &line, indent, depth + 1, true)?;
            map.insert(key, value);
        }
        Ok(map)
    }

    fn parse_sequence(&mut self, indent: usize, depth: usize) -> Result<Vec<Value>> {
        assert_depth(depth, self.current_no())?;
        let mut items = Vec::new();
        while let Some(line) = self.peek()? {
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return Err(error("unexpected indentation", Some(line.no)));
            }
            if !is_sequence_item(&line.text) {
                break;
            }
            let after = &line.text[1..];
            let rest = trim_white_start(after);
            let column = line.indent + 1 + (after.len() - rest.len());
            if !rest.is_empty() && rest[0] != '#' && (is_sequence_item(rest) || match_key(rest, line.no)?.is_some()) {
                // `- key: value` or `- - item`: the item is a block node that starts at `column`.
                let spaces = after.iter().take_while(|c| **c == ' ').count();
                if after.get(spaces) == Some(&'\t') {
                    return Err(error(TAB_INDENT, Some(line.no)));
                }
                let nested = is_sequence_item(rest);
                self.lines[self.index] = Line { indent: column, text: rest.to_vec(), ..line.clone() };
                items.push(if nested {
                    Value::Array(self.parse_sequence(column, depth + 1)?)
                } else {
                    Value::Object(self.parse_mapping(column, depth + 1)?)
                });
                continue;
            }
            self.index += 1;
            let rest = rest.to_vec();
            items.push(self.parse_value(&rest, &line, indent, depth + 1, false)?);
        }
        Ok(items)
    }

    fn parse_value(&mut self, rest: &[char], line: &Line, parent_indent: usize, depth: usize, compact: bool) -> Result<Value> {
        if rest.is_empty() || rest[0] == '#' {
            let next = self.peek()?;
            if let Some(next) = &next
                && next.indent > parent_indent
            {
                return self.parse_indented(parent_indent, depth);
            }
            if compact
                && let Some(next) = &next
                && next.indent == parent_indent
                && is_sequence_item(&next.text)
            {
                return Ok(Value::Array(self.parse_sequence(parent_indent, depth)?));
            }
            return Ok(Value::Null);
        }
        let first = rest[0];
        if first == '|' || first == '>' {
            return self.parse_block_scalar(rest, line, parent_indent).map(Value::String);
        }
        if first == '"' || first == '\'' {
            let (value, end) = read_quoted(rest, 0, line.no)?;
            expect_only_comment(&rest[end..], line.no)?;
            return Ok(Value::String(value));
        }
        if first == '[' || first == '{' {
            let (value, end) = read_flow(rest, 0, line.no, depth)?;
            expect_only_comment(&rest[end..], line.no)?;
            return Ok(value);
        }
        if "&*!".contains(first) {
            return Err(error("anchors, aliases and tags are not supported", Some(line.no)));
        }
        if "%@`,]}".contains(first) {
            return Err(error(format!("\"{first}\" cannot start a plain value; quote it"), Some(line.no)));
        }
        if is_sequence_item(rest) || (rest[0] == '?' && matches!(rest.get(1), None | Some(' ' | '\t'))) {
            return Err(error("a nested collection must start on its own line", Some(line.no)));
        }
        self.parse_plain(rest, line, parent_indent)
    }

    fn parse_indented(&mut self, parent_indent: usize, depth: usize) -> Result<Value> {
        let line = self.peek()?.expect("an indented line");
        if is_sequence_item(&line.text) {
            return Ok(Value::Array(self.parse_sequence(line.indent, depth)?));
        }
        if match_key(&line.text, line.no)?.is_some() {
            return Ok(Value::Object(self.parse_mapping(line.indent, depth)?));
        }
        self.index += 1;
        let text = line.text.clone();
        self.parse_value(&text, &line, parent_indent, depth, false)
    }

    fn parse_plain(&mut self, first: &[char], line: &Line, parent_indent: usize) -> Result<Value> {
        let mut value = strip_comment(first);
        assert_plain(&value, line.no)?;
        let mut commented = comment_at(first).is_some();
        let mut blanks = 0;
        while self.index < self.lines.len() {
            let next = self.lines[self.index].clone();
            if next.text.is_empty() {
                blanks += 1;
                self.index += 1;
                continue;
            }
            if next.indent <= parent_indent || next.text[0] == '#' {
                break;
            }
            if is_tab_indented(&next) {
                return Err(error(TAB_INDENT, Some(next.no)));
            }
            if commented {
                return Err(error("a comment ends a plain value; quote a value that continues past it", Some(next.no)));
            }
            let part = strip_comment(&next.text);
            assert_plain(&part, next.no)?;
            commented = comment_at(&next.text).is_some();
            if blanks > 0 {
                value.extend(std::iter::repeat_n('\n', blanks));
            } else {
                value.push(' ');
            }
            value.extend(part);
            blanks = 0;
            self.index += 1;
        }
        resolve_plain(&string(&value), line.no)
    }

    fn parse_block_scalar(&mut self, header: &[char], line: &Line, parent_indent: usize) -> Result<String> {
        // `/^([>|])([+-]?)(?:[\t ]+#.*)?[\t ]*$/`
        let folded = header[0] == '>';
        let mut at = 1;
        let chomping = match header.get(1) {
            Some(c @ ('+' | '-')) => {
                at = 2;
                Some(*c)
            }
            _ => None,
        };
        let tail = &header[at..];
        let blank = skip_spaces(tail, 0);
        let valid = blank == tail.len() || (blank > 0 && tail[blank] == '#');
        if !valid {
            // `/^[>|][+-]?\d|^[>|]\d/`
            let indicator = tail.first().is_some_and(char::is_ascii_digit);
            return Err(error(
                if indicator { "block scalar indentation indicators are not supported" } else { "invalid block scalar header" },
                Some(line.no),
            ));
        }
        let mut contents: Vec<String> = Vec::new();
        let mut content_indent: Option<usize> = None;
        let mut leading_width = 0;
        while self.index < self.lines.len() {
            let next = &self.lines[self.index];
            let spaces_only = next.indent == next.raw.len();
            if content_indent.is_none() && !spaces_only && next.indent > parent_indent {
                content_indent = Some(next.indent);
                if leading_width > next.indent {
                    return Err(error("a leading blank line is indented more than the block scalar content", Some(next.no)));
                }
            }
            match content_indent {
                Some(indent) if next.indent >= indent => contents.push(string(&next.raw[indent..])),
                _ if spaces_only => {
                    if content_indent.is_none() {
                        leading_width = leading_width.max(next.indent);
                    }
                    contents.push(String::new());
                }
                _ if is_tab_indented(next) => return Err(error(TAB_INDENT, Some(next.no))),
                _ => break,
            }
            self.index += 1;
        }
        Ok(fold_block(&contents, folded, chomping))
    }
}

fn assert_depth(depth: usize, line: Option<usize>) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(error(format!("nesting deeper than {MAX_DEPTH} levels is not supported"), line));
    }
    Ok(())
}

/// `matchKey`: a `key: rest` line, `None` when the line isn't one.
fn match_key(text: &[char], no: usize) -> Result<Option<(String, Vec<char>)>> {
    let Some(&first) = text.first() else { return Ok(None) };
    if first == '"' || first == '\'' {
        let (value, end) = read_quoted(text, 0, no)?;
        let after = &text[end..];
        if after == [':'] || (after.first() == Some(&':') && matches!(after.get(1), Some(' ' | '\t'))) {
            return Ok(Some((check_key(value, no)?, trim_white_start(&after[1..]).to_vec())));
        }
        return Ok(None);
    }
    if first == '?' {
        return Err(error("complex keys (\"?\") are not supported", Some(no)));
    }
    if "[]{}&*!|>%@`#,".contains(first) {
        return Ok(None);
    }
    for index in 0..text.len() {
        let c = text[index];
        let previous = if index > 0 { Some(text[index - 1]) } else { None };
        if c == '#' && matches!(previous, Some(' ' | '\t')) {
            return Ok(None);
        }
        if c == ':' && matches!(text.get(index + 1), None | Some(' ' | '\t')) {
            let key = trim_white_end(&text[..index]);
            if key.is_empty() {
                return Ok(None);
            }
            return Ok(Some((resolve_key(&string(key), no)?, trim_white_start(&text[index + 1..]).to_vec())));
        }
    }
    Ok(None)
}

fn check_key(key: String, no: usize) -> Result<String> {
    if key == "__proto__" {
        return Err(error("the key \"__proto__\" is not supported", Some(no)));
    }
    Ok(key)
}

fn resolve_key(raw: &str, no: usize) -> Result<String> {
    if !resolve_plain(raw, no)?.is_string() {
        return Err(error(format!("key \"{raw}\" must be a string; quote it"), Some(no)));
    }
    check_key(raw.to_string(), no)
}

/// `/:(?:[\t ]|$)/`.
fn assert_plain(text: &[char], no: usize) -> Result<()> {
    let found = text.iter().enumerate().any(|(i, c)| *c == ':' && matches!(text.get(i + 1), None | Some(' ' | '\t')));
    if found {
        return Err(error("a plain value cannot contain \": \"; quote the value", Some(no)));
    }
    Ok(())
}

fn strip_comment(text: &[char]) -> Vec<char> {
    let end = comment_at(text).unwrap_or(text.len());
    trim_white_end(&text[..end]).to_vec()
}

fn expect_only_comment(after: &[char], no: usize) -> Result<()> {
    let blank = skip_spaces(after, 0);
    if blank == after.len() || (blank > 0 && after[blank] == '#') {
        return Ok(());
    }
    Err(error("unexpected text after the value", Some(no)))
}

fn all(text: &str, f: impl Fn(char) -> bool) -> bool {
    !text.is_empty() && text.chars().all(f)
}

/// `/^[+-]?\d+$/`.
fn is_integer(text: &str) -> bool {
    all(text.strip_prefix(['+', '-']).unwrap_or(text), |c| c.is_ascii_digit())
}

/// `/^[+-]?(?:\.\d+|\d+(?:\.\d*)?)(?:[Ee][+-]?\d+)?$/`.
fn is_float(text: &str) -> bool {
    let text = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(i) => (&text[..i], Some(&text[i + 1..])),
        None => (text, None),
    };
    let mantissa_ok = match mantissa.split_once('.') {
        Some(("", fraction)) => all(fraction, |c| c.is_ascii_digit()),
        Some((whole, fraction)) => all(whole, |c| c.is_ascii_digit()) && fraction.chars().all(|c| c.is_ascii_digit()),
        None => all(mantissa, |c| c.is_ascii_digit()),
    };
    let exponent_ok = exponent.is_none_or(|e| all(e.strip_prefix(['+', '-']).unwrap_or(e), |c| c.is_ascii_digit()));
    mantissa_ok && exponent_ok
}

/// A JavaScript number as JSON: an integer when it is one exactly.
pub(crate) fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        serde_json::Number::from_f64(value).map(Value::Number).unwrap_or(Value::Null)
    }
}

/// `resolvePlain`: YAML 1.2 core-schema typing of a plain scalar.
fn resolve_plain(text: &str, no: usize) -> Result<Value> {
    if text.is_empty() || matches!(text, "~" | "null" | "Null" | "NULL") {
        return Ok(Value::Null);
    }
    if matches!(text, "true" | "True" | "TRUE") {
        return Ok(Value::Bool(true));
    }
    if matches!(text, "false" | "False" | "FALSE") {
        return Ok(Value::Bool(false));
    }
    let parsed = if is_integer(text) || is_float(text) {
        text.parse::<f64>().ok()
    } else if let Some(octal) = text.strip_prefix("0o").filter(|d| all(d, |c| ('0'..='7').contains(&c))) {
        Some(octal.chars().fold(0.0, |n, c| n * 8.0 + c.to_digit(8).unwrap_or(0) as f64))
    } else if let Some(hex) = text.strip_prefix("0x").filter(|d| all(d, |c| c.is_ascii_hexdigit())) {
        Some(hex.chars().fold(0.0, |n, c| n * 16.0 + c.to_digit(16).unwrap_or(0) as f64))
    } else if matches!(
        text,
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" | "-.inf" | "-.Inf" | "-.INF" | ".nan" | ".NaN" | ".NAN"
    ) {
        Some(f64::NAN)
    } else {
        None
    };
    match parsed {
        None => Ok(Value::String(text.to_string())),
        Some(n) if !n.is_finite() => Err(error(format!("\"{text}\" cannot be represented in JSON; quote it"), Some(no))),
        Some(n) => Ok(number(n)),
    }
}

fn simple_escape(code: char) -> Option<char> {
    Some(match code {
        '0' => '\0',
        'a' => '\u{7}',
        'b' => '\u{8}',
        't' | '\t' => '\t',
        'n' => '\n',
        'v' => '\u{B}',
        'f' => '\u{C}',
        'r' => '\r',
        'e' => '\u{1B}',
        ' ' => ' ',
        '"' => '"',
        '/' => '/',
        '\\' => '\\',
        'N' => '\u{85}',
        '_' => '\u{A0}',
        'L' => '\u{2028}',
        'P' => '\u{2029}',
        _ => return None,
    })
}

fn read_quoted(text: &[char], start: usize, no: usize) -> Result<(String, usize)> {
    let quote = text[start];
    let mut value = String::new();
    let mut index = start + 1;
    while index < text.len() {
        let c = text[index];
        if quote == '\'' {
            if c == '\'' {
                if text.get(index + 1) == Some(&'\'') {
                    value.push('\'');
                    index += 2;
                    continue;
                }
                return Ok((value, index + 1));
            }
            value.push(c);
            index += 1;
            continue;
        }
        if c == '"' {
            return Ok((value, index + 1));
        }
        if c == '\\' {
            let Some(&code) = text.get(index + 1) else { return Err(error(UNCLOSED_QUOTE, Some(no))) };
            if let Some(simple) = simple_escape(code) {
                value.push(simple);
                index += 2;
                continue;
            }
            let width = match code {
                'x' => 2,
                'u' => 4,
                'U' => 8,
                _ => return Err(error(format!("unknown escape \"\\{code}\""), Some(no))),
            };
            let hex = string(&text[(index + 2).min(text.len())..(index + 2 + width).min(text.len())]);
            let point = (hex.chars().count() == width && hex.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(&hex, 16).ok())
                .flatten()
                .filter(|p| *p <= 0x10_FFFF);
            let Some(point) = point else { return Err(error(format!("invalid escape \"\\{code}{hex}\""), Some(no))) };
            value.push(char::from_u32(point).unwrap_or('\u{FFFD}'));
            index += 2 + width;
            continue;
        }
        value.push(c);
        index += 1;
    }
    Err(error(UNCLOSED_QUOTE, Some(no)))
}

fn read_flow(text: &[char], start: usize, no: usize, depth: usize) -> Result<(Value, usize)> {
    assert_depth(depth, Some(no))?;
    let open = text[start];
    let close = if open == '[' { ']' } else { '}' };
    let mut list = Vec::new();
    let mut map = Map::new();
    let done = |list: Vec<Value>, map: Map<String, Value>| if open == '[' { Value::Array(list) } else { Value::Object(map) };
    let mut index = skip_spaces(text, start + 1);
    if text.get(index) == Some(&close) {
        return Ok((done(list, map), index + 1));
    }
    loop {
        if open == '[' {
            let (value, end) = read_flow_value(text, index, no, depth)?;
            list.push(value);
            index = skip_spaces(text, end);
        } else {
            let (key, end) = read_flow_key(text, index, no)?;
            let (value, end) = read_flow_value(text, end + 1, no, depth)?;
            if map.contains_key(&key) {
                return Err(error(format!("duplicate key \"{key}\""), Some(no)));
            }
            map.insert(key, value);
            index = skip_spaces(text, end);
        }
        match text.get(index) {
            Some(',') => {
                index = skip_spaces(text, index + 1);
                if text.get(index) == Some(&close) {
                    return Ok((done(list, map), index + 1));
                }
            }
            Some(c) if *c == close => return Ok((done(list, map), index + 1)),
            None => return Err(error(UNCLOSED_FLOW, Some(no))),
            Some(c) => return Err(error(format!("unexpected \"{c}\" in a flow collection"), Some(no))),
        }
    }
}

const FLOW_SEPARATORS: &str = " \t,[]{}";

fn flow_separator(c: Option<&char>) -> bool {
    FLOW_SEPARATORS.contains(*c.unwrap_or(&' '))
}

fn read_flow_key(text: &[char], start: usize, no: usize) -> Result<(String, usize)> {
    let index = skip_spaces(text, start);
    let Some(&c) = text.get(index) else { return Err(error(UNCLOSED_FLOW, Some(no))) };
    if c == '"' || c == '\'' {
        let (value, end) = read_quoted(text, index, no)?;
        let colon = skip_spaces(text, end);
        if text.get(colon) != Some(&':') {
            return Err(error("expected \": \" after a key in a flow mapping", Some(no)));
        }
        return Ok((check_key(value, no)?, colon));
    }
    if c == '[' || c == '{' {
        return Err(error("complex keys (flow collections as keys) are not supported", Some(no)));
    }
    assert_flow_plain_start(text, index, no)?;
    let end = scan_flow_plain(text, index);
    let raw = string(trim_white_end(&text[index..end]));
    if raw.is_empty() || text.get(end) != Some(&':') || !matches!(text.get(end + 1), Some(' ' | '\t')) {
        return Err(error("expected \"key: value\" in a flow mapping", Some(no)));
    }
    Ok((resolve_key(&raw, no)?, end))
}

fn assert_flow_plain_start(text: &[char], index: usize, no: usize) -> Result<()> {
    let c = text[index];
    if "&*!".contains(c) {
        return Err(error("anchors, aliases and tags are not supported", Some(no)));
    }
    if "|>%@`#".contains(c) || ("-?:".contains(c) && flow_separator(text.get(index + 1))) {
        return Err(error(format!("\"{c}\" cannot start a plain value in a flow collection; quote it"), Some(no)));
    }
    Ok(())
}

fn scan_flow_plain(text: &[char], index: usize) -> usize {
    let mut end = index;
    while end < text.len() {
        let c = text[end];
        if ",[]{}".contains(c) {
            break;
        }
        if c == '#' && end > 0 && matches!(text[end - 1], ' ' | '\t') {
            break;
        }
        if c == ':' && flow_separator(text.get(end + 1)) {
            break;
        }
        end += 1;
    }
    end
}

fn read_flow_value(text: &[char], start: usize, no: usize, depth: usize) -> Result<(Value, usize)> {
    let index = skip_spaces(text, start);
    let Some(&c) = text.get(index) else { return Err(error(UNCLOSED_FLOW, Some(no))) };
    if c == '[' || c == '{' {
        return read_flow(text, index, no, depth + 1);
    }
    if c == '"' || c == '\'' {
        let (value, end) = read_quoted(text, index, no)?;
        return Ok((Value::String(value), end));
    }
    assert_flow_plain_start(text, index, no)?;
    let end = scan_flow_plain(text, index);
    if text.get(end) == Some(&':') {
        return Err(error("mappings inside flow collections are not supported; quote the value", Some(no)));
    }
    let raw = string(trim_white_end(&text[index..end]));
    if raw.is_empty() {
        return Err(error("empty value in a flow collection", Some(no)));
    }
    Ok((resolve_plain(&raw, no)?, end))
}

/// Joins block scalar lines as YAML does (js-yaml's `readBlockScalar`).
fn fold_block(contents: &[String], folded: bool, chomping: Option<char>) -> String {
    let mut result = String::new();
    let mut empty_lines = 0;
    let mut did_read_content = false;
    let mut at_more_indented = false;
    let newlines = |n: usize| "\n".repeat(n);
    for content in contents {
        if content.is_empty() {
            empty_lines += 1;
            continue;
        }
        if folded {
            if content.starts_with(' ') || content.starts_with('\t') {
                at_more_indented = true;
                result += &newlines(if did_read_content { 1 + empty_lines } else { empty_lines });
            } else if at_more_indented {
                at_more_indented = false;
                result += &newlines(empty_lines + 1);
            } else if empty_lines == 0 {
                if did_read_content {
                    result.push(' ');
                }
            } else {
                result += &newlines(empty_lines);
            }
        } else {
            result += &newlines(if did_read_content { 1 + empty_lines } else { empty_lines });
        }
        result += content;
        did_read_content = true;
        empty_lines = 0;
    }
    match chomping {
        Some('+') => result += &newlines(if did_read_content { 1 + empty_lines } else { empty_lines }),
        None if did_read_content => result.push('\n'),
        _ => {}
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(yaml: &str) -> Result<Value> {
        parse_frontmatter_yaml(yaml, 2).map(Value::Object)
    }

    #[test]
    fn splits_and_parses_skill_markdown() {
        let (frontmatter, body) = parse_skill_markdown("\u{FEFF}---\r\nname: deploy\r\ndescription: Deploy the app\r\n---\r\n# Deploy\r\n").unwrap();
        assert_eq!(Value::Object(frontmatter), json!({"name": "deploy", "description": "Deploy the app"}));
        assert_eq!(body, "# Deploy\n");
        assert_eq!(split_frontmatter("name: x\n").unwrap_err().0, "line 1: SKILL.md must begin with a \"---\" line");
        assert_eq!(split_frontmatter("---\nname: x\n").unwrap_err().0, "frontmatter has no closing \"---\" line");
        assert_eq!(split_frontmatter("---\nname: x\n---  \nbody").unwrap(), ("name: x\n".into(), "body".into()));
    }

    #[test]
    fn types_scalars_as_yaml_core_schema() {
        assert_eq!(
            parse("a: 12\nb: 1.5\nc: true\nd: ~\ne: 0x1F\nf: 0o17\ng: 'it''s'\nh: \"tab\\tx\\u00e9\"\ni: plain text # note\nj:\n").unwrap(),
            json!({"a": 12, "b": 1.5, "c": true, "d": null, "e": 31, "f": 15, "g": "it's", "h": "tab\txé", "i": "plain text", "j": null})
        );
        assert_eq!(parse("a: .inf").unwrap_err().0, "line 2: \".inf\" cannot be represented in JSON; quote it");
        assert_eq!(parse("1: x").unwrap_err().0, "line 2: key \"1\" must be a string; quote it");
        assert_eq!(parse("- a").unwrap_err().0, "line 2: frontmatter must be a mapping of keys to values");
    }

    #[test]
    fn reads_collections_and_block_scalars() {
        assert_eq!(
            parse("metadata:\n  team: core\n  tier: \"1\"\ntags:\n- a\n- b\nflow: [1, two, {k: v}]\nmap: {x: 1}\n").unwrap(),
            json!({"metadata": {"team": "core", "tier": "1"}, "tags": ["a", "b"], "flow": [1, "two", {"k": "v"}], "map": {"x": 1}})
        );
        assert_eq!(parse("text: |\n  one\n  two\n\nnext: >-\n  a\n  b\n\n  c\n").unwrap(), json!({"text": "one\ntwo\n", "next": "a b\nc"}));
        assert_eq!(parse("list:\n  - name: a\n    x: 1\n  - - nested\n").unwrap(), json!({"list": [{"name": "a", "x": 1}, ["nested"]]}));
        assert_eq!(parse("long: one\n  two\n\n  three\n").unwrap(), json!({"long": "one two\nthree"}));
    }

    #[test]
    fn refuses_what_it_does_not_read() {
        let message = |yaml: &str| parse(yaml).unwrap_err().0;
        assert_eq!(message("a: &x 1"), "line 2: anchors, aliases and tags are not supported");
        assert_eq!(message("a: 1\na: 2"), "line 3: duplicate key \"a\"");
        assert_eq!(message("a: b: c"), "line 2: a plain value cannot contain \": \"; quote the value");
        assert_eq!(message("a:\n\t- x"), "line 3: tabs cannot be used for indentation");
        assert_eq!(message("a: |2\n  x"), "line 2: block scalar indentation indicators are not supported");
        assert_eq!(message("a: \"open"), format!("line 2: {UNCLOSED_QUOTE}"));
        assert_eq!(message("a: [1, 2"), format!("line 2: {UNCLOSED_FLOW}"));
        assert_eq!(message("__proto__: x"), "line 2: the key \"__proto__\" is not supported");
        assert_eq!(message("a: 1\n b: 2"), "line 3: a plain value cannot contain \": \"; quote the value");
        assert_eq!(message("a: x # c\n  y"), "line 3: a comment ends a plain value; quote a value that continues past it");
    }
}
