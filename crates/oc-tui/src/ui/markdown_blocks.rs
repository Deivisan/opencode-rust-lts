//! Code blocks that upstream's built-in TUI plugins draw (`context.markdown.registerCodeBlockRenderer`):
//! `opencode.latex` draws ```` ```latex ````, ```` ```math ```` and display math as Unicode math
//! (`packages/latex/src/markdown.ts`), and `opencode.merman` draws ```` ```mermaid ```` diagrams
//! (`packages/merman/src/markdown.ts`). Each is a block a row below the one above (`marginTop: 1`), as wide as
//! the Markdown and cut at its right edge (upstream scrolls it sideways), that falls back to the plain code block
//! when it does not render.

use super::text::Seg;
use crate::theme::Theme;
use crate::util::locale::width as text_width;
use ratatui::style::{Modifier, Style};
use std::cell::RefCell;
use std::rc::Rc;

/// Which plugin renderers a `<markdown>` has (`renderBlock`, and `extensions: ["math"]` with an inline math renderer).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Blocks {
    /// ```` ```latex ```` and ```` ```math ```` fences as math (`opencode.latex`).
    pub latex: bool,
    /// ```` ```mermaid ```` fences as diagrams (`opencode.merman`).
    pub mermaid: bool,
    /// The Markdown math extension: `$…$` and `\(…\)` through the inline renderer, `$$…$$` and `\[…\]` as math
    /// blocks (`useInlineMath`, answers and compaction summaries only).
    pub math: bool,
}

impl Blocks {
    pub const NONE: Blocks = Blocks { latex: false, mermaid: false, math: false };

    /// An answer or a compaction summary (`TextPart`, `CompactionMessage`): the plugins' fences, and math while
    /// `opencode.latex` is active.
    pub fn answer(latex: bool, mermaid: bool) -> Blocks {
        Blocks { latex, mermaid, math: latex }
    }

    /// The `/btw` answer: the plugins' fences only (`renderBlock`, no inline math).
    pub fn fences(latex: bool, mermaid: bool) -> Blocks {
        Blocks { latex, mermaid, math: false }
    }

}

/// The renderer a fence's language picks (`infoStringToFiletype`, then the registered languages): `latex` for
/// `latex`, `tex` and paths ending in `.tex` or `.latex`; `math`; `mermaid`.
pub fn fence_filetype(lang: &str) -> Option<&'static str> {
    let token = lang.split_whitespace().next().unwrap_or("");
    let normalized = token.trim().trim_start_matches('.').to_lowercase();
    if normalized.is_empty() {
        return None;
    }
    match normalized.as_str() {
        "latex" | "tex" => return Some("latex"),
        "math" => return Some("math"),
        "mermaid" => return Some("mermaid"),
        _ => {}
    }
    let base = normalized.replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or("");
    let ext = base.rfind('.').filter(|d| *d + 1 < base.len()).map(|d| &base[d + 1..]);
    match ext {
        Some("tex" | "latex") => Some("latex"),
        _ => None,
    }
}

// ---- LaTeX ----

const LAST_GOOD_MAX: usize = 32;

thread_local! {
    /// Formulas that rendered lately (`lastGood`): a fence still streaming in keeps the last one that parsed.
    static LATEX_GOOD: RefCell<Vec<(String, Rc<oc_latex::MathLayout>)>> = const { RefCell::new(Vec::new()) };
}

fn layout_latex(source: &str) -> Option<Rc<oc_latex::MathLayout>> {
    if let Some(hit) = LATEX_GOOD.with(|g| g.borrow().iter().find(|(s, _)| s == source).map(|(_, l)| l.clone())) {
        return Some(hit);
    }
    // Incomplete math, unsupported commands and oversized input keep their source.
    let layout = Rc::new(oc_latex::render_latex(source, &oc_latex::RenderOptions::strict()).ok()?);
    LATEX_GOOD.with(|g| {
        let mut g = g.borrow_mut();
        g.push((source.to_string(), layout.clone()));
        if g.len() > LAST_GOOD_MAX {
            g.remove(0);
        }
    });
    Some(layout)
}

/// The longest formula that rendered lately whose source starts the block's text.
fn retained_latex(source: &str) -> Option<Rc<oc_latex::MathLayout>> {
    LATEX_GOOD.with(|g| g.borrow().iter().filter(|(s, _)| source.starts_with(s.as_str())).max_by_key(|(s, _)| s.len()).map(|(_, l)| l.clone()))
}

/// Structure drawn in `text.muted`: delimiters, radicals, rules and box drawing.
fn subdued(ch: &str) -> bool {
    let mut it = ch.chars();
    let (Some(c), None) = (it.next(), it.next()) else { return false };
    matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\u{221a}' | '\u{239b}'..='\u{23ad}' | '\u{2500}'..='\u{257f}')
}

/// Relations drawn bold.
fn relation(ch: &str) -> bool {
    matches!(ch, "=" | "<" | ">" | "\u{2260}" | "\u{2261}" | "\u{2264}" | "\u{2265}" | "\u{2248}")
}

/// A formula block (`createLatexCodeBlockRenderer`), or `None` for the plain code block.
pub fn latex(source: &str, closed: bool, streaming: bool, width: usize, theme: &Theme) -> Option<Vec<Vec<Seg>>> {
    let layout = match layout_latex(source) {
        Some(l) => l,
        // A fence still streaming in keeps the last formula that parsed.
        None if streaming && !closed => retained_latex(source)?,
        None => return None,
    };
    let text = theme.text.base;
    let muted = theme.text.muted;
    let mut rows = vec![vec![]];
    for row in &layout.cells {
        let mut cells: Vec<(String, Style)> = Vec::new();
        for (x, cell) in row.iter().enumerate().take(layout.width) {
            // Wide glyphs already occupy the following cell.
            if x > 0 && row[x - 1].as_ref().is_some_and(|c| text_width(&c.ch) > 1) {
                continue;
            }
            let ch = cell.as_ref().map(|c| c.ch.as_str()).unwrap_or(" ");
            let style = cell.as_ref().and_then(|c| c.style.clone()).unwrap_or_default();
            let mut st = Style::default().fg(if subdued(ch) { muted.tui() } else { text.tui() });
            if style.bold == Some(true) || relation(ch) {
                st = st.add_modifier(Modifier::BOLD);
            }
            if style.italic == Some(true) {
                st = st.add_modifier(Modifier::ITALIC);
            }
            if style.dim == Some(true) {
                st = st.add_modifier(Modifier::DIM);
            }
            cells.push((ch.to_string(), st));
        }
        rows.push(cut(cells, width));
    }
    Some(rows)
}

/// Cells as segments, cut at `width` columns, trailing blanks dropped.
pub fn cut(cells: Vec<(String, Style)>, width: usize) -> Vec<Seg> {
    let mut used = 0;
    let mut kept: Vec<(String, Style)> = Vec::new();
    for (ch, st) in cells {
        let w = text_width(&ch);
        if used + w > width {
            break;
        }
        used += w;
        kept.push((ch, st));
    }
    while kept.last().is_some_and(|(c, _)| c == " ") {
        kept.pop();
    }
    let mut out: Vec<Seg> = Vec::new();
    for (ch, st) in kept {
        match out.last_mut() {
            Some(last) if last.style == st => last.text.push_str(&ch),
            _ => out.push(Seg::new(ch, st)),
        }
    }
    out
}
