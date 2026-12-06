//! Code blocks that upstream's built-in TUI plugins draw (`context.markdown.registerCodeBlockRenderer`):
//! `opencode.latex` draws ```` ```latex ````, ```` ```math ```` and display math as Unicode math
//! (`packages/latex/src/markdown.ts`), and `opencode.merman` draws ```` ```mermaid ```` diagrams
//! (`packages/merman/src/markdown.ts`). Each is a block a row below the one above (`marginTop: 1`), as wide as
//! the Markdown and cut at its right edge (upstream scrolls it sideways), that falls back to the plain code block
//! when it does not render.

use super::text::Seg;
use crate::theme::color::blend;
use crate::theme::resolve::Mode;
use crate::theme::{Rgba, Theme};
use crate::util::locale::width as text_width;
use ratatui::style::{Modifier, Style};
use std::cell::RefCell;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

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
    /// The terminal width (`ctx.width`), where a diagram is first laid out; 0 to lay out for the Markdown width.
    pub screen: u16,
}

impl Blocks {
    pub const NONE: Blocks = Blocks { latex: false, mermaid: false, math: false, screen: 0 };

    /// An answer or a compaction summary (`TextPart`, `CompactionMessage`): the plugins' fences, and math while
    /// `opencode.latex` is active.
    pub fn answer(latex: bool, mermaid: bool) -> Blocks {
        Blocks { latex, mermaid, math: latex, screen: 0 }
    }

    /// The `/btw` answer: the plugins' fences only (`renderBlock`, no inline math).
    pub fn fences(latex: bool, mermaid: bool) -> Blocks {
        Blocks { latex, mermaid, math: false, screen: 0 }
    }

    /// On a terminal `width` columns wide.
    pub fn on_screen(self, width: usize) -> Blocks {
        Blocks { screen: width.min(u16::MAX as usize) as u16, ..self }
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

// ---- Mermaid ----

/// `resolveOpenCodeDiagramPalette`: the theme's text ladder and feedback colors, and the fourth categorical scale
/// (else the first) as the accent, at 300/200 in a dark theme and 700/800 in a light one.
pub fn mermaid_palette(theme: &Theme) -> oc_merman::Palette {
    let c = |x: Rgba| oc_merman::Rgba::new(x.r, x.g, x.b, x.a);
    let (soft, clear) = if theme.mode == Some(Mode::Light) { (700, 800) } else { (300, 200) };
    let step = |scale: &[Rgba; 9], step: u32| scale[(step / 100 - 1) as usize];
    let accent = theme.categorical.get(3).or(theme.categorical.first());
    let (accent_soft, accent_clear) = match accent {
        Some(scale) => (step(scale, soft), step(scale, clear)),
        None => (theme.text.muted, theme.text.base),
    };
    oc_merman::Palette::new(&oc_merman::PaletteInput {
        text: c(theme.text.base),
        subdued: c(theme.text.muted),
        info: c(theme.text.feedback.info.base),
        success: c(theme.text.feedback.success.base),
        warning: c(theme.text.feedback.warning.base),
        background: c(theme.background.base),
        accent_soft: c(accent_soft),
        accent_clear: c(accent_clear),
    })
}

/// `createMermaidCodeBlockRenderer`'s default `layoutMaxWidth`.
const MERMAID_MAX_WIDTH: usize = 120;
const MERMAID_CACHE_MAX: usize = 64;
const MERMAID_GOOD_MAX: usize = 16;

type Layout = Rc<oc_merman::Rendered>;

/// A diagram drawn for a fence.
struct Good {
    source: String,
    diagram: Rc<oc_merman::Diagram>,
    /// Drawn while the answer streamed in, or for a fence that did.
    streamed: bool,
    closed: bool,
}

thread_local! {
    /// Layouts by source, layout width and palette: a transcript draws each diagram again on every change.
    static MERMAID_LAYOUTS: RefCell<Vec<(String, u16, oc_merman::Palette, Layout)>> = const { RefCell::new(Vec::new()) };
    /// Diagrams drawn lately (`lastGood`): a fence that streamed in and whose newest statement does not parse keeps
    /// the last diagram of its kind.
    static MERMAID_GOOD: RefCell<Vec<Good>> = const { RefCell::new(Vec::new()) };
}

/// Forgets the formulas and diagrams drawn so far, as a fresh transcript would.
#[cfg(test)]
pub fn forget() {
    LATEX_GOOD.with(|g| g.borrow_mut().clear());
    MERMAID_GOOD.with(|g| g.borrow_mut().clear());
}

fn mermaid_layout(source: &str, width: usize, palette: &oc_merman::Palette) -> Layout {
    let width = width.clamp(1, MERMAID_MAX_WIDTH) as u16;
    let hit = MERMAID_LAYOUTS.with(|c| c.borrow().iter().find(|(s, w, p, _)| *w == width && p == palette && s == source).map(|e| e.3.clone()));
    if let Some(hit) = hit {
        return hit;
    }
    let layout = Rc::new(oc_merman::render(source, width, palette));
    MERMAID_LAYOUTS.with(|c| {
        let mut c = c.borrow_mut();
        c.push((source.to_string(), width, *palette, layout.clone()));
        if c.len() > MERMAID_CACHE_MAX {
            c.remove(0);
        }
    });
    layout
}

fn drawn(layout: &oc_merman::Rendered) -> Option<&oc_merman::Diagram> {
    match layout {
        oc_merman::Rendered::Diagram(d) | oc_merman::Rendered::Syntax { prefix: Some(d), .. } => Some(d),
        _ => None,
    }
}

/// Whether this fence drew a diagram before, open or closed as it is now, while the answer streamed in
/// (`previous.viewportWidth`: Markdown replaces a streaming answer's blocks on every update, and the update that
/// closes a fence renders it twice, the first block never laid out).
fn earlier(source: &str, closed: bool) -> bool {
    MERMAID_GOOD.with(|g| g.borrow().iter().any(|e| e.streamed && e.closed == closed && source.starts_with(e.source.as_str())))
}

/// The layout a diagram settles on (`StaticDiagramRenderable`, at most 120 columns): first for the terminal width
/// (`ctx.width`), then again for its own width once that is known (`onResize`) unless the first one fits it. A
/// fence that drew a diagram before, as it streamed in, lays out for the width that block measured
/// (`viewportWidth`): its own.
fn mermaid_fit(source: &str, closed: bool, width: usize, screen: usize, palette: &oc_merman::Palette) -> Layout {
    let own = width.clamp(1, MERMAID_MAX_WIDTH);
    let first = if screen == 0 || earlier(source, closed) { own } else { screen.clamp(1, MERMAID_MAX_WIDTH) };
    let layout = mermaid_layout(source, first, palette);
    if own < first && drawn(&layout).is_some_and(|d| d.width > own) {
        let again = mermaid_layout(source, own, palette);
        // A layout too large for the canvas keeps the one before.
        if drawn(&again).is_some() {
            return again;
        }
    }
    layout
}

/// A Mermaid diagram (`createMermaidCodeBlockRenderer`), or `None` for the plain code block. It is cut at the
/// Markdown width (upstream scrolls it sideways under a drag).
pub fn mermaid(source: &str, closed: bool, streaming: bool, width: usize, screen: usize, theme: &Theme) -> Option<Vec<Vec<Seg>>> {
    oc_merman::detect(source)?;
    let palette = mermaid_palette(theme);
    let layout = mermaid_fit(source, closed, width, screen, &palette);
    let diagram = match &*layout {
        oc_merman::Rendered::Diagram(d) => Rc::new(d.clone()),
        oc_merman::Rendered::Code => return None,
        oc_merman::Rendered::Syntax { kind, prefix } => {
            // A fence that streamed in keeps its previous diagram of the same kind, also once the answer ends.
            match (retained_mermaid(source, *kind, streaming), prefix) {
                (Some(d), _) => d,
                (None, Some(d)) => Rc::new(d.clone()),
                (None, None) => return None,
            }
        }
    };
    MERMAID_GOOD.with(|g| {
        let mut g = g.borrow_mut();
        let streamed = streaming || g.iter().any(|e| e.streamed && e.diagram.kind == diagram.kind && source.starts_with(e.source.as_str()));
        g.retain(|e| e.source != source || e.closed != closed);
        g.push(Good { source: source.to_string(), diagram: diagram.clone(), streamed, closed });
        if g.len() > MERMAID_GOOD_MAX {
            g.remove(0);
        }
    });
    let base = theme.background.base;
    // `TextRenderable`'s own foreground, which cells no style colors keep.
    let plain = Rgba::rgb(255, 255, 255);
    let mut rows = vec![vec![]];
    for line in &diagram.lines {
        let mut cells: Vec<(String, Style)> = Vec::new();
        for run in line {
            let fg = run.fg.map(|c| Rgba::rgba(c.r, c.g, c.b, c.a)).unwrap_or(plain);
            let mut st = Style::default().fg(fg.tui());
            if let Some(bg) = run.bg {
                st = st.bg(blend(base, Rgba::rgba(bg.r, bg.g, bg.b, bg.a)).tui());
            }
            st = st.add_modifier(attributes(run.attributes));
            cells.extend(run.text.graphemes(true).map(|g| (g.to_string(), st)));
        }
        rows.push(cut_keeping_backgrounds(cells, width));
    }
    Some(rows)
}

/// The last diagram of `kind` drawn for an earlier state of this fence while it streamed in.
fn retained_mermaid(source: &str, kind: oc_merman::Kind, streaming: bool) -> Option<Rc<oc_merman::Diagram>> {
    MERMAID_GOOD.with(|g| {
        g.borrow()
            .iter()
            .filter(|e| (streaming || e.streamed) && e.diagram.kind == kind && source.starts_with(e.source.as_str()))
            .max_by_key(|e| e.source.len())
            .map(|e| e.diagram.clone())
    })
}

/// OpenTUI's text attribute bits.
fn attributes(bits: u8) -> Modifier {
    let mut m = Modifier::empty();
    for (bit, modifier) in [(1, Modifier::BOLD), (2, Modifier::DIM), (4, Modifier::ITALIC), (8, Modifier::UNDERLINED)] {
        if bits & bit != 0 {
            m |= modifier;
        }
    }
    m
}

/// Cells as segments, cut at `width` columns; trailing blanks without a background dropped.
fn cut_keeping_backgrounds(cells: Vec<(String, Style)>, width: usize) -> Vec<Seg> {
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
    while kept.last().is_some_and(|(c, st)| c == " " && st.bg.is_none()) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ThemeManager, resolve};

    /// `resolveOpenCodeDiagramPalette` for built-in themes in both modes (`testdata/mermaid_palettes.json`).
    #[test]
    fn diagram_palettes_match_upstream() {
        let doc: serde_json::Value = serde_json::from_str(include_str!("testdata/mermaid_palettes.json")).unwrap();
        let mut themes = ThemeManager::new(None, Mode::Dark, None);
        themes.set_new_designs(false);
        let hex = |c: oc_merman::Rgba| format!("{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a);
        for (key, want) in doc["palettes"].as_object().unwrap() {
            let (name, mode) = key.split_once(' ').unwrap();
            let mode = if mode == "dark" { Mode::Dark } else { Mode::Light };
            let t = resolve::resolve_document(&themes.document(name).unwrap(), mode).unwrap();
            let p = mermaid_palette(&t);
            let got = [
                ("text", p.text),
                ("primary", p.primary),
                ("secondary", p.secondary),
                ("muted", p.muted),
                ("warning", p.warning),
                ("background", p.background),
                ("request", p.request),
                ("response", p.response),
                ("note", p.note),
                ("noteBackground", p.note_background),
                ("boxText", p.box_text),
                ("boxBorder", p.box_border),
                ("line", p.line),
                ("labelBackground", p.label_background),
                ("group", p.group),
                ("groupText", p.group_text),
                ("marker", p.marker),
                ("noteBorder", p.note_border),
                ("noteText", p.note_text),
                ("noteConnector", p.note_connector),
            ];
            for (field, color) in got {
                assert_eq!(hex(color), want[field].as_str().unwrap(), "{key} {field}");
            }
        }
    }

    #[test]
    fn fences_pick_their_renderer() {
        for (lang, want) in [
            ("latex", Some("latex")),
            ("LaTeX", Some("latex")),
            ("tex", Some("latex")),
            (".tex", Some("latex")),
            ("notes.latex", Some("latex")),
            ("dir/a.tex extra", Some("latex")),
            ("math", Some("math")),
            ("mermaid", Some("mermaid")),
            ("Mermaid", Some("mermaid")),
            ("rust", None),
            ("", None),
        ] {
            assert_eq!(fence_filetype(lang), want, "{lang}");
        }
    }
}
