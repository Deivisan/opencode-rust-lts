//! JavaScript string helpers the port needs to match upstream exactly.

/// `/\s/` in JavaScript.
pub fn is_js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `String.prototype.trimEnd`.
pub fn trim_end(s: &str) -> &str {
    s.trim_end_matches(is_js_space)
}

/// `String.prototype.trim`.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// The length of `s` in UTF-16 code units (`String.prototype.length`).
pub fn js_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// `cellWidth` in layout.ts: the terminal cells one grapheme takes.
pub fn cell_width(value: &str) -> usize {
    let mut chars = value.chars();
    let Some(first) = chars.next() else { return 0 };
    if chars.next().is_none() {
        let c = first as u32;
        if c <= 0x1f || (0x7f..=0x9f).contains(&c) || (0x300..=0x36f).contains(&c) || (0xfe00..=0xfe0f).contains(&c) {
            return 0;
        }
    }
    let code = first as u32;
    if code >= 0x1100
        && (code <= 0x115f
            || code == 0x2329
            || code == 0x232a
            || (0x2e80..=0xa4cf).contains(&code)
            || (0xac00..=0xd7a3).contains(&code)
            || (0xf900..=0xfaff).contains(&code)
            || (0xfe10..=0xfe6f).contains(&code)
            || (0xff00..=0xff60).contains(&code)
            || (0xffe0..=0xffe6).contains(&code)
            || (0x1f300..=0x1faff).contains(&code))
    {
        return 2;
    }
    1
}

/// Grapheme clusters (`Intl.Segmenter` with `granularity: "grapheme"`).
pub fn graphemes(s: &str) -> Vec<&str> {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).collect()
}
