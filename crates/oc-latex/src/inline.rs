//! Inline math on one row (`inline.ts`).

use crate::layout::{layout_math, script_text};
use crate::text::{graphemes, trim};
use crate::types::*;

/// Lays out `source` as inline math on one row: fractions as `a/b`, roots as `√x`, matrices as `(a, b; c, d)`
/// (`renderInlineLatex`).
pub fn render_inline_latex(source: &str) -> Result<MathLayout, LatexError> {
    crate::deep(source, || render_inline(source))
}

fn render_inline(source: &str) -> Result<MathLayout, LatexError> {
    if trim(source).is_empty() {
        return Err(LatexError::parse("Inline math is empty", 0));
    }
    let node = crate::parser::parse(source, &ParseOptions { strict: true, ..Default::default() })?;
    let layout = layout_math(&linear(&node), &RenderOptions { display_mode: false, inline: true, ..Default::default() });
    if layout.height != 1 || layout.width == 0 {
        return Err(LatexError::parse("Inline math needs one non-empty row", 0));
    }
    Ok(layout)
}

/// The text of inline math, or `None` when `source` does not parse, so the caller shows it as typed
/// (`inlineLatexText`).
pub fn inline_latex_text(source: &str) -> Option<String> {
    render_inline_latex(source).ok().map(|l| l.to_string())
}

fn b(node: MathNode) -> Box<MathNode> {
    Box::new(node)
}

/// `node` with nothing that takes more than one row.
pub fn linear(node: &MathNode) -> MathNode {
    match node {
        MathNode::Row(body) => MathNode::Row(body.iter().map(linear).collect()),
        MathNode::Fraction { numerator, denominator, bar, .. } => {
            if *bar {
                MathNode::Row(vec![group(linear(numerator)), symbol("/"), group(linear(denominator))])
            } else {
                MathNode::Row(vec![linear(numerator), MathNode::Space(1), linear(denominator)])
            }
        }
        MathNode::Root { body, index } => MathNode::Row(vec![radical(index.as_deref().map(linear)), group(linear(body))]),
        MathNode::Scripts { base, superscript, subscript } => scripts(linear(base), superscript.as_deref().map(linear), subscript.as_deref().map(linear)),
        MathNode::OverUnder { base, over, under } => scripts(linear(base), over.as_deref().map(linear), under.as_deref().map(linear)),
        MathNode::Delimited { left, body, right } => MathNode::Delimited { left: left.clone(), body: b(linear(body)), right: right.clone() },
        MathNode::Matrix { rows, environment, .. } => matrix(rows, *environment),
        MathNode::Brace { body, .. } => linear(body),
        MathNode::Accent { accent, body } => marked(body, mark(*accent, body)).unwrap_or_else(|| MathNode::Row(vec![group(linear(body)), symbol(spacing(*accent))])),
        MathNode::Variant { variant, body } => MathNode::Variant { variant: *variant, body: b(linear(body)) },
        MathNode::Color { color, body } => MathNode::Color { color: color.clone(), body: b(linear(body)) },
        MathNode::Operator { value, .. } => MathNode::Operator { value: value.clone(), limits: false },
        MathNode::Symbol { .. } | MathNode::Text(_) | MathNode::Space(_) => node.clone(),
    }
}

fn scripts(base: MathNode, superscript: Option<MathNode>, subscript: Option<MathNode>) -> MathNode {
    let compact = |node: Option<&MathNode>, sup: bool| node.is_none_or(|n| script_text(n, sup, true).is_some());
    if compact(superscript.as_ref(), true) && compact(subscript.as_ref(), false) {
        return MathNode::Scripts { base: b(base), superscript: superscript.map(b), subscript: subscript.map(b) };
    }
    let mut body = vec![base];
    for (value, script) in [("_", subscript), ("^", superscript)] {
        // Punctuation, so no space comes between an operator and its scripts.
        if let Some(script) = script {
            body.push(MathNode::Symbol { value: value.into(), role: Some(SymbolRole::Punctuation) });
            body.push(group(script));
        }
    }
    MathNode::Row(body)
}

fn radical(index: Option<MathNode>) -> MathNode {
    let Some(index) = index else { return symbol("√") };
    match script_text(&index, true, true).as_deref() {
        Some("³") => symbol("∛"),
        Some("⁴") => symbol("∜"),
        Some(text) => symbol(&format!("{text}√")),
        None => MathNode::Row(vec![group(index), symbol("√")]),
    }
}

fn matrix(rows: &[Vec<MathNode>], environment: MatrixEnvironment) -> MathNode {
    use MatrixEnvironment as E;
    let aligned = matches!(environment, E::Aligned | E::Align | E::Gathered | E::Gather);
    let mut body = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            body.push(MathNode::Symbol { value: ";".into(), role: Some(SymbolRole::Punctuation) });
            body.push(MathNode::Space(1));
        }
        for (column, cell) in row.iter().enumerate() {
            if column > 0 && !aligned {
                body.push(MathNode::Symbol { value: ",".into(), role: Some(SymbolRole::Punctuation) });
                body.push(MathNode::Space(1));
            }
            // Aligned cells are one row split at `&`: their atoms space across the split.
            match linear(cell) {
                MathNode::Row(children) if aligned => body.extend(children),
                value => body.push(value),
            }
        }
    }
    let pair = match environment {
        E::Pmatrix => Some(("(", ")")),
        E::Bmatrix => Some(("[", "]")),
        E::BigBmatrix => Some(("{", "}")),
        E::Vmatrix => Some(("│", "│")),
        E::BigVmatrix => Some(("║", "║")),
        E::Cases => Some(("{", "")),
        _ => None,
    };
    let content = MathNode::Row(body);
    match pair {
        Some((l, r)) => MathNode::Delimited { left: l.into(), body: b(content), right: r.into() },
        None => content,
    }
}

/// `node` in parentheses when it is several atoms, so `/`, `^` and `√` take all of it.
fn group(node: MathNode) -> MathNode {
    let several = match &node {
        MathNode::Row(body) => body.iter().filter(|c| !matches!(c, MathNode::Space(_))).count() > 1,
        MathNode::Variant { body, .. } | MathNode::Color { body, .. } => matches!(body.as_ref(), MathNode::Row(_)),
        _ => false,
    };
    if several { MathNode::Delimited { left: "(".into(), body: b(node), right: ")".into() } } else { node }
}

fn symbol(value: &str) -> MathNode {
    MathNode::Symbol { value: value.into(), role: Some(SymbolRole::Ordinary) }
}

fn marked(node: &MathNode, combining: &str) -> Option<MathNode> {
    let marks = |text: &str| graphemes(text).into_iter().map(|g| format!("{g}{combining}")).collect::<String>();
    match node {
        MathNode::Symbol { value, role } => Some(MathNode::Symbol { value: marks(value), role: *role }),
        MathNode::Text(value) => Some(MathNode::Text(marks(value))),
        MathNode::Row(body) => Some(MathNode::Row(body.iter().map(|c| marked(c, combining)).collect::<Option<Vec<_>>>()?)),
        MathNode::Variant { variant, body } => Some(MathNode::Variant { variant: *variant, body: b(marked(body, combining)?) }),
        MathNode::Color { color, body } => Some(MathNode::Color { color: color.clone(), body: b(marked(body, combining)?) }),
        _ => None,
    }
}

/// The combining mark of `accent`: a macron over one grapheme, an overline over several.
fn mark(accent: AccentKind, body: &MathNode) -> &'static str {
    use AccentKind as A;
    match accent {
        A::Hat | A::Widehat => "\u{302}",
        A::Bar => match body {
            MathNode::Symbol { value, .. } if graphemes(value).len() == 1 => "\u{304}",
            _ => "\u{305}",
        },
        A::Overline => "\u{305}",
        A::Underline => "\u{332}",
        A::Vec => "\u{20d7}",
        A::Tilde => "\u{303}",
        A::Dot => "\u{307}",
        A::Ddot => "\u{308}",
    }
}

fn spacing(accent: AccentKind) -> &'static str {
    use AccentKind as A;
    match accent {
        A::Hat | A::Widehat => "^",
        A::Bar | A::Overline => "‾",
        A::Underline => "_",
        A::Vec => "→",
        A::Tilde => "~",
        A::Dot => "˙",
        A::Ddot => "¨",
    }
}
