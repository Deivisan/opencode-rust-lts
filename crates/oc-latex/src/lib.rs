//! LaTeX math drawn as Unicode text: a port of upstream's `@opencode/latex` (opencode 2.4.5, `packages/latex`),
//! the built-in TUI plugin `opencode.latex`. A formula parses into a tree of math nodes ([`parse_latex`]) and is laid
//! out on a grid of terminal cells ([`layout_math`]): display math stacks fractions, scripts, limits, roots, matrices
//! and braces over several rows; inline math ([`inline_latex_text`]) keeps everything on one row (`a/b`, `√x`,
//! `(a, b; c, d)`).

mod inline;
mod layout;
mod limits;
mod parser;
mod symbols;
mod text;
mod types;

pub use inline::{inline_latex_text, linear, render_inline_latex};
pub use layout::{layout_math, script_text};
pub use parser::{expand_latex_macros, parse_latex};
pub use text::cell_width;
pub use types::*;

/// Parse and lay out `source` (`renderLatex`).
pub fn render_latex(source: &str, options: &RenderOptions) -> Result<MathLayout, LatexError> {
    deep(source, || Ok(layout_math(&parser::parse(source, &options.parse)?, options)))
}

/// Runs `work` on a thread with room for the deepest nesting the limits allow (256 levels) when `source` could nest
/// deeply; the parser and the layout recurse once per level.
pub(crate) fn deep<T: Send>(source: &str, work: impl FnOnce() -> T + Send) -> T {
    let nesting = source.bytes().filter(|b| matches!(b, b'{' | b'\\' | b'^' | b'_')).count();
    if nesting < 48 {
        return work();
    }
    std::thread::scope(|scope| std::thread::Builder::new().stack_size(256 << 20).spawn_scoped(scope, work).expect("spawn the LaTeX layout thread").join().expect("LaTeX layout thread"))
}

/// [`render_latex`] as text (`renderLatexToString`).
pub fn render_latex_to_string(source: &str, options: &RenderOptions) -> Result<String, LatexError> {
    Ok(render_latex(source, options)?.to_string())
}
