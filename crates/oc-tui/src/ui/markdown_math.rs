//! The Markdown math extension of OpenTUI 0.9.13's engine (`extensions: ["math"]`), which opencode 2.4.5 turns on
//! while a plugin renders inline math (`ui/inline-math.ts`; the built-in `opencode.latex` does).
//!
//! Display math is a block: a line of `$$` or `\[` opens it and a line of `$$` or `\]` closes it, like a fence
//! (up to three spaces of indentation, inside quotes and list items too, interrupting a paragraph), or `$$…$$` or
//! `\[…\]` alone on its line. An unclosed one runs to the end. It reaches the `math` code-block renderer, so it is
//! rewritten here as a fenced block whose info string is `math`.
//!
//! Inline math is `$…$` or `\(…\)` in a paragraph, heading or table cell. A `$` opens when it is a single `$` (not
//! part of `$$`) followed by a non-space; the next `$` run closes it when it is a single `$` after a non-space and not
//! before a digit, else this `$` stays text. `\(` runs to the next `\)` and holds something. Math is raw like a code
//! span: no emphasis, escapes or code spans inside it, and a code span that starts inside it wins. Each one is
//! replaced by a placeholder the document builder turns into a math span (`span.math`).

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::borrow::Cow;

/// Placeholder of inline math number `n`: `OPEN n CLOSE`.
pub const OPEN: char = '\u{E000}';
pub const CLOSE: char = '\u{E001}';

/// One inline math span: its TeX and how it was typed (with its delimiters).
#[derive(Clone, Debug, PartialEq)]
pub struct InlineMath {
    pub tex: String,
    pub typed: String,
}

/// `src` with display math as `math` fences and inline math as placeholders, and the inline math they stand for.
pub fn prepare(src: &str) -> (String, Vec<InlineMath>) {
    if !src.contains('$') && !src.contains("\\(") && !src.contains("\\[") {
        return (src.to_string(), vec![]);
    }
    let blocks = display_blocks(src);
    inline_spans(&blocks)
}

// ---- Display math ----

/// A line split into its container prefix (quote markers, list markers, list indentation) and the rest; `cont` is the
/// prefix a continuation line of the same container takes.
struct Line<'a> {
    prefix: &'a str,
    cont: String,
    rest: &'a str,
    /// Whether the rest may hold a block (at most three spaces of indentation past the container).
    block: bool,
}

/// The container prefix of `line`, given the content column of the list item it may continue.
fn split<'a>(line: &'a str, list_col: &mut Option<usize>) -> Line<'a> {
    let bytes = line.as_bytes();
    let mut at = 0;
    let mut cont = String::new();
    let mut marker = false;
    loop {
        let lead = bytes[at..].iter().take_while(|b| **b == b' ').count();
        if lead > 3 {
            break;
        }
        let p = at + lead;
        if bytes.get(p) == Some(&b'>') {
            at = p + 1;
            if bytes.get(at) == Some(&b' ') {
                at += 1;
            }
            cont.push_str(&" ".repeat(lead));
            cont.push_str("> ");
            continue;
        }
        // A list marker: `-`, `+`, `*`, or up to nine digits and `.` or `)`, then spaces (or the line's end).
        let digits = bytes[p..].iter().take_while(|b| b.is_ascii_digit()).count();
        let mlen = if digits > 0 && digits <= 9 && matches!(bytes.get(p + digits), Some(b'.' | b')')) {
            digits + 1
        } else if digits == 0 && matches!(bytes.get(p), Some(b'-' | b'+' | b'*')) {
            1
        } else {
            0
        };
        if mlen == 0 {
            break;
        }
        let after = p + mlen;
        let spaces = bytes[after..].iter().take_while(|b| **b == b' ').count();
        if after < bytes.len() && spaces == 0 {
            break;
        }
        // A thematic break (`- - -`, `***`) is not a list item.
        let tail = line[p..].trim_end();
        if mlen == 1 && tail.chars().filter(|c| !c.is_whitespace()).count() >= 3 && tail.chars().all(|c| c == bytes[p] as char || c == ' ') {
            break;
        }
        let pad = if spaces == 0 || spaces > 4 { 1 } else { spaces };
        at = (after + pad).min(bytes.len());
        cont.push_str(&" ".repeat(at - cont.len().min(at)));
        marker = true;
        *list_col = Some(at);
    }
    let rest = &line[at..];
    if !marker
        && let Some(col) = *list_col
    {
        let lead = rest.bytes().take_while(|b| *b == b' ').count();
        if at + lead >= col && at < col {
            let take = col - at;
            return Line { prefix: &line[..col], cont: format!("{cont}{}", " ".repeat(take)), rest: &line[col..], block: true }.indent_ok();
        }
        if !rest.trim().is_empty() && at + lead < col {
            *list_col = None;
        }
    }
    Line { prefix: &line[..at], cont, rest, block: true }.indent_ok()
}

impl Line<'_> {
    fn indent_ok(mut self) -> Self {
        self.block = self.rest.bytes().take_while(|b| *b == b' ').count() <= 3;
        self
    }
}

/// A fence opener in `rest` (already known to be a block position): its character and length.
fn fence_open(rest: &str) -> Option<(char, usize)> {
    let t = rest.trim_start_matches(' ');
    let ch = t.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let n = t.chars().take_while(|c| *c == ch).count();
    if n < 3 || (ch == '`' && t[n..].contains('`')) {
        return None;
    }
    Some((ch, n))
}

/// `$$…$$` or `\[…\]` alone on its line: what it holds.
fn single_line(t: &str) -> Option<&str> {
    if let Some(inner) = t.strip_prefix("$$").and_then(|r| r.strip_suffix("$$")) {
        if inner.starts_with('$') || inner.ends_with('$') || inner.trim().is_empty() {
            return None;
        }
        return Some(inner);
    }
    let inner = t.strip_prefix("\\[")?.strip_suffix("\\]")?;
    (!inner.trim().is_empty()).then_some(inner)
}

/// Display math rewritten as `math` fences.
pub fn display_blocks(src: &str) -> Cow<'_, str> {
    if !src.contains("$$") && !src.contains("\\[") {
        return Cow::Borrowed(src);
    }
    let lines: Vec<&str> = src.split_inclusive('\n').collect();
    let mut out = String::with_capacity(src.len() + 16);
    let mut changed = false;
    let mut fence: Option<(char, usize)> = None;
    let mut list_col: Option<usize> = None;
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let (body, nl) = match raw.strip_suffix('\n') {
            Some(b) => (b.strip_suffix('\r').unwrap_or(b), &raw[b.len()..]),
            None => (raw, ""),
        };
        let line = split(body, &mut list_col);
        if let Some((ch, n)) = fence {
            let t = line.rest.trim_start_matches(' ');
            let run = t.chars().take_while(|c| *c == ch).count();
            if line.block && run >= n && t[run * ch.len_utf8()..].trim().is_empty() {
                fence = None;
            }
            out.push_str(raw);
            i += 1;
            continue;
        }
        if !line.block {
            out.push_str(raw);
            i += 1;
            continue;
        }
        if let Some(f) = fence_open(line.rest) {
            fence = Some(f);
            out.push_str(raw);
            i += 1;
            continue;
        }
        let indent = &line.rest[..line.rest.len() - line.rest.trim_start_matches(' ').len()];
        let t = line.rest.trim_matches([' ', '\t']);
        if let Some(inner) = single_line(t) {
            changed = true;
            let pad = format!("{}{indent}", line.cont);
            out.push_str(&format!("{}{indent}```math\n{pad}{inner}\n{pad}```{}", line.prefix, if nl.is_empty() { "" } else { "\n" }));
            i += 1;
            continue;
        }
        let close = match t {
            "$$" => "$$",
            "\\[" => "\\]",
            _ => {
                out.push_str(raw);
                i += 1;
                continue;
            }
        };
        // The block runs to its closing line, or to the end.
        let mut end = None;
        let mut j = i + 1;
        let mut ticks = 0;
        let mut inner_col = list_col;
        while j < lines.len() {
            let b = lines[j].trim_end_matches(['\n', '\r']);
            let l = split(b, &mut inner_col);
            if l.block && l.rest.trim_matches([' ', '\t']) == close {
                end = Some(j);
                break;
            }
            let lead = l.rest.trim_start_matches(' ');
            ticks = ticks.max(lead.chars().take_while(|c| *c == '`').count());
            j += 1;
        }
        let fence_text = "`".repeat((ticks + 1).max(3));
        changed = true;
        out.push_str(&format!("{}{indent}{fence_text}math{nl}", line.prefix));
        let stop = end.unwrap_or(lines.len());
        for l in &lines[i + 1..stop] {
            out.push_str(l);
        }
        match end {
            Some(e) => {
                let b = lines[e];
                let (cb, cnl) = match b.strip_suffix('\n') {
                    Some(x) => (x.strip_suffix('\r').unwrap_or(x), "\n"),
                    None => (b, ""),
                };
                let mut col = list_col;
                let l = split(cb, &mut col);
                let ind = &l.rest[..l.rest.len() - l.rest.trim_start_matches(' ').len()];
                out.push_str(&format!("{}{ind}{fence_text}{cnl}", l.prefix));
                list_col = col;
                i = e + 1;
            }
            None => i = stop,
        }
    }
    if changed { Cow::Owned(out) } else { Cow::Borrowed(src) }
}

// ---- Inline math ----

fn inline_event(ev: &Event) -> bool {
    match ev {
        Event::Text(_) | Event::Code(_) | Event::InlineHtml(_) | Event::SoftBreak | Event::HardBreak | Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => true,
        Event::Start(t) => matches!(t, Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. } | Tag::Superscript | Tag::Subscript),
        Event::End(t) => matches!(t, TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link | TagEnd::Image | TagEnd::Superscript | TagEnd::Subscript),
        _ => false,
    }
}

/// A run of inline content: its byte range, and the ranges of the raw HTML in it.
struct Leaf {
    start: usize,
    end: usize,
    html: Vec<(usize, usize)>,
}

/// The inline content of each paragraph, heading and table cell.
fn leaves(src: &str) -> Vec<Leaf> {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut out = Vec::new();
    let mut cur: Option<Leaf> = None;
    let mut code = 0;
    for (ev, r) in Parser::new_ext(src, opts).into_offset_iter() {
        match &ev {
            Event::Start(Tag::CodeBlock(_)) | Event::Start(Tag::HtmlBlock) => code += 1,
            Event::End(TagEnd::CodeBlock) | Event::End(TagEnd::HtmlBlock) => code -= 1,
            _ => {}
        }
        if code == 0 && inline_event(&ev) {
            // An escaped character's text starts after its backslash.
            let start = if r.start > 0 && src.as_bytes()[r.start - 1] == b'\\' { r.start - 1 } else { r.start };
            let leaf = cur.get_or_insert(Leaf { start, end: r.end, html: vec![] });
            leaf.start = leaf.start.min(start);
            leaf.end = leaf.end.max(r.end);
            if matches!(ev, Event::InlineHtml(_)) {
                leaf.html.push((r.start, r.end));
            }
        } else if let Some(c) = cur.take() {
            out.push(c);
        }
    }
    out.extend(cur);
    out
}

/// A continuation line of math without its container markers.
fn strip_prefixes(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
            let mut s = line.trim_start_matches([' ', '\t']);
            while let Some(rest) = s.strip_prefix('>') {
                s = rest.trim_start_matches([' ', '\t']);
            }
            out.push_str(s);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// The math spans of one leaf: (start, end, tex) as byte offsets into `text`.
pub fn find_inline(text: &str) -> Vec<(usize, usize, String)> {
    find_inline_in(text, &[])
}

/// [`find_inline`] for a leaf whose raw HTML (byte ranges into `text`) holds no math: math that opens before a
/// tag takes it in, a `$` inside one opens nothing.
fn find_inline_in(text: &str, html: &[(usize, usize)]) -> Vec<(usize, usize, String)> {
    let b = text.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    // Where each backtick run that starts a code span ends (the run after its closer).
    let code_end = |at: usize| -> Option<usize> {
        let run = b[at..].iter().take_while(|c| **c == b'`').count();
        let mut k = at + run;
        while k < n {
            if b[k] == b'`' {
                let r = b[k..].iter().take_while(|c| **c == b'`').count();
                if r == run {
                    return Some(k + r);
                }
                k += r;
            } else {
                k += 1;
            }
        }
        None
    };
    // The `$` run a closer is in; an escaped `$` before it is not part of it.
    let dollar_run = |at: usize, from: usize| {
        let mut s = at;
        while s > from && b[s - 1] == b'$' && !(s >= 2 && b[s - 2] == b'\\') {
            s -= 1;
        }
        at - s + b[at..].iter().take_while(|c| **c == b'$').count()
    };
    let mut i = 0;
    while i < n {
        if let Some((_, e)) = html.iter().find(|(s, _)| *s == i) {
            i = (*e).max(i + 1);
            continue;
        }
        match b[i] {
            b'\\' => {
                if b.get(i + 1) == Some(&b'(') {
                    // `\(` … `\)`: the first `\)` after it.
                    if let Some(rel) = text[i + 2..].find("\\)") {
                        let inner = &text[i + 2..i + 2 + rel];
                        let code = inner.find('`').is_some_and(|k| code_end(i + 2 + k).is_some());
                        if !inner.is_empty() && !code {
                            out.push((i, i + 2 + rel + 2, strip_prefixes(inner)));
                            i += 2 + rel + 2;
                            continue;
                        }
                    }
                    i += 2;
                    continue;
                }
                i += if b.get(i + 1).is_some_and(|c| c.is_ascii_punctuation()) { 2 } else { 1 };
            }
            b'`' => {
                let run = b[i..].iter().take_while(|c| **c == b'`').count();
                i = code_end(i).unwrap_or(i + run);
            }
            b'$' => {
                let run = b[i..].iter().take_while(|c| **c == b'$').count();
                let opens = run == 1 && text[i + 1..].chars().next().is_some_and(|c| !c.is_whitespace());
                if !opens {
                    i += run;
                    continue;
                }
                // The next unescaped `$` run decides.
                let mut k = i + 1;
                let mut close = None;
                while k < n {
                    if b[k] == b'\\' {
                        k += if k + 1 < n { 2 } else { 1 };
                        continue;
                    }
                    if b[k] == b'$' {
                        let before = text[..k].chars().next_back();
                        let after = b.get(k + 1).copied();
                        if dollar_run(k, i + 1) == 1 && before.is_some_and(|c| !c.is_whitespace()) && !after.is_some_and(|c| c.is_ascii_digit()) {
                            close = Some(k);
                        }
                        break;
                    }
                    k += 1;
                }
                let Some(k) = close else {
                    i += 1;
                    continue;
                };
                let inner = &text[i + 1..k];
                // A code span that starts inside it wins.
                if inner.find('`').is_some_and(|c| code_end(i + 1 + c).is_some()) {
                    i += 1;
                    continue;
                }
                out.push((i, k + 1, strip_prefixes(inner)));
                i = k + 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// Inline math replaced by placeholders.
fn inline_spans(src: &str) -> (String, Vec<InlineMath>) {
    if !src.contains('$') && !src.contains("\\(") {
        return (src.to_string(), vec![]);
    }
    let mut out = String::with_capacity(src.len());
    let mut math = Vec::new();
    let mut at = 0;
    for Leaf { start: a, end: b, html } in leaves(src) {
        let leaf = &src[a..b];
        let html: Vec<(usize, usize)> = html.into_iter().map(|(s, e)| (s - a, e - a)).collect();
        for (s, e, tex) in find_inline_in(leaf, &html) {
            out.push_str(&src[at..a + s]);
            out.push(OPEN);
            out.push_str(&math.len().to_string());
            out.push(CLOSE);
            math.push(InlineMath { tex, typed: leaf[s..e].to_string() });
            at = a + e;
        }
    }
    out.push_str(&src[at..]);
    (out, math)
}

/// Splits `text` at its placeholders: plain runs and math numbers, in order.
pub fn pieces(text: &str) -> Vec<Result<&str, usize>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(p) = rest.find(OPEN) {
        let after = &rest[p + OPEN.len_utf8()..];
        let Some(q) = after.find(CLOSE) else { break };
        let Ok(n) = after[..q].parse::<usize>() else { break };
        if p > 0 {
            out.push(Ok(&rest[..p]));
        }
        out.push(Err(n));
        rest = &after[q + CLOSE.len_utf8()..];
    }
    if !rest.is_empty() {
        out.push(Ok(rest));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(text: &str) -> Vec<String> {
        find_inline(text).into_iter().map(|(_, _, t)| t).collect()
    }

    #[test]
    fn inline_delimiters_follow_the_engine() {
        assert_eq!(spans("a $x$ b"), ["x"]);
        assert!(spans("a $ x$ b").is_empty());
        assert!(spans("a $x $ b").is_empty());
        assert_eq!(spans("a $x$b"), ["x"]);
        assert!(spans("1$x$2").is_empty());
        assert!(spans("a $$x$$ b").is_empty());
        assert_eq!(spans("a \\( x \\) b"), [" x "]);
        assert!(spans("a \\(\\) b").is_empty());
        assert!(spans("$5 and $10").is_empty());
        assert!(spans("a `$x$` b").is_empty());
        assert!(spans("a \\$x$ b").is_empty());
        assert_eq!(spans("a $x\\$ y$ b"), ["x\\$ y"]);
        assert_eq!(spans("*a $x* y$*"), ["x* y"]);
        assert!(spans("a $x$$y$ b").is_empty());
        assert_eq!(spans("a $x $ b $y$"), ["y"]);
        assert_eq!(spans("a $x$2$ b"), ["2"]);
        assert_eq!(spans("$x$y$z$"), ["x", "z"]);
        assert!(spans("a $x`$`y$ b").is_empty());
        assert!(spans("a \\\\(x\\\\) b").is_empty());
    }

    #[test]
    fn display_math_becomes_math_fences() {
        assert_eq!(display_blocks("$$\nx\n$$"), "```math\nx\n```");
        assert_eq!(display_blocks("$$x$$"), "```math\nx\n```");
        assert_eq!(display_blocks("a\n\\[x\\]\nb"), "a\n```math\nx\n```\nb");
        assert_eq!(display_blocks("- $$\n  x\n  $$"), "- ```math\n  x\n  ```");
        assert_eq!(display_blocks("> $$\n> x\n> $$"), "> ```math\n> x\n> ```");
        assert_eq!(display_blocks("    $$\n    x\n    $$"), "    $$\n    x\n    $$");
        assert_eq!(display_blocks("$$\nx\n$$$"), "```math\nx\n$$$");
        assert_eq!(display_blocks("$$\n```\n$$"), "````math\n```\n````");
        assert_eq!(display_blocks("```\n$$\n```"), "```\n$$\n```");
        assert_eq!(display_blocks("a $$x$$ b"), "a $$x$$ b");
    }
}
