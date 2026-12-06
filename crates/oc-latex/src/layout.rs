//! Laying math out on terminal cells (`layout.ts`).

use crate::text::{cell_width, graphemes};
use crate::types::*;

#[derive(Clone, Debug)]
struct Bx {
    width: usize,
    height: usize,
    baseline: usize,
    cells: Vec<Vec<Option<MathCell>>>,
}

#[derive(Clone, Debug)]
struct Ctx {
    display_mode: bool,
    compact_scripts: bool,
    inline: bool,
    style: Option<MathStyle>,
    variant: Option<MathVariant>,
}

fn superscript(c: char) -> Option<&'static str> {
    Some(match c {
        '0' => "⁰",
        '1' => "¹",
        '2' => "²",
        '3' => "³",
        '4' => "⁴",
        '5' => "⁵",
        '6' => "⁶",
        '7' => "⁷",
        '8' => "⁸",
        '9' => "⁹",
        '+' => "⁺",
        '-' => "⁻",
        '=' => "⁼",
        '(' => "⁽",
        ')' => "⁾",
        'n' => "ⁿ",
        'i' => "ⁱ",
        _ => return None,
    })
}

fn subscript(c: char) -> Option<&'static str> {
    Some(match c {
        '0' => "₀",
        '1' => "₁",
        '2' => "₂",
        '3' => "₃",
        '4' => "₄",
        '5' => "₅",
        '6' => "₆",
        '7' => "₇",
        '8' => "₈",
        '9' => "₉",
        '+' => "₊",
        '-' => "₋",
        '=' => "₌",
        '(' => "₍",
        ')' => "₎",
        'a' => "ₐ",
        'e' => "ₑ",
        'h' => "ₕ",
        'i' => "ᵢ",
        'j' => "ⱼ",
        'k' => "ₖ",
        'l' => "ₗ",
        'm' => "ₘ",
        'n' => "ₙ",
        'o' => "ₒ",
        'p' => "ₚ",
        'r' => "ᵣ",
        's' => "ₛ",
        't' => "ₜ",
        'u' => "ᵤ",
        'v' => "ᵥ",
        'x' => "ₓ",
        _ => return None,
    })
}

/// Inline math has no room for stacked scripts, so it also takes the characters that read well only at text size.
fn inline_superscript(c: char) -> Option<&'static str> {
    Some(match c {
        'a' => "ᵃ",
        'b' => "ᵇ",
        'c' => "ᶜ",
        'd' => "ᵈ",
        'e' => "ᵉ",
        'f' => "ᶠ",
        'g' => "ᵍ",
        'h' => "ʰ",
        'j' => "ʲ",
        'k' => "ᵏ",
        'l' => "ˡ",
        'm' => "ᵐ",
        'o' => "ᵒ",
        'p' => "ᵖ",
        'r' => "ʳ",
        's' => "ˢ",
        't' => "ᵗ",
        'u' => "ᵘ",
        'v' => "ᵛ",
        'w' => "ʷ",
        'x' => "ˣ",
        'y' => "ʸ",
        'z' => "ᶻ",
        'A' => "ᴬ",
        'B' => "ᴮ",
        'D' => "ᴰ",
        'E' => "ᴱ",
        'G' => "ᴳ",
        'H' => "ᴴ",
        'I' => "ᴵ",
        'J' => "ᴶ",
        'K' => "ᴷ",
        'L' => "ᴸ",
        'M' => "ᴹ",
        'N' => "ᴺ",
        'O' => "ᴼ",
        'P' => "ᴾ",
        'R' => "ᴿ",
        'T' => "ᵀ",
        'U' => "ᵁ",
        'V' => "ⱽ",
        'W' => "ᵂ",
        'α' => "ᵅ",
        'β' => "ᵝ",
        'γ' => "ᵞ",
        'δ' => "ᵟ",
        'ε' => "ᵋ",
        'θ' => "ᶿ",
        'ι' => "ᶥ",
        'ϕ' => "ᵠ",
        'φ' => "ᵠ",
        'χ' => "ᵡ",
        '′' => "′",
        _ => return None,
    })
}

fn inline_subscript(c: char) -> Option<&'static str> {
    Some(match c {
        'β' => "ᵦ",
        'γ' => "ᵧ",
        'ρ' => "ᵨ",
        'ϕ' => "ᵩ",
        'φ' => "ᵩ",
        'χ' => "ᵪ",
        _ => return None,
    })
}

/// Lay `node` out (`layoutMath`).
pub fn layout_math(node: &MathNode, options: &RenderOptions) -> MathLayout {
    let ctx = Ctx {
        display_mode: options.display_mode,
        compact_scripts: options.compact_scripts,
        inline: options.inline,
        style: options.color.as_ref().filter(|c| !c.is_empty()).map(|c| MathStyle { color: Some(c.clone()), ..Default::default() }),
        variant: None,
    };
    let b = layout_node(node, &ctx);
    MathLayout { width: b.width, height: b.height, baseline: b.baseline, cells: b.cells }
}

fn layout_node(node: &MathNode, ctx: &Ctx) -> Bx {
    match node {
        MathNode::Row(body) => layout_row(body, ctx),
        MathNode::Symbol { value, .. } | MathNode::Text(value) | MathNode::Operator { value, .. } => text_box(&apply_variant(value, ctx.variant), ctx.style.as_ref()),
        MathNode::Space(width) => blank((*width).max(0) as usize, 1, 0),
        MathNode::Fraction { numerator, denominator, bar, numerator_align } => layout_fraction(numerator, denominator, *bar, *numerator_align, ctx),
        MathNode::Root { body, index } => layout_root(body, index.as_deref(), ctx),
        MathNode::Scripts { base, superscript, subscript } => layout_scripts(base, superscript.as_deref(), subscript.as_deref(), ctx),
        MathNode::Delimited { left, body, right } => layout_delimited(left, body, right, ctx),
        MathNode::Matrix { rows, environment, columns } => layout_matrix(rows, *environment, columns.as_deref(), ctx),
        MathNode::Brace { body, over } => layout_brace(body, *over, ctx),
        MathNode::Accent { accent, body } => layout_accent(*accent, body, ctx),
        MathNode::Variant { variant, body } => layout_node(body, &with_variant(ctx, *variant)),
        MathNode::OverUnder { base, over, under } => layout_over_under(base, over.as_deref(), under.as_deref(), ctx),
        MathNode::Color { color, body } => {
            let mut style = ctx.style.clone().unwrap_or_default();
            style.color = Some(color.clone());
            layout_node(body, &Ctx { style: Some(style), ..ctx.clone() })
        }
    }
}

fn layout_row(nodes: &[MathNode], ctx: &Ctx) -> Bx {
    if nodes.is_empty() {
        return blank(0, 1, 0);
    }
    let mut boxes = Vec::new();
    let mut previous: Option<SymbolRole> = None;
    for (index, node) in nodes.iter().enumerate() {
        let raw = node_role(node);
        let role = normalize_binary_role(raw, previous, next_significant_role(nodes, index + 1));
        if needs_math_space(previous, role, boxes.len()) {
            boxes.push(blank(1, 1, 0));
        }
        boxes.push(layout_node(node, ctx));
        if !matches!(node, MathNode::Space(_)) {
            previous = Some(role.unwrap_or(SymbolRole::Ordinary));
        }
    }
    hpack(&boxes)
}

fn layout_fraction(numerator: &MathNode, denominator: &MathNode, bar: bool, align: Option<NumeratorAlign>, ctx: &Ctx) -> Bx {
    let numerator = layout_node(numerator, ctx);
    let denominator = layout_node(denominator, ctx);
    let width = numerator.width.max(denominator.width) + 2;
    // Barless fractions (binomials) still reserve an axis row so surrounding atoms and their stretching parentheses
    // align between the two entries.
    let gap = 1;
    let height = numerator.height + denominator.height + gap;
    // TeX places a fraction's math axis on its rule (or the equivalent empty axis row for a binomial).
    let baseline = numerator.height;
    let mut result = blank(width, height, baseline);
    let x = match align {
        Some(NumeratorAlign::Left) => 1,
        Some(NumeratorAlign::Right) => width - numerator.width - 1,
        None => (width - numerator.width) / 2,
    };
    overlay(&mut result, &numerator, x as i64, 0);
    if bar {
        draw_horizontal(&mut result, numerator.height, 0, width, "─", ctx.style.as_ref());
    }
    overlay(&mut result, &denominator, ((width - denominator.width) / 2) as i64, (numerator.height + gap) as i64);
    result
}

fn layout_root(body: &MathNode, index: Option<&MathNode>, ctx: &Ctx) -> Bx {
    let body = layout_node(body, ctx);
    let index = index.map(|i| layout_node(i, ctx));
    let index_width = index.as_ref().map(|i| i.width.saturating_sub(1)).unwrap_or(0);
    // The index ends beside the overbar, never inside the hook or radicand.
    let top = index.as_ref().map(|i| i.height).unwrap_or(1).saturating_sub(1);
    let body_x = index_width + 2;
    let width = body_x + body.width;
    let height = top + body.height + 1;
    let baseline = top + body.baseline + 1;
    let mut result = blank(width, height, baseline);
    let st = ctx.style.as_ref();
    set_cell(&mut result, body_x as i64 - 1, top as i64, "╭", st);
    draw_horizontal(&mut result, top, body_x, body.width, "─", st);
    for y in top + 1..height.saturating_sub(1) {
        set_cell(&mut result, body_x as i64 - 1, y as i64, "│", st);
    }
    set_cell(&mut result, body_x as i64 - 2, height as i64 - 1, "╰", st);
    set_cell(&mut result, body_x as i64 - 1, height as i64 - 1, "╯", st);
    overlay(&mut result, &body, body_x as i64, top as i64 + 1);
    if let Some(index) = &index {
        overlay(&mut result, index, 0, 0);
    }
    result
}

fn layout_scripts(base: &MathNode, superscript: Option<&MathNode>, subscript: Option<&MathNode>, ctx: &Ctx) -> Bx {
    let superscript = superscript.filter(|n| simple_node_text(n).as_deref() != Some(""));
    let subscript = subscript.filter(|n| simple_node_text(n).as_deref() != Some(""));
    if matches!(base, MathNode::Brace { .. }) || (matches!(base, MathNode::Operator { limits: true, .. }) && ctx.display_mode) {
        return layout_over_under(base, superscript, subscript, ctx);
    }
    let base_box = layout_node(base, ctx);
    if ctx.compact_scripts && base_box.height == 1 {
        let sup = match superscript {
            Some(n) => script_text(n, true, ctx.inline),
            None => Some(String::new()),
        };
        let sub = match subscript {
            Some(n) => script_text(n, false, ctx.inline),
            None => Some(String::new()),
        };
        if let (Some(sup), Some(sub)) = (sup, sub) {
            return hpack(&[base_box, text_box(&(sup + &sub), ctx.style.as_ref())]);
        }
    }
    let sup = superscript.map(|n| layout_node(n, ctx));
    let sub = subscript.map(|n| layout_node(n, ctx));
    let script_width = sup.as_ref().map(|b| b.width).unwrap_or(0).max(sub.as_ref().map(|b| b.width).unwrap_or(0));
    let top = sup.as_ref().map(|b| b.height).unwrap_or(0);
    let bottom = sub.as_ref().map(|b| b.height).unwrap_or(0);
    let width = base_box.width + script_width;
    let height = top + base_box.height + bottom;
    let baseline = top + base_box.baseline;
    let mut result = blank(width, height, baseline);
    overlay(&mut result, &base_box, 0, top as i64);
    if let Some(s) = &sup {
        overlay(&mut result, s, base_box.width as i64, 0);
    }
    if let Some(s) = &sub {
        overlay(&mut result, s, base_box.width as i64, (top + base_box.height) as i64);
    }
    result
}

fn layout_over_under(base: &MathNode, over: Option<&MathNode>, under: Option<&MathNode>, ctx: &Ctx) -> Bx {
    let base = layout_node(base, ctx);
    let over = over.map(|n| layout_node(n, ctx));
    let under = under.map(|n| layout_node(n, ctx));
    let width = base.width.max(over.as_ref().map(|b| b.width).unwrap_or(0)).max(under.as_ref().map(|b| b.width).unwrap_or(0));
    let over_height = over.as_ref().map(|b| b.height).unwrap_or(0);
    let height = over_height + base.height + under.as_ref().map(|b| b.height).unwrap_or(0);
    let baseline = over_height + base.baseline;
    let mut result = blank(width, height, baseline);
    if let Some(o) = &over {
        overlay(&mut result, o, ((width - o.width) / 2) as i64, 0);
    }
    overlay(&mut result, &base, ((width - base.width) / 2) as i64, over_height as i64);
    if let Some(u) = &under {
        overlay(&mut result, u, ((width - u.width) / 2) as i64, (over_height + base.height) as i64);
    }
    result
}

fn layout_delimited(left: &str, body: &MathNode, right: &str, ctx: &Ctx) -> Bx {
    let body = layout_node(body, ctx);
    let l = delimiter_box(left, body.height, body.baseline, true, ctx.style.as_ref());
    let r = delimiter_box(right, body.height, body.baseline, false, ctx.style.as_ref());
    hpack(&[l, body, r])
}

fn layout_matrix(rows: &[Vec<MathNode>], environment: MatrixEnvironment, columns: Option<&str>, ctx: &Ctx) -> Bx {
    use MatrixEnvironment as E;
    let cell_rows: Vec<Vec<Bx>> = rows.iter().map(|r| r.iter().map(|c| layout_node(c, ctx)).collect()).collect();
    let letters: Option<Vec<char>> = columns.map(|c| c.chars().filter(|ch| matches!(ch, 'l' | 'c' | 'r')).collect());
    let rules: Vec<usize> = columns.map(|c| c.split(['l', 'c', 'r']).map(|r| r.chars().count()).collect()).unwrap_or_default();
    let column_count = letters.as_ref().map(Vec::len).unwrap_or(0).max(cell_rows.iter().map(Vec::len).max().unwrap_or(0));
    let column_widths: Vec<usize> = (0..column_count).map(|c| cell_rows.iter().map(|r| r.get(c).map(|b| b.width).unwrap_or(0)).max().unwrap_or(0)).collect();
    let row_ascents: Vec<usize> = cell_rows.iter().map(|r| r.iter().map(|c| c.baseline).max().unwrap_or(0)).collect();
    let row_descents: Vec<usize> = cell_rows.iter().map(|r| r.iter().map(|c| c.height - c.baseline - 1).max().unwrap_or(0)).collect();
    let row_heights: Vec<usize> = row_ascents.iter().zip(&row_descents).map(|(a, d)| a + 1 + d).collect();
    let aligned = matches!(environment, E::Aligned | E::Align);
    let column_gap = if environment == E::Cases || aligned { 2 } else { 1 };
    let gaps: Vec<usize> = (0..=column_count)
        .map(|boundary| {
            let edge = boundary == 0 || boundary == column_count;
            match rules.get(boundary).copied().unwrap_or(0) {
                0 if edge => 0,
                0 => column_gap,
                r => r + if edge { 1 } else { 2 },
            }
        })
        .collect();
    let width = column_widths.iter().sum::<usize>() + gaps.iter().sum::<usize>();
    let height = (row_heights.iter().sum::<usize>() + rows.len().saturating_sub(1)).max(1);
    let mut result = blank(width, height, height / 2);
    let mut y = 0;
    for (row_index, cells) in cell_rows.iter().enumerate() {
        let mut x = gaps[0];
        for column in 0..column_count {
            let column_width = column_widths[column];
            if let Some(cell) = cells.get(column) {
                let alignment = letters.as_ref().and_then(|l| l.get(column).copied()).unwrap_or(if environment == E::Cases {
                    'l'
                } else if aligned {
                    if column % 2 == 0 { 'r' } else { 'l' }
                } else {
                    'c'
                });
                let cell_x = x + match alignment {
                    'l' => 0,
                    'r' => column_width - cell.width,
                    _ => (column_width - cell.width) / 2,
                };
                let cell_y = y + row_ascents[row_index] - cell.baseline;
                overlay(&mut result, cell, cell_x as i64, cell_y as i64);
            }
            x += column_width + gaps[column + 1];
        }
        y += row_heights[row_index] + 1;
    }
    let mut boundary_x = 0;
    for (boundary, gap) in gaps.iter().enumerate().take(column_count + 1) {
        for rule in 0..rules.get(boundary).copied().unwrap_or(0) {
            for r in 0..height {
                set_cell(&mut result, (boundary_x + usize::from(boundary != 0) + rule) as i64, r as i64, "│", ctx.style.as_ref());
            }
        }
        boundary_x += gap + column_widths.get(boundary).copied().unwrap_or(0);
    }
    match matrix_delimiters(environment) {
        Some((l, r)) => {
            let baseline = result.baseline;
            hpack(&[delimiter_box(l, height, baseline, true, ctx.style.as_ref()), result, delimiter_box(r, height, baseline, false, ctx.style.as_ref())])
        }
        None => result,
    }
}

fn layout_brace(body: &MathNode, over: bool, ctx: &Ctx) -> Bx {
    let body = layout_node(body, ctx);
    let width = body.width.max(3);
    let mut result = blank(width, body.height + 1, body.baseline + usize::from(over));
    let y = if over { 0 } else { body.height };
    overlay(&mut result, &body, ((width - body.width) / 2) as i64, i64::from(over));
    let st = ctx.style.as_ref();
    draw_horizontal(&mut result, y, 0, width, "─", st);
    set_cell(&mut result, 0, y as i64, if over { "╭" } else { "╰" }, st);
    set_cell(&mut result, width as i64 - 1, y as i64, if over { "╮" } else { "╯" }, st);
    set_cell(&mut result, ((width - 1) / 2) as i64, y as i64, if over { "┴" } else { "┬" }, st);
    result
}

fn layout_accent(accent: AccentKind, body: &MathNode, ctx: &Ctx) -> Bx {
    use AccentKind as A;
    let body = layout_node(body, ctx);
    let st = ctx.style.as_ref();
    if accent == A::Underline {
        let mut result = blank(body.width, body.height + 1, body.baseline);
        overlay(&mut result, &body, 0, 0);
        draw_horizontal(&mut result, body.height, 0, body.width, "─", st);
        return result;
    }
    let mut result = blank(body.width, body.height + 1, body.baseline + 1);
    overlay(&mut result, &body, 0, 1);
    let mark = match accent {
        A::Hat | A::Widehat => {
            if body.width == 1 {
                "^"
            } else {
                "⌢"
            }
        }
        A::Bar | A::Overline => "─",
        A::Vec => "→",
        A::Tilde => "~",
        A::Dot => "·",
        _ => "¨",
    };
    if matches!(accent, A::Bar | A::Overline) {
        draw_horizontal(&mut result, 0, 0, body.width, mark, st);
    } else {
        let x = (body.width as i64 - cell_width(mark) as i64).div_euclid(2).max(0);
        set_cell(&mut result, x, 0, mark, st);
    }
    result
}

fn delimiter_box(delimiter: &str, height: usize, baseline: usize, left: bool, style: Option<&MathStyle>) -> Bx {
    if delimiter.is_empty() {
        return blank(0, height, baseline);
    }
    if height <= 1 {
        return text_box(delimiter, style);
    }
    let glyphs = delimiter_glyphs(delimiter);
    let width = glyphs.iter().map(|g| cell_width(g)).max().unwrap_or(0);
    let mut result = blank(width, height, baseline);
    for y in 0..height {
        let glyph = if y == 0 {
            glyphs[0]
        } else if y == height - 1 {
            glyphs[2]
        } else {
            glyphs[1]
        };
        set_cell(&mut result, 0, y as i64, glyph, style);
    }
    if (delimiter == "{" || delimiter == "}") && height >= 3 {
        set_cell(&mut result, 0, (height / 2) as i64, if left { "⎨" } else { "⎬" }, style);
    }
    result
}

fn delimiter_glyphs(delimiter: &str) -> [&str; 3] {
    match delimiter {
        "(" => ["⎛", "⎜", "⎝"],
        ")" => ["⎞", "⎟", "⎠"],
        "[" => ["⎡", "⎢", "⎣"],
        "]" => ["⎤", "⎥", "⎦"],
        "{" => ["⎧", "⎪", "⎩"],
        "}" => ["⎫", "⎪", "⎭"],
        "⌊" => ["│", "│", "⌊"],
        "⌋" => ["│", "│", "⌋"],
        "⌈" => ["⌈", "│", "│"],
        "⌉" => ["⌉", "│", "│"],
        "⟨" => ["/", "│", "\\"],
        "⟩" => ["\\", "│", "/"],
        other => [other, other, other],
    }
}

fn matrix_delimiters(environment: MatrixEnvironment) -> Option<(&'static str, &'static str)> {
    use MatrixEnvironment as E;
    Some(match environment {
        E::Pmatrix => ("(", ")"),
        E::Bmatrix => ("[", "]"),
        E::BigBmatrix => ("{", "}"),
        E::Vmatrix => ("│", "│"),
        E::BigVmatrix => ("║", "║"),
        E::Cases => ("{", ""),
        _ => return None,
    })
}

fn hpack(boxes: &[Bx]) -> Bx {
    if boxes.is_empty() {
        return blank(0, 1, 0);
    }
    let ascent = boxes.iter().map(|b| b.baseline).max().unwrap_or(0);
    let descent = boxes.iter().map(|b| b.height - b.baseline - 1).max().unwrap_or(0);
    let width = boxes.iter().map(|b| b.width).sum();
    let mut result = blank(width, ascent + descent + 1, ascent);
    let mut x = 0;
    for b in boxes {
        overlay(&mut result, b, x as i64, (ascent - b.baseline) as i64);
        x += b.width;
    }
    result
}

fn text_box(text: &str, style: Option<&MathStyle>) -> Bx {
    let graphemes = graphemes(text);
    let width = graphemes.iter().map(|g| cell_width(g)).sum();
    let mut result = blank(width, 1, 0);
    let mut x = 0;
    for g in graphemes {
        set_cell(&mut result, x, 0, g, style);
        x += cell_width(g) as i64;
    }
    result
}

fn blank(width: usize, height: usize, baseline: usize) -> Bx {
    let height = height.max(1);
    Bx { width, height, baseline, cells: vec![vec![None; width]; height] }
}

fn overlay(target: &mut Bx, source: &Bx, x: i64, y: i64) {
    for sy in 0..source.height {
        for sx in 0..source.width {
            let Some(cell) = source.cells.get(sy).and_then(|r| r.get(sx)).and_then(Option::as_ref) else { continue };
            let (tx, ty) = (x + sx as i64, y + sy as i64);
            if tx < 0 || ty < 0 || tx as usize >= target.width || ty as usize >= target.height {
                continue;
            }
            target.cells[ty as usize][tx as usize] = Some(cell.clone());
        }
    }
}

fn draw_horizontal(b: &mut Bx, y: usize, x: usize, width: usize, ch: &str, style: Option<&MathStyle>) {
    for offset in 0..width {
        set_cell(b, (x + offset) as i64, y as i64, ch, style);
    }
}

fn set_cell(b: &mut Bx, x: i64, y: i64, ch: &str, style: Option<&MathStyle>) {
    if x < 0 || y < 0 || x as usize >= b.width || y as usize >= b.height {
        return;
    }
    b.cells[y as usize][x as usize] = Some(MathCell { ch: ch.to_string(), style: style.cloned() });
}

fn node_role(node: &MathNode) -> Option<SymbolRole> {
    match node {
        MathNode::Symbol { role, .. } => *role,
        MathNode::Operator { .. } => Some(SymbolRole::Operator),
        // Tall constructs need a terminal-cell side bearing. Treating them like operators gives their fraction
        // bars/radical hooks breathing room without adding padding inside the construct itself.
        MathNode::Fraction { .. } | MathNode::Root { .. } | MathNode::Matrix { .. } => Some(SymbolRole::Operator),
        MathNode::Scripts { base, .. } => node_role(base),
        _ => None,
    }
}

fn needs_math_space(previous: Option<SymbolRole>, current: Option<SymbolRole>, count: usize) -> bool {
    use SymbolRole as S;
    if count == 0 {
        return false;
    }
    if matches!(previous, Some(S::Punctuation | S::Opening)) || matches!(current, Some(S::Punctuation | S::Closing)) {
        return false;
    }
    matches!(previous, Some(S::Binary | S::Relation | S::Operator)) || matches!(current, Some(S::Binary | S::Relation | S::Operator))
}

fn normalize_binary_role(role: Option<SymbolRole>, previous: Option<SymbolRole>, next: Option<SymbolRole>) -> Option<SymbolRole> {
    use SymbolRole as S;
    if role != Some(S::Binary) {
        return role;
    }
    if previous.is_none()
        || matches!(previous, Some(S::Binary | S::Relation | S::Operator | S::Punctuation | S::Opening))
        || next.is_none()
        || matches!(next, Some(S::Binary | S::Relation | S::Punctuation | S::Closing))
    {
        return Some(S::Ordinary);
    }
    role
}

fn next_significant_role(nodes: &[MathNode], start: usize) -> Option<SymbolRole> {
    for node in nodes.iter().skip(start) {
        if matches!(node, MathNode::Space(_)) {
            continue;
        }
        return Some(node_role(node).unwrap_or(SymbolRole::Ordinary));
    }
    None
}

fn simple_node_text(node: &MathNode) -> Option<String> {
    match node {
        MathNode::Symbol { value, .. } | MathNode::Text(value) | MathNode::Operator { value, .. } => Some(value.clone()),
        MathNode::Row(body) => {
            let mut out = String::new();
            for child in body {
                out.push_str(&simple_node_text(child)?);
            }
            Some(out)
        }
        _ => None,
    }
}

/// A script as Unicode super- or subscript characters, or `None` when one of its characters has none (`scriptText`).
pub fn script_text(node: &MathNode, superscript_: bool, inline: bool) -> Option<String> {
    let value = simple_node_text(node)?;
    let mut result = String::new();
    for c in value.chars() {
        let mapped = if superscript_ { superscript(c) } else { subscript(c) }.or_else(|| {
            if !inline {
                None
            } else if superscript_ {
                inline_superscript(c)
            } else {
                inline_subscript(c)
            }
        })?;
        result.push_str(mapped);
    }
    Some(result)
}

fn with_variant(ctx: &Ctx, variant: MathVariant) -> Ctx {
    let mut style = ctx.style.clone().unwrap_or_default();
    match variant {
        MathVariant::Bold => style.bold = Some(true),
        MathVariant::Italic => style.italic = Some(true),
        _ => {}
    }
    Ctx { variant: Some(variant), style: Some(style), ..ctx.clone() }
}

fn apply_variant(value: &str, variant: Option<MathVariant>) -> String {
    use MathVariant as V;
    let Some(variant) = variant else { return value.to_string() };
    let range: (u32, u32, Option<u32>) = match variant {
        V::Normal | V::Bold | V::Italic => return value.to_string(),
        V::DoubleStruck => (0x1d538, 0x1d552, Some(0x1d7d8)),
        V::Script => (0x1d49c, 0x1d4b6, None),
        V::Fraktur => (0x1d504, 0x1d51e, None),
        V::Sans => (0x1d5a0, 0x1d5ba, Some(0x1d7e2)),
        V::Monospace => (0x1d670, 0x1d68a, Some(0x1d7f6)),
    };
    let exception = |c: char| -> Option<char> {
        Some(match (variant, c) {
            (V::DoubleStruck, 'C') => 'ℂ',
            (V::DoubleStruck, 'H') => 'ℍ',
            (V::DoubleStruck, 'N') => 'ℕ',
            (V::DoubleStruck, 'P') => 'ℙ',
            (V::DoubleStruck, 'Q') => 'ℚ',
            (V::DoubleStruck, 'R') => 'ℝ',
            (V::DoubleStruck, 'Z') => 'ℤ',
            (V::Script, 'B') => 'ℬ',
            (V::Script, 'E') => 'ℰ',
            (V::Script, 'F') => 'ℱ',
            (V::Script, 'H') => 'ℋ',
            (V::Script, 'I') => 'ℐ',
            (V::Script, 'L') => 'ℒ',
            (V::Script, 'M') => 'ℳ',
            (V::Script, 'R') => 'ℛ',
            (V::Script, 'e') => 'ℯ',
            (V::Script, 'g') => 'ℊ',
            (V::Script, 'o') => 'ℴ',
            (V::Fraktur, 'C') => 'ℭ',
            (V::Fraktur, 'H') => 'ℌ',
            (V::Fraktur, 'I') => 'ℑ',
            (V::Fraktur, 'R') => 'ℜ',
            (V::Fraktur, 'Z') => 'ℨ',
            _ => return None,
        })
    };
    value
        .chars()
        .map(|c| {
            if let Some(e) = exception(c) {
                return e;
            }
            let code = c as u32;
            let mapped = if (65..=90).contains(&code) {
                Some(range.0 + code - 65)
            } else if (97..=122).contains(&code) {
                Some(range.1 + code - 97)
            } else if let (Some(d), true) = (range.2, (48..=57).contains(&code)) {
                Some(d + code - 48)
            } else {
                None
            };
            mapped.and_then(char::from_u32).unwrap_or(c)
        })
        .collect()
}
