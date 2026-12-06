//! The TeX parser (`parser.ts`).

use crate::limits::{DEFAULT_MAX_NESTING_DEPTH, DEFAULT_MAX_SOURCE_LENGTH, assert_nesting_depth, assert_source_length, resolve_positive_integer};
use crate::symbols;
use crate::text::{is_js_space, js_len};
use crate::types::*;
use std::collections::HashMap;

fn accent(name: &str) -> Option<AccentKind> {
    Some(match name {
        "hat" => AccentKind::Hat,
        "widehat" => AccentKind::Widehat,
        "bar" => AccentKind::Bar,
        "overline" => AccentKind::Overline,
        "underline" => AccentKind::Underline,
        "vec" => AccentKind::Vec,
        "tilde" | "widetilde" => AccentKind::Tilde,
        "dot" => AccentKind::Dot,
        "ddot" => AccentKind::Ddot,
        _ => return None,
    })
}

fn variant(name: &str) -> Option<MathVariant> {
    Some(match name {
        "mathrm" | "textrm" | "mathnormal" => MathVariant::Normal,
        "mathbf" | "boldsymbol" | "bm" => MathVariant::Bold,
        "mathit" => MathVariant::Italic,
        "mathsf" => MathVariant::Sans,
        "mathtt" => MathVariant::Monospace,
        "mathbb" => MathVariant::DoubleStruck,
        "mathcal" | "mathscr" => MathVariant::Script,
        "mathfrak" => MathVariant::Fraktur,
        _ => return None,
    })
}

fn is_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '@'
}

/// Parse `source` into a math tree (`parseLatex`).
pub fn parse_latex(source: &str, options: &ParseOptions) -> Result<MathNode, LatexError> {
    crate::deep(source, || parse(source, options))
}

pub(crate) fn parse(source: &str, options: &ParseOptions) -> Result<MathNode, LatexError> {
    let expanded = expand_latex_macros(source, options)?;
    let max_depth = resolve_positive_integer(options.max_depth, DEFAULT_MAX_NESTING_DEPTH, "maxDepth")?;
    Parser { source: expanded.chars().collect(), position: 0, depth: 0, strict: options.strict, max_depth }.parse()
}

/// `source` with the user macros expanded, within the length and nesting limits (`expandLatexMacros`).
pub fn expand_latex_macros(source: &str, options: &ParseOptions) -> Result<String, LatexError> {
    let max_source_length = resolve_positive_integer(options.max_source_length, DEFAULT_MAX_SOURCE_LENGTH, "maxSourceLength")?;
    let max_expanded_length = resolve_positive_integer(options.max_expanded_length, max_source_length, "maxExpandedLength")?;
    let max_expand = resolve_positive_integer(options.max_expand, 100, "maxExpand")?;
    let max_depth = resolve_positive_integer(options.max_depth, DEFAULT_MAX_NESTING_DEPTH, "maxDepth")?;
    assert_source_length(source, max_source_length, "LaTeX source")?;
    assert_nesting_depth(source, max_depth)?;
    let expanded = expand_macros(source, &options.macros, max_expand, max_expanded_length)?;
    if expanded != source {
        assert_nesting_depth(&expanded, max_depth)?;
    }
    Ok(expanded)
}

/// The commands of `source` as `/\\[A-Za-z@]+|\\./g` finds them: (byte start, byte end).
fn commands(source: &str) -> Vec<(usize, usize)> {
    let bytes: Vec<(usize, char)> = source.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].1 != '\\' || i + 1 >= bytes.len() {
            i += 1;
            continue;
        }
        let next = bytes[i + 1].1;
        if is_letter(next) {
            let mut j = i + 1;
            while j < bytes.len() && is_letter(bytes[j].1) {
                j += 1;
            }
            let end = bytes.get(j).map(|b| b.0).unwrap_or(source.len());
            out.push((bytes[i].0, end));
            i = j;
        } else if matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            i += 1;
        } else {
            let end = bytes.get(i + 2).map(|b| b.0).unwrap_or(source.len());
            out.push((bytes[i].0, end));
            i += 2;
        }
    }
    out
}

fn expand_macros(source: &str, macros: &HashMap<String, String>, max_expand: usize, max_expanded_length: usize) -> Result<String, LatexError> {
    assert_source_length(source, max_expanded_length, "Expanded LaTeX source")?;
    if macros.is_empty() {
        return Ok(source.to_string());
    }
    let mut result = source.to_string();
    for _ in 0..max_expand {
        let mut changed = false;
        let mut cursor = 0;
        let mut output_length = 0;
        let mut output = String::new();
        for (start, end) in commands(&result) {
            let command = &result[start..end];
            let Some(replacement) = macros.get(command).or_else(|| macros.get(&command[1..])) else { continue };
            let before = &result[cursor..start];
            append_within_limit(&mut output, before, output_length, max_expanded_length)?;
            output_length += js_len(before);
            append_within_limit(&mut output, replacement, output_length, max_expanded_length)?;
            output_length += js_len(replacement);
            cursor = end;
            changed = true;
        }
        if !changed {
            return Ok(result);
        }
        append_within_limit(&mut output, &result[cursor..], output_length, max_expanded_length)?;
        result = output;
    }
    Err(LatexError::parse(format!("Macro expansion exceeded {max_expand} passes"), 0))
}

fn append_within_limit(output: &mut String, value: &str, current_length: usize, maximum: usize) -> Result<(), LatexError> {
    if current_length + js_len(value) > maximum {
        return Err(LatexError::parse(format!("Expanded LaTeX source exceeds the {maximum}-character limit"), maximum));
    }
    output.push_str(value);
    Ok(())
}

struct Parser {
    source: Vec<char>,
    position: usize,
    depth: usize,
    strict: bool,
    max_depth: usize,
}

type R<T> = Result<T, LatexError>;

fn row(mut body: Vec<MathNode>) -> MathNode {
    if body.len() == 1 {
        return body.pop().unwrap();
    }
    MathNode::Row(body)
}

impl Parser {
    fn parse(mut self) -> R<MathNode> {
        let body = self.parse_row(&|_| false)?;
        self.skip_math_whitespace();
        if !self.done() {
            return self.fail(format!("Unexpected \"{}\"", self.peek_str()));
        }
        Ok(row(body))
    }

    fn parse_row(&mut self, stop: &dyn Fn(&Parser) -> bool) -> R<Vec<MathNode>> {
        let mut body: Vec<MathNode> = Vec::new();
        while !self.done() {
            self.skip_math_whitespace();
            if self.done() || stop(self) {
                break;
            }
            let current = self.peek();
            if current == Some('}') {
                break;
            }
            if current == Some('^') || current == Some('_') {
                self.position += 1;
                let script = self.parse_argument()?;
                let previous = body.pop().unwrap_or(MathNode::Row(vec![]));
                let mut existing = match previous {
                    s @ MathNode::Scripts { .. } => s,
                    other => MathNode::Scripts { base: Box::new(other), superscript: None, subscript: None },
                };
                if let MathNode::Scripts { superscript, subscript, .. } = &mut existing {
                    if current == Some('^') {
                        *superscript = Some(Box::new(script));
                    } else {
                        *subscript = Some(Box::new(script));
                    }
                }
                body.push(existing);
                continue;
            }
            if current == Some('\\') && self.apply_limits_modifier(&mut body) {
                continue;
            }
            body.push(self.parse_atom()?);
        }
        Ok(body)
    }

    fn parse_atom(&mut self) -> R<MathNode> {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.depth -= 1;
            return self.fail(format!("LaTeX nesting exceeds the {}-level limit", self.max_depth));
        }
        let result = self.parse_atom_inner();
        self.depth -= 1;
        result
    }

    fn parse_atom_inner(&mut self) -> R<MathNode> {
        let current = self.peek();
        if current == Some('{') {
            return self.parse_group();
        }
        if current == Some('\\') {
            return self.parse_command();
        }
        if current == Some('~') {
            self.position += 1;
            return Ok(MathNode::Space(1));
        }
        let c = current.map(String::from).unwrap_or_default();
        self.position += 1;
        let role = infer_role(&c);
        Ok(MathNode::Symbol { value: c, role: Some(role) })
    }

    fn parse_command(&mut self) -> R<MathNode> {
        let start = self.position;
        let command = self.read_command()?;
        let command = command.as_str();

        if command == "\\" {
            return Ok(MathNode::Row(vec![]));
        }
        if command == "begin" {
            return self.parse_environment();
        }
        if matches!(command, "frac" | "dfrac" | "tfrac" | "cfrac") {
            self.skip_math_whitespace();
            let mut align: Option<NumeratorAlign> = None;
            if command == "cfrac" && self.peek() == Some('[') {
                // `/^\[([lr]?)\]/`
                let a = self.source.get(self.position + 1).copied();
                let (len, value) = match (a, self.source.get(self.position + 2).copied()) {
                    (Some(']'), _) => (2, None),
                    (Some('l'), Some(']')) => (3, Some(NumeratorAlign::Left)),
                    (Some('r'), Some(']')) => (3, Some(NumeratorAlign::Right)),
                    _ => return self.fail("Unsupported \\cfrac alignment; expected [l], [r], or []"),
                };
                self.position += len;
                align = value;
            }
            let numerator = self.parse_argument()?;
            let denominator = self.parse_argument()?;
            return Ok(MathNode::Fraction { numerator: Box::new(numerator), denominator: Box::new(denominator), bar: true, numerator_align: align });
        }
        if matches!(command, "binom" | "dbinom" | "tbinom") {
            let numerator = self.parse_argument()?;
            let denominator = self.parse_argument()?;
            let fraction = MathNode::Fraction { numerator: Box::new(numerator), denominator: Box::new(denominator), bar: false, numerator_align: None };
            return Ok(MathNode::Delimited { left: "(".into(), body: Box::new(fraction), right: ")".into() });
        }
        if command == "sqrt" {
            let index = self.parse_optional_argument()?;
            let body = self.parse_argument()?;
            return Ok(MathNode::Root { body: Box::new(body), index: index.map(Box::new) });
        }
        if command == "left" {
            return self.parse_left_right();
        }
        if command == "middle" {
            return Ok(MathNode::Symbol { value: self.read_delimiter()?, role: None });
        }
        if command == "right" {
            self.position = start;
            return self.fail("Unexpected \\right");
        }
        if let Some(accent) = accent(command) {
            return Ok(MathNode::Accent { accent, body: Box::new(self.parse_argument()?) });
        }
        if let Some(variant) = variant(command) {
            let body = if command == "textrm" { MathNode::Text(self.read_text_group()?) } else { self.parse_argument()? };
            return Ok(MathNode::Variant { variant, body: Box::new(body) });
        }
        if command == "text" || command == "mbox" {
            return Ok(MathNode::Text(self.read_text_group()?));
        }
        if command == "operatorname" {
            let limits = self.peek() == Some('*');
            if limits {
                self.position += 1;
            }
            return Ok(MathNode::Operator { value: self.read_text_group()?, limits });
        }
        if command == "overset" || command == "stackrel" {
            let over = self.parse_argument()?;
            let base = self.parse_argument()?;
            return Ok(MathNode::OverUnder { base: Box::new(base), over: Some(Box::new(over)), under: None });
        }
        if command == "underset" {
            let under = self.parse_argument()?;
            let base = self.parse_argument()?;
            return Ok(MathNode::OverUnder { base: Box::new(base), over: None, under: Some(Box::new(under)) });
        }
        if command == "overbrace" || command == "underbrace" {
            return Ok(MathNode::Brace { body: Box::new(self.parse_argument()?), over: command == "overbrace" });
        }
        if command == "textcolor" {
            let color = self.read_raw_group()?;
            return Ok(MathNode::Color { color, body: Box::new(self.parse_argument()?) });
        }
        if command == "color" {
            let color = self.read_raw_group()?;
            let body = self.parse_row(&|_| false)?;
            return Ok(MathNode::Color { color, body: Box::new(row(body)) });
        }
        if command == "not" {
            let target = self.parse_atom()?;
            if let MathNode::Symbol { value, role } = target {
                return Ok(MathNode::Symbol { value: negate_symbol(&value), role });
            }
            return Ok(MathNode::Row(vec![MathNode::Symbol { value: "¬".into(), role: None }, target]));
        }
        if command == "pmod" {
            let argument = self.parse_argument()?;
            return Ok(MathNode::Row(vec![MathNode::Space(1), MathNode::text("(mod "), argument, MathNode::text(")")]));
        }
        if command == "mod" || command == "bmod" {
            return Ok(MathNode::Operator { value: "mod".into(), limits: false });
        }
        if command == "displaylines" {
            self.skip_math_whitespace();
            self.expect("{")?;
            return self.parse_matrix(MatrixEnvironment::Gathered, "}", None);
        }
        if matches!(command, "limits" | "nolimits" | "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle") {
            return Ok(MathNode::Row(vec![]));
        }
        if is_big(command) {
            return Ok(MathNode::Symbol { value: self.read_delimiter()?, role: None });
        }
        if let Some(width) = symbols::spacing(command) {
            return Ok(MathNode::Space(width));
        }
        if let Some((value, role)) = symbols::symbol(command) {
            return Ok(MathNode::Symbol { value: value.into(), role: Some(role) });
        }
        if let Some(value) = symbols::large_operator(command) {
            return Ok(MathNode::Operator { value: value.into(), limits: !command.contains("int") });
        }
        if symbols::is_named_operator(command) {
            let limits = command.starts_with("lim") || command == "min" || command == "max";
            return Ok(MathNode::Operator { value: command.into(), limits });
        }
        if command == "backslash" {
            return Ok(MathNode::Symbol { value: "\\".into(), role: None });
        }
        if let Some(d) = symbols::delimiter(&format!("\\{command}")).or_else(|| symbols::delimiter(command)) {
            return Ok(MathNode::Symbol { value: d.into(), role: None });
        }
        if matches!(command, "{" | "}" | "%" | "#" | "$" | "&" | "_") {
            return Ok(MathNode::Symbol { value: command.into(), role: None });
        }
        if self.strict {
            return self.fail_at(format!("Unsupported command \\{command}"), start);
        }
        Ok(MathNode::Text(format!("\\{command}")))
    }

    fn parse_environment(&mut self) -> R<MathNode> {
        let raw = self.read_raw_group()?;
        let unstarred = raw.strip_suffix('*').unwrap_or(&raw).to_string();
        let Some(environment) = MatrixEnvironment::from_name(&unstarred) else {
            if self.strict {
                return self.fail(format!("Unsupported environment {unstarred}"));
            }
            let content = self.read_until_end(&raw)?;
            return Ok(MathNode::Text(content));
        };
        let columns = if environment == MatrixEnvironment::Array {
            Some(self.read_raw_group()?.chars().filter(|c| !is_js_space(*c)).collect::<String>())
        } else {
            None
        };
        if let Some(c) = &columns
            && (c.is_empty() || !c.chars().all(|ch| matches!(ch, 'l' | 'c' | 'r' | '|')) || !c.chars().any(|ch| matches!(ch, 'l' | 'c' | 'r')))
        {
            return self.fail("Unsupported array columns; expected l, c, r, and |");
        }
        self.parse_matrix(environment, &format!("\\end{{{raw}}}"), columns)
    }

    fn parse_matrix(&mut self, environment: MatrixEnvironment, end: &str, columns: Option<String>) -> R<MathNode> {
        let mut rows: Vec<Vec<MathNode>> = Vec::new();
        let mut cells: Vec<MathNode> = Vec::new();
        let end_owned = end.to_string();
        while !self.done() {
            self.skip_math_whitespace();
            if self.starts_with(end, self.position) && cells.is_empty() {
                break;
            }
            let cell_start = self.position;
            let stop_end = end_owned.clone();
            let body = self.parse_row(&move |p: &Parser| p.peek() == Some('&') || p.starts_with("\\\\", p.position) || p.starts_with(&stop_end, p.position))?;
            cells.push(row(body));
            self.skip_math_whitespace();
            if self.peek() == Some('&') {
                self.position += 1;
                continue;
            }
            if self.starts_with("\\\\", self.position) {
                self.position += 2;
                self.consume_optional_bracket();
                rows.push(std::mem::take(&mut cells));
                continue;
            }
            if self.starts_with(end, self.position) {
                break;
            }
            // Empty cells are valid only when a cell, row, or closing delimiter advances the parser.
            if self.position == cell_start {
                return self.fail(format!("Unexpected \"{}\" in {}", self.peek_str(), environment.name()));
            }
        }
        if !self.starts_with(end, self.position) {
            return self.fail(format!("Missing {end}"));
        }
        self.expect(end)?;
        if !cells.is_empty() || rows.is_empty() {
            rows.push(cells);
        }
        Ok(MathNode::Matrix { rows, environment, columns })
    }

    fn at_right(&self) -> bool {
        self.starts_with("\\right", self.position) && !self.source.get(self.position + 6).is_some_and(|c| is_letter(*c))
    }

    fn parse_left_right(&mut self) -> R<MathNode> {
        let left = self.read_delimiter()?;
        let body = self.parse_row(&|p: &Parser| p.at_right())?;
        if !self.at_right() {
            return self.fail("Missing \\right");
        }
        self.read_command()?;
        let right = self.read_delimiter()?;
        Ok(MathNode::Delimited { left, body: Box::new(row(body)), right })
    }

    fn parse_argument(&mut self) -> R<MathNode> {
        self.skip_math_whitespace();
        if self.peek() == Some('{') {
            return self.parse_group();
        }
        if self.done() {
            return self.fail("Expected an argument");
        }
        self.parse_atom()
    }

    fn parse_group(&mut self) -> R<MathNode> {
        self.expect("{")?;
        let body = self.parse_row(&|_| false)?;
        self.expect("}")?;
        Ok(row(body))
    }

    fn parse_optional_argument(&mut self) -> R<Option<MathNode>> {
        self.skip_math_whitespace();
        if self.peek() != Some('[') {
            return Ok(None);
        }
        self.position += 1;
        let body = self.parse_row(&|p: &Parser| p.peek() == Some(']'))?;
        self.expect("]")?;
        Ok(Some(row(body)))
    }

    fn consume_optional_bracket(&mut self) {
        self.skip_math_whitespace();
        if self.peek() != Some('[') {
            return;
        }
        let mut depth = 0i64;
        while !self.done() {
            let c = self.source[self.position];
            self.position += 1;
            if c == '[' {
                depth += 1;
            }
            if c == ']' {
                depth -= 1;
                if depth == 0 {
                    return;
                }
            }
        }
    }

    fn read_delimiter(&mut self) -> R<String> {
        self.skip_math_whitespace();
        if self.done() {
            return self.fail("Expected a delimiter");
        }
        let start = self.position;
        if self.peek() == Some('\\') {
            let command = self.read_command()?;
            if let Some(d) = symbols::delimiter(&format!("\\{command}")).or_else(|| symbols::delimiter(&command)) {
                return Ok(d.into());
            }
            if self.strict {
                return self.fail_at(format!("Unsupported delimiter \\{command}"), start);
            }
            return Ok(format!("\\{command}"));
        }
        let token = self.source[self.position].to_string();
        self.position += 1;
        Ok(symbols::delimiter(&token).map(String::from).unwrap_or(token))
    }

    fn read_command(&mut self) -> R<String> {
        self.expect("\\")?;
        let Some(next) = self.peek() else { return Ok("\\".into()) };
        if !is_letter(next) {
            self.position += 1;
            return Ok(next.to_string());
        }
        let start = self.position;
        while self.peek().is_some_and(is_letter) {
            self.position += 1;
        }
        let command: String = self.source[start..self.position].iter().collect();
        if self.peek() == Some(' ') {
            self.position += 1;
        }
        Ok(command)
    }

    fn read_raw_group(&mut self) -> R<String> {
        self.skip_math_whitespace();
        self.expect("{")?;
        let start = self.position;
        let mut depth = 1;
        while !self.done() {
            let c = self.source[self.position];
            self.position += 1;
            let escaped = (c == '{' || c == '}') && self.is_escaped(self.position - 1);
            if c == '{' && !escaped {
                depth += 1;
            }
            if c == '}' && !escaped {
                depth -= 1;
                if depth == 0 {
                    return Ok(self.source[start..self.position - 1].iter().collect());
                }
            }
        }
        self.fail_at("Unterminated group", start)
    }

    fn apply_limits_modifier(&mut self, body: &mut [MathNode]) -> bool {
        let mut limits = None;
        for (name, value) in [("\\limits", true), ("\\nolimits", false)] {
            if self.starts_with(name, self.position) && !self.source.get(self.position + name.chars().count()).is_some_and(|c| is_letter(*c)) {
                limits = Some((name.chars().count(), value));
            }
        }
        let Some((len, value)) = limits else { return false };
        self.position += len;
        match body.last_mut() {
            Some(MathNode::Operator { limits, .. }) => *limits = value,
            Some(MathNode::Scripts { base, .. }) => {
                if let MathNode::Operator { limits, .. } = base.as_mut() {
                    *limits = value;
                }
            }
            _ => {}
        }
        true
    }

    fn is_escaped(&self, index: usize) -> bool {
        let mut count = 0;
        let mut cursor = index;
        while cursor > 0 && self.source[cursor - 1] == '\\' {
            count += 1;
            cursor -= 1;
        }
        count % 2 == 1
    }

    fn read_text_group(&mut self) -> R<String> {
        let raw = self.read_raw_group()?;
        let chars: Vec<char> = raw.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        // `.replace(/\\([A-Za-z@]+|.)/g, …)`: `.` takes no line terminator.
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' && i + 1 < chars.len() && !matches!(chars[i + 1], '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                let (command, len): (String, usize) = if is_letter(chars[i + 1]) {
                    let mut j = i + 1;
                    while j < chars.len() && is_letter(chars[j]) {
                        j += 1;
                    }
                    (chars[i + 1..j].iter().collect(), j - i)
                } else {
                    (chars[i + 1].to_string(), 2)
                };
                let whole: String = chars[i..i + len].iter().collect();
                if command.chars().count() == 1 && "{}%#$&_ ".contains(command.as_str()) {
                    out.push_str(&command);
                } else if command == "textbackslash" {
                    out.push('\\');
                } else if command == "!" {
                } else if let Some(w) = symbols::spacing(&command) {
                    out.push_str(&" ".repeat(w.max(1) as usize));
                } else {
                    out.push_str(&whole);
                }
                i += len;
                continue;
            }
            out.push(c);
            i += 1;
        }
        Ok(out.replace('~', " "))
    }

    fn read_until_end(&mut self, environment: &str) -> R<String> {
        let marker: Vec<char> = format!("\\end{{{environment}}}").chars().collect();
        let mut end = None;
        let mut i = self.position;
        while i + marker.len() <= self.source.len() {
            if self.source[i..i + marker.len()] == marker[..] {
                end = Some(i);
                break;
            }
            i += 1;
        }
        let Some(end) = end else {
            return self.fail(format!("Missing {}", marker.iter().collect::<String>()));
        };
        let content: String = self.source[self.position..end].iter().collect();
        self.position = end + marker.len();
        Ok(content)
    }

    fn skip_math_whitespace(&mut self) {
        while let Some(c) = self.peek() {
            if is_js_space(c) {
                self.position += 1;
                continue;
            }
            if c == '%' {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.position += 1;
                }
                continue;
            }
            break;
        }
    }

    fn starts_with(&self, value: &str, at: usize) -> bool {
        value.chars().enumerate().all(|(i, c)| self.source.get(at + i) == Some(&c))
    }

    fn expect(&mut self, value: &str) -> R<()> {
        if !self.starts_with(value, self.position) {
            return self.fail(format!("Expected \"{value}\""));
        }
        self.position += value.chars().count();
        Ok(())
    }

    fn peek(&self) -> Option<char> {
        self.source.get(self.position).copied()
    }

    fn peek_str(&self) -> String {
        self.peek().map(String::from).unwrap_or_default()
    }

    fn done(&self) -> bool {
        self.position >= self.source.len()
    }

    fn fail<T>(&self, message: impl Into<String>) -> R<T> {
        Err(LatexError::parse(message, self.position))
    }

    fn fail_at<T>(&self, message: impl Into<String>, position: usize) -> R<T> {
        Err(LatexError::parse(message, position))
    }
}

/// `/^(?:big|Big|bigg|Bigg)[lrm]?$/`
fn is_big(command: &str) -> bool {
    let rest = ["bigg", "Bigg", "big", "Big"].iter().find_map(|p| command.strip_prefix(p));
    matches!(rest, Some("" | "l" | "r" | "m"))
}

fn infer_role(value: &str) -> SymbolRole {
    let one = |set: &str| value.chars().count() == 1 && set.contains(value);
    if value.is_empty() {
        // `"…".includes("")` is true in JavaScript.
        return SymbolRole::Binary;
    }
    if one("+-*/×÷±∓") {
        SymbolRole::Binary
    } else if one("=<>≤≥≠≈∈∉⊂⊃") {
        SymbolRole::Relation
    } else if one(",;:") {
        SymbolRole::Punctuation
    } else if one("([{") {
        SymbolRole::Opening
    } else if one(")]}") {
        SymbolRole::Closing
    } else {
        SymbolRole::Ordinary
    }
}

fn negate_symbol(value: &str) -> String {
    let negated = match value {
        "=" => "≠",
        "∈" => "∉",
        "∋" => "∌",
        "≡" => "≢",
        "≈" => "≉",
        "∼" => "≁",
        "<" => "≮",
        ">" => "≯",
        "≤" => "≰",
        "≥" => "≱",
        "⊂" => "⊄",
        "⊃" => "⊅",
        "⊆" => "⊈",
        "⊇" => "⊉",
        "∣" => "∤",
        "∥" => "∦",
        _ => return format!("{value}\u{338}"),
    };
    negated.into()
}
