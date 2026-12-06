//! Find in session (`routes/session/find.ts`, `find-view.tsx`; the `session-find` experiment, 2.4.3): plain,
//! case-insensitive matching over the prompts, assistant text and compaction summaries a session shows, and the
//! painting of the matches into rendered text.
//!
//! A part counts its matches in what it shows, not in its source: Markdown hides fence info strings, markers and link
//! targets, and joins text the source splits. The renderers report each part's count through [`FindCtx`] and mark
//! the current match's first row, so the transcript can centre it.

use super::text::{Click, Seg};
use crate::theme::resolve::FindTokens;
use std::cell::{Cell, RefCell};

/// The query as matched (`findPattern`): surrounding whitespace dropped, each character lowercased unless its
/// lowercase form is longer (İ becomes i + U+0307, which would never match it; case folding still does).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindPattern {
    /// The lowercased query; two queries that differ only in case or surrounding whitespace have the same source.
    pub source: String,
    folded: Vec<char>,
}

/// One match: the part it is in (keyed like its transcript anchor) and its index among the part's matches.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FindMatch {
    pub message_id: String,
    pub part_id: String,
    pub occurrence: usize,
}

/// A searchable part (`FindPart`): a user prompt or compaction summary (`partID: "message"`) or an assistant text
/// part (`text:N`), with the text it shows (trimmed, except a prompt).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindPart {
    pub message_id: String,
    pub part_id: String,
    pub text: String,
}

/// Simple case folding (the `i` flag with `u`) for the characters whose lowercase form is not their folding.
fn fold(c: char) -> char {
    match c {
        'ς' => 'σ',
        'ſ' => 's',
        'ϐ' => 'β',
        'ϑ' => 'θ',
        'ϕ' => 'φ',
        'ϖ' => 'π',
        'ϰ' => 'κ',
        'ϱ' => 'ρ',
        'ϵ' => 'ε',
        'ẛ' => 'ṡ',
        '\u{1fbe}' => 'ι',
        _ => {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(l), None) => fold_lower(l),
                _ => c,
            }
        }
    }
}

/// Lowercase forms that fold further.
fn fold_lower(c: char) -> char {
    match c {
        'ς' => 'σ',
        'ſ' => 's',
        _ => c,
    }
}

/// `findPattern`: `None` for a query that is empty once trimmed.
pub fn find_pattern(query: &str) -> Option<FindPattern> {
    let source: String = query
        .trim()
        .chars()
        .map(|c| {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(l), None) if l.len_utf16() == c.len_utf16() => l,
                _ => c,
            }
        })
        .collect();
    if source.is_empty() {
        return None;
    }
    let folded = source.chars().map(fold).collect();
    Some(FindPattern { source, folded })
}

/// `findRanges`: the non-overlapping occurrences of `pattern` in `text`, in order, as byte ranges.
pub fn find_ranges(text: &str, pattern: Option<&FindPattern>) -> Vec<(usize, usize)> {
    let Some(p) = pattern else { return vec![] };
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let n = p.folded.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i + n <= chars.len() {
        if (0..n).all(|k| fold(chars[i + k].1) == p.folded[k]) {
            let end = chars.get(i + n).map(|(b, _)| *b).unwrap_or(text.len());
            out.push((chars[i].0, end));
            i += n;
        } else {
            i += 1;
        }
    }
    out
}

/// `findMatches`: each part's matches, as many as `shown` says it displays (a part that has not rendered for the
/// pattern counts its source).
pub fn find_matches(parts: &[FindPart], pattern: Option<&FindPattern>, shown: impl Fn(&FindPart) -> Option<usize>) -> Vec<FindMatch> {
    let Some(p) = pattern else { return vec![] };
    parts
        .iter()
        .flat_map(|part| {
            let count = shown(part).unwrap_or_else(|| find_ranges(&part.text, Some(p)).len());
            (0..count).map(move |occurrence| FindMatch { message_id: part.message_id.clone(), part_id: part.part_id.clone(), occurrence })
        })
        .collect()
}

/// `paintChunks`: splits `segs` at `ranges` (byte offsets into their joined text) and paints each covered piece.
pub fn paint_segs(segs: &[Seg], ranges: &[(usize, usize)], mut paint: impl FnMut(Seg, usize) -> Seg) -> Vec<Seg> {
    if ranges.is_empty() {
        return segs.to_vec();
    }
    let mut out = Vec::with_capacity(segs.len() + ranges.len() * 2);
    let mut offset = 0;
    for seg in segs {
        let start = offset;
        let end = start + seg.text.len();
        offset = end;
        let covering: Vec<usize> = (0..ranges.len()).filter(|&i| ranges[i].0 < end && ranges[i].1 > start).collect();
        if covering.is_empty() {
            out.push(seg.clone());
            continue;
        }
        let mut at = start;
        for i in covering {
            let (a, b) = (ranges[i].0.max(start), ranges[i].1.min(end));
            if a > at {
                out.push(Seg { text: seg.text[at - start..a - start].to_string(), ..seg.clone() });
            }
            if b > a {
                out.push(paint(Seg { text: seg.text[a - start..b - start].to_string(), ..seg.clone() }, i));
            }
            at = b;
        }
        if at < end {
            out.push(Seg { text: seg.text[at - start..].to_string(), ..seg.clone() });
        }
    }
    out
}

/// What the transcript renderers need while Find is open, and what they report back.
pub struct FindCtx {
    pub pattern: FindPattern,
    pub current: Option<FindMatch>,
    pub colors: FindTokens,
    /// Each part rendered so far: (message id, part id, matches shown).
    pub counts: RefCell<Vec<(String, String, usize)>>,
}

impl FindCtx {
    pub fn new(pattern: FindPattern, current: Option<FindMatch>, colors: FindTokens) -> FindCtx {
        FindCtx { pattern, current, colors, counts: RefCell::new(Vec::new()) }
    }

    /// Start painting one part.
    pub fn part<'a>(&'a self, message_id: &'a str, part_id: &'a str) -> FindPaint<'a> {
        let current = self.current.as_ref().filter(|m| m.message_id == message_id && m.part_id == part_id).map(|m| m.occurrence);
        FindPaint { ctx: self, message_id, part_id, current, seen: Cell::new(0) }
    }
}

/// One part being painted: occurrences are numbered in the order the part shows them.
pub struct FindPaint<'a> {
    ctx: &'a FindCtx,
    message_id: &'a str,
    part_id: &'a str,
    current: Option<usize>,
    seen: Cell<usize>,
}

impl FindPaint<'_> {
    /// Paint the matches in a piece of shown text (a paragraph, heading, table cell or code line).
    pub fn paint(&self, segs: &[Seg]) -> Vec<Seg> {
        let text: String = segs.iter().map(|s| s.text.as_str()).collect();
        let ranges = find_ranges(&text, Some(&self.ctx.pattern));
        let first = self.seen.get();
        self.seen.set(first + ranges.len());
        let colors = self.ctx.colors;
        paint_segs(segs, &ranges, |mut seg, i| {
            if self.current == Some(first + i) {
                seg.style = seg.style.fg(colors.text_current.tui()).bg(colors.background_current.tui());
                // The first piece carries a marker the transcript turns into the match's row.
                let original = seg.link.take();
                seg.link = Some(Box::new(Click::FindMark(original)));
            } else {
                seg.style = seg.style.bg(colors.background_match.tui());
            }
            seg
        })
    }

    /// Report the part's count; call once it is fully painted.
    pub fn done(self) {
        self.ctx.counts.borrow_mut().push((self.message_id.to_string(), self.part_id.to_string(), self.seen.get()));
    }
}

/// The index of the first line holding a current-match marker (`offsetRow`: the row that shows the match's start),
/// with every marker removed and each piece's own click restored.
pub fn take_mark<'a>(lines: impl IntoIterator<Item = &'a mut super::text::SLine>) -> Option<usize> {
    let mut found = None;
    for (i, line) in lines.into_iter().enumerate() {
        for seg in &mut line.segs {
            if let Some(Click::FindMark(_)) = seg.link.as_deref() {
                let Some(Click::FindMark(original)) = seg.link.take().map(|b| *b) else { unreachable!() };
                seg.link = original;
                found.get_or_insert(i);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Style};

    /// The text and style of each seg.
    fn plain(segs: &[Seg]) -> Vec<(String, Style)> {
        segs.iter().map(|s| (s.text.clone(), s.style)).collect()
    }

    fn ranges(text: &str, query: &str) -> Vec<(usize, usize)> {
        find_ranges(text, find_pattern(query).as_ref())
    }

    /// `session-find.test.tsx` "matches plain text without case, ignoring surrounding whitespace".
    #[test]
    fn matches_plain_text_without_case_ignoring_surrounding_whitespace() {
        assert_eq!(find_pattern("   "), None);
        assert_eq!(ranges("Needle, needle, NEEDLE", " needle "), [(0, 6), (8, 14), (16, 22)]);
        // Regex syntax is literal, and occurrences do not overlap.
        assert_eq!(ranges("a.b axb (x)", "a.b"), [(0, 3)]);
        assert_eq!(ranges("call (x) now", "(x)"), [(5, 8)]);
        assert_eq!(ranges("aaaa", "aa"), [(0, 2), (2, 4)]);
        // Case changes keep the same pattern source, so the current match survives them.
        assert_eq!(find_pattern("Needle").unwrap().source, find_pattern("needle").unwrap().source);
    }

    /// `session-find.test.tsx` "matches a capital whose lowercase form is longer, like dotted capital I".
    #[test]
    fn matches_a_capital_whose_lowercase_form_is_longer() {
        let text = "Tell me about İstanbul";
        let start = text.find('İ').unwrap();
        assert_eq!(ranges(text, "İstanbul"), [(start, text.len())]);
        assert_eq!(ranges(text, "İSTANBUL"), [(start, text.len())]);
        assert_eq!(find_pattern("İStanbul").unwrap().source, find_pattern("İstanbul").unwrap().source);
        // Folding the `i` flag does that lowercasing doesn't.
        assert_eq!(ranges("ΟΔΟΣ", "οδος").len(), 1);
        assert_eq!(ranges("οδος", "ΟΔΟΣ").len(), 1);
    }

    /// `session-find.test.tsx` "counts what a rendered part shows over its source".
    #[test]
    fn counts_what_a_rendered_part_shows_over_its_source() {
        let part = |id: &str, text: &str| FindPart { message_id: "a1".into(), part_id: id.into(), text: text.into() };
        let parts = [part("text:0", "```typescript\nconst x = 1\n```\n\nWe use typescript"), part("text:1", "more typescript")];
        let p = find_pattern("typescript");
        // The fence's info string is not shown, so the first part shows one match, not two.
        let found = find_matches(&parts, p.as_ref(), |part| (part.part_id == "text:0").then_some(1));
        let m = |id: &str| FindMatch { message_id: "a1".into(), part_id: id.into(), occurrence: 0 };
        assert_eq!(found, [m("text:0"), m("text:1")]);
        assert_eq!(find_matches(&parts, p.as_ref(), |_| None).len(), 3);
        assert!(find_matches(&parts, None, |_| None).is_empty());
    }

    /// `session-find.test.tsx` "paints ranges across chunk boundaries".
    #[test]
    fn paints_ranges_across_chunk_boundaries() {
        let red = Style::default().bg(Color::Red);
        let segs = [Seg::new("Hello ", Style::default()), Seg::new("world", Style::default())];
        let painted = paint_segs(&segs, &[(4, 8)], |mut s, _| {
            s.style = red;
            s
        });
        let shown: Vec<(&str, bool)> = painted.iter().map(|s| (s.text.as_str(), s.style == red)).collect();
        assert_eq!(shown, [("Hell", false), ("o ", true), ("wo", true), ("rld", false)]);
        assert_eq!(plain(&paint_segs(&segs, &[], |s, _| s)), plain(&segs));
    }

    /// Occurrences are numbered across the pieces of a part; the current one is marked and its row found.
    #[test]
    fn numbers_occurrences_across_pieces_and_marks_the_current_one() {
        let colors = FindTokens { text_current: crate::theme::Rgba::default(), ..Default::default() };
        let ctx = FindCtx::new(find_pattern("ab").unwrap(), Some(FindMatch { message_id: "m".into(), part_id: "text:0".into(), occurrence: 2 }), colors);
        let paint = ctx.part("m", "text:0");
        let first = paint.paint(&[Seg::new("ab ab", Style::default())]);
        let second = paint.paint(&[Seg::new("xab", Style::default())]);
        paint.done();
        ctx.part("m", "text:1").done();
        assert_eq!(*ctx.counts.borrow(), [("m".to_string(), "text:0".to_string(), 3), ("m".to_string(), "text:1".to_string(), 0)]);
        assert!(first.iter().all(|s| s.link.is_none()));
        let mut lines = [super::super::text::SLine::new(first), super::super::text::SLine::new(second)];
        assert_eq!(take_mark(lines.iter_mut()), Some(1));
        assert!(lines.iter().flat_map(|l| &l.segs).all(|s| s.link.is_none()));
    }
}
