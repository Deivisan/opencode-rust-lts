//! Upstream's tests (`packages/latex/src/*.test.ts` in opencode 2.4.5), ported.

use oc_latex::*;
use std::collections::HashMap;

fn s(source: &str) -> String {
    render_latex_to_string(source, &RenderOptions::default()).unwrap()
}

fn strict(source: &str) -> String {
    render_latex_to_string(source, &RenderOptions::strict()).unwrap()
}

fn parse(source: &str) -> MathNode {
    parse_latex(source, &ParseOptions::default()).unwrap()
}

fn parse_strict(source: &str) -> Result<MathNode, LatexError> {
    parse_latex(source, &ParseOptions { strict: true, ..Default::default() })
}

fn sym(value: &str) -> MathNode {
    MathNode::Symbol { value: value.into(), role: Some(SymbolRole::Ordinary) }
}

fn text(value: &str) -> MathNode {
    MathNode::Text(value.into())
}

// ---- render.test.ts ----

#[test]
fn renders_a_fraction_with_a_centered_rule() {
    assert_eq!(s(r"\frac{x+1}{y-1}"), [" x + 1", "───────", " y - 1"].join("\n"));
}

#[test]
fn compacts_scripts_only_when_every_script_is_supported() {
    for (source, expected) in [
        (r"E = mc^2", "E = mc²"),
        (r"a_n", "aₙ"),
        (r"x_i^2", "x²ᵢ"),
        (r"x^{}", "x"),
        (r"x_{}", "x"),
        (r"x^{}_{}", "x"),
        (r"x^m_1", " m\nx\n 1"),
        (r"x^2_q", " 2\nx\n q"),
        (r"x^{\frac{1}{2}}_1", "  1\n ───\n  2\nx\n 1"),
    ] {
        assert_eq!(s(source), expected, "{source}");
    }
}

#[test]
fn respects_script_and_display_mode_options() {
    let o = |compact: bool, display: bool| RenderOptions { compact_scripts: compact, display_mode: display, ..Default::default() };
    assert_eq!(render_latex_to_string(r"x_i^2", &o(false, true)).unwrap(), " 2\nx\n i");
    assert_eq!(render_latex_to_string(r"\sum_1^n", &o(true, false)).unwrap(), "∑ⁿ₁");
    assert_eq!(render_latex_to_string(r"\sum_1^n", &o(false, true)).unwrap(), "n\n∑\n1");
}

#[test]
fn centers_binomials_around_an_empty_math_axis_row() {
    assert_eq!(s(r"P = \binom{n}{k}"), ["    ⎛ n ⎞", "P = ⎜   ⎟", "    ⎝ k ⎠"].join("\n"));
}

#[test]
fn renders_roots_with_a_vinculum() {
    assert_eq!(s(r"\sqrt{x^2+y^2}"), [" ╭───────", "╰╯x² + y²"].join("\n"));
}

#[test]
fn renders_matrices_with_stretching_delimiters() {
    assert_eq!(s(r"\begin{pmatrix}a & b \\ c & d\end{pmatrix}"), ["⎛a b⎞", "⎜   ⎟", "⎝c d⎠"].join("\n"));
}

#[test]
fn places_display_operator_limits_above_and_below() {
    assert_eq!(s(r"\sum_{i=1}^{n} i^2"), ["  n", "  ∑   i²", "i = 1"].join("\n"));
}

#[test]
fn returns_intrinsic_geometry_and_baseline() {
    let layout = render_latex(r"\frac{1}{2}", &RenderOptions::default()).unwrap();
    assert_eq!((layout.width, layout.height, layout.baseline), (3, 3, 1));
}

#[test]
fn renders_blackboard_calligraphic_and_fraktur_alphabets() {
    assert_eq!(s(r"\mathbb{R} \to \mathcal{C} \times \mathfrak{g}"), "ℝ → 𝒞 × 𝔤");
}

#[test]
fn preserves_inherited_styles_through_nested_variants_and_colors() {
    let layout = render_latex(r"\mathbf{\mathsf{\textcolor{red}{\mathit{x}}}}", &RenderOptions::default()).unwrap();
    assert_eq!(
        layout.cells[0][0],
        Some(MathCell { ch: "x".into(), style: Some(MathStyle { bold: Some(true), italic: Some(true), color: Some("red".into()), dim: None }) })
    );
}

#[test]
fn renders_nested_fractions_without_flattening_their_structure() {
    let result = s(r"\frac{1}{1+\frac{1}{x}}");
    assert_eq!(result.split('\n').count(), 5);
    assert!(result.matches('─').count() >= 10);
}

#[test]
fn renders_common_textbook_structures() {
    let result = s(r"\left[\frac{-b \pm \sqrt{b^2-4ac}}{2a}\right]");
    for part in ["±", "╰╯", "─", "⎡", "⎦"] {
        assert!(result.contains(part), "{part}");
    }
}

#[test]
fn places_fallback_combining_negation_after_the_base_symbol() {
    assert_eq!(s(r"\not\rightarrow").chars().collect::<Vec<_>>(), vec!['→', '\u{338}']);
}

#[test]
fn treats_square_brackets_as_ordinary_interval_delimiters() {
    assert_eq!(s(r"x\in[0,1]"), "x ∈ [0,1]");
    assert_eq!(s(r"[-1,1]"), "[-1,1]");
}

// ---- layout.test.ts ----

#[test]
fn empty_scripts_do_not_change_geometry() {
    for source in [r"\sqrt{x}", r"\begin{pmatrix}a&b\\c&d\end{pmatrix}", r"\underbrace{abcd}", r"\overbrace{abcd}", r"\sum"] {
        for scripts in ["^{}", "_{}", "^{}_{}"] {
            assert_eq!(s(&format!("{source}{scripts}")), s(source), "{source}{scripts}");
        }
    }
}

#[test]
fn centers_annotations_over_even_width_brace_junctions() {
    assert_eq!(s(r"\overbrace{abcd}^{n}"), [" n", "╭┴─╮", "abcd"].join("\n"));
    assert_eq!(s(r"\underbrace{abcd}_{n}"), ["abcd", "╰┬─╯", " n"].join("\n"));
}

#[test]
fn raises_powers_above_tall_matrix_delimiters() {
    assert_eq!(s(r"\begin{pmatrix}a&b\\c&d\end{pmatrix}^2"), ["     2", "⎛a b⎞", "⎜   ⎟", "⎝c d⎠"].join("\n"));
}

#[test]
fn keeps_piecewise_values_left_aligned() {
    assert_eq!(s(r"\begin{cases}x & x>0\\x^2+1 & x\le0\end{cases}"), ["⎧x       x > 0", "⎨", "⎩x² + 1  x ≤ 0"].join("\n"));
}

fn array(columns: &str, rows: Vec<Vec<MathNode>>) -> String {
    layout_math(&MathNode::Matrix { rows, environment: MatrixEnvironment::Array, columns: Some(columns.into()) }, &RenderOptions::default()).to_string()
}

#[test]
fn honors_array_column_alignment_and_continuous_separators() {
    assert_eq!(array("l|r", vec![vec![text("a"), text("wide")], vec![text("long"), text("b")]]), ["a    │ wide", "     │", "long │    b"].join("\n"));
}

#[test]
fn preserves_edge_rules_and_double_array_separators() {
    assert_eq!(array("|l||r|", vec![vec![text("a"), text("b")], vec![text("long"), text("c")]]), ["│ a    ││ b │", "│      ││   │", "│ long ││ c │"].join("\n"));
}

#[test]
fn aligns_continued_fraction_numerators() {
    for (align, first) in [(NumeratorAlign::Left, " 1"), (NumeratorAlign::Right, "     1")] {
        let node = MathNode::Fraction { numerator: Box::new(text("1")), denominator: Box::new(text("12345")), bar: true, numerator_align: Some(align) };
        assert_eq!(layout_math(&node, &RenderOptions::default()).to_string(), [first, "───────", " 12345"].join("\n"));
    }
}

#[test]
fn stretches_braces_and_places_annotations_outside_them() {
    for over in [true, false] {
        let node = MathNode::Scripts {
            base: Box::new(MathNode::Brace { body: Box::new(text("a + b + c")), over }),
            superscript: over.then(|| Box::new(text("n"))),
            subscript: (!over).then(|| Box::new(text("n"))),
        };
        let layout = layout_math(&node, &RenderOptions::default());
        let expected = if over { ["    n", "╭───┴───╮", "a + b + c"] } else { ["a + b + c", "╰───┬───╯", "    n"] };
        assert_eq!(layout.to_string(), expected.join("\n"));
        assert_eq!(layout.baseline, if over { 2 } else { 0 });
    }
}

// ---- root.test.ts ----

#[test]
fn root_preserves_body_and_index() {
    for (body_source, index_source) in [
        ("x", r"\frac{1}{2}"),
        ("x", r"\sqrt{n}"),
        ("x", "123456789"),
        ("x", r"\frac{123456789}{\frac{n}{m}}"),
        (r"\frac{a}{b}", "3"),
        (r"\sqrt{\frac{a}{b}}", r"\sqrt{\frac{n}{m}}"),
        (r"\text{界}", r"\text{次}"),
        ("", r"\frac{1}{2}"),
    ] {
        let colored = |c: &str| RenderOptions { color: Some(c.into()), ..Default::default() };
        let body = render_latex(body_source, &colored("red")).unwrap();
        let index = render_latex(index_source, &colored("blue")).unwrap();
        let root = render_latex(&format!(r"\sqrt[\textcolor{{blue}}{{{index_source}}}]{{\textcolor{{red}}{{{body_source}}}}}"), &RenderOptions::default()).unwrap();
        let body_x = root.width - body.width;
        let body_y = root.height - body.height;
        assert_eq!(root.cells.len(), root.height);
        assert_eq!(root.baseline, body_y + body.baseline);
        assert!(body_x > index.width);
        assert!(body_y >= index.height);
        for row in &root.cells {
            assert_eq!(row.len(), root.width);
        }
        for (y, row) in body.cells.iter().enumerate() {
            for (x, cell) in row.iter().enumerate() {
                assert_eq!(&root.cells[body_y + y][body_x + x], cell);
            }
        }
        for (y, row) in index.cells.iter().enumerate() {
            for (x, cell) in row.iter().enumerate() {
                assert_eq!(&root.cells[y][x], cell);
            }
        }
        let count = |l: &MathLayout, color: Option<&str>| l.cells.iter().flatten().flatten().filter(|c| color.is_none_or(|k| c.style.as_ref().and_then(|s| s.color.as_deref()) == Some(k))).count();
        assert_eq!(count(&root, Some("red")), count(&body, None));
        assert_eq!(count(&root, Some("blue")), count(&index, None));
    }
}

#[test]
fn connects_each_nested_overbar_to_a_full_height_stem() {
    let root = render_latex(r"\sqrt{\sqrt{\sqrt{x}}}", &RenderOptions::default()).unwrap();
    assert_eq!(root.to_string(), [" ╭─────", " │ ╭───", " │ │ ╭─", "╰╯╰╯╰╯x"].join("\n"));
    assert_eq!((root.height, root.baseline), (4, 3));
    for depth in 0..3 {
        for y in depth..root.height {
            assert!(root.cells[y][depth * 2 + 1].is_some());
        }
    }
    assert_eq!(root.cells.iter().flatten().flatten().filter(|c| c.ch == "x").count(), 1);
}

#[test]
fn extends_a_fraction_root_below_the_math_axis_without_moving_its_baseline() {
    let root = render_latex(r"\sqrt{\frac{a}{b}}", &RenderOptions::default()).unwrap();
    assert_eq!(root.to_string(), [" ╭───", " │ a", " │───", "╰╯ b"].join("\n"));
    assert_eq!((root.height, root.baseline), (4, 2));
}

#[test]
fn uses_the_same_connected_root_construction() {
    for (source, expected) in [
        (r"\sqrt{x}", vec![" ╭─", "╰╯x"]),
        (r"\sqrt[3]{x}", vec!["3╭─", "╰╯x"]),
        (r"\sqrt[\frac{1}{2}]{x}", vec![" 1", "───", " 2 ╭─", "  ╰╯x"]),
        (r"\sqrt[\sqrt{n}]{x}", vec![" ╭─", "╰╯n╭─", "  ╰╯x"]),
    ] {
        assert_eq!(s(source), expected.join("\n"), "{source}");
    }
}

// ---- parser-render.test.ts ----

#[test]
fn renders_supported_syntax_without_leaking_or_losing_tokens() {
    for (source, expected) in [
        (r"\|v\|", "║v║"),
        (r"\left\|v\right\|", "║v║"),
        (r"\left|v\right|", "│v│"),
        (r"\left(A\rightarrow B\right)", "(A → B)"),
        (r"\left\lbrace x\right\rbrace", "{x}"),
        (r"\operatorname{arg\,max} x", "arg max x"),
        (r"\textrm{if }x", "if x"),
        (r"\displaylines{x=1\\y=2}", "x = 1\n\ny = 2"),
    ] {
        assert_eq!(strict(source), expected, "{source}");
    }
}

#[test]
fn renders_empty_aligned_cells_like_explicitly_empty_groups() {
    assert_eq!(strict(r"\begin{aligned}&=x\\&=y\end{aligned}"), strict(r"\begin{aligned}{}&=x\\{}&=y\end{aligned}"));
}

// ---- inline.test.ts ----

#[test]
fn renders_inline_math_on_one_row() {
    for (source, expected) in [
        ("E=mc^2", "E = mc²"),
        ("\\frac{a}{b}", "a/b"),
        ("\\frac{1}{1+x}", "1/(1 + x)"),
        ("\\sqrt{x}", "√x"),
        ("\\sqrt[3]{x}", "∛x"),
        ("\\begin{pmatrix}a&b\\\\c&d\\end{pmatrix}", "(a, b; c, d)"),
        ("\\hat{x}", "x\u{302}"),
        ("\\sum_{i=1}^{n} i^2", "∑ⁿᵢ₌₁ i²"),
        ("x_{ij}^{ab}", "xᵃᵇᵢⱼ"),
        ("x^{\\frac{1}{2}}", "x^(1/2)"),
        ("\\mathbb{R}^n", "ℝⁿ"),
        ("\\alpha+\\beta", "α + β"),
    ] {
        assert_eq!(inline_latex_text(source).as_deref(), Some(expected), "{source}");
    }
}

#[test]
fn leaves_unparseable_inline_math_unrendered() {
    for source in ["", " ", "\\frac{a}", "\\unknowncommand"] {
        assert_eq!(inline_latex_text(source), None, "{source:?}");
    }
}

#[test]
fn keeps_display_math_letter_scripts_stacked() {
    assert_eq!(render_latex("x^{ab}", &RenderOptions::default()).unwrap().height, 2);
}

// ---- parser.test.ts ----

#[test]
fn parses_fractions_and_scripts_structurally() {
    let MathNode::Fraction { numerator, denominator, bar: true, .. } = parse(r"\frac{x^2+1}{y_0}") else { panic!() };
    assert!(matches!(*numerator, MathNode::Row(_)));
    assert!(matches!(*denominator, MathNode::Scripts { .. }));
}

#[test]
fn parses_matrix_environments_into_rows_and_cells() {
    assert_eq!(
        parse(r"\begin{pmatrix}a & b \\ c & d\end{pmatrix}"),
        MathNode::Matrix { rows: vec![vec![sym("a"), sym("b")], vec![sym("c"), sym("d")]], environment: MatrixEnvironment::Pmatrix, columns: None }
    );
}

#[test]
fn accepts_array_column_specs_and_starred_alignment_environments() {
    let MathNode::Matrix { rows, environment: MatrixEnvironment::Array, columns } = parse(r"\begin{array}{cc}a & b \\ c & d\end{array}") else { panic!() };
    assert_eq!(columns.as_deref(), Some("cc"));
    assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 2]);
    assert!(matches!(parse(r"\begin{align*}a &= b \\ c &= d\end{align*}"), MathNode::Matrix { environment: MatrixEnvironment::Align, .. }));
}

fn values(node: &MathNode) -> Vec<String> {
    match node {
        MathNode::Row(body) => body.iter().filter_map(|c| if let MathNode::Symbol { value, .. } = c { Some(value.clone()) } else { None }).collect(),
        _ => vec![],
    }
}

#[test]
fn preserves_double_norm_delimiters_without_changing_single_bars() {
    assert_eq!(values(&parse_strict(r"\|v\|").unwrap()), vec!["║", "v", "║"]);
    assert!(matches!(parse_strict(r"\left\|v\right\|").unwrap(), MathNode::Delimited { left, right, .. } if left == "║" && right == "║"));
    assert!(matches!(parse_strict(r"\left|v\right|").unwrap(), MathNode::Delimited { left, right, .. } if left == "│" && right == "│"));
}

#[test]
fn matches_the_whole_right_command_and_keeps_nested_delimiters() {
    let MathNode::Delimited { left, body, right } = parse_strict(r"\left(A\rightarrow B\right)").unwrap() else { panic!() };
    assert_eq!((left.as_str(), right.as_str()), ("(", ")"));
    assert_eq!(values(&body), vec!["A", "→", "B"]);
    let MathNode::Delimited { body, .. } = parse(r"\left(\left[A\right]\rightharpoonup B\right)") else { panic!() };
    let MathNode::Row(children) = *body else { panic!() };
    assert!(matches!(children[0], MathNode::Delimited { .. }));
    assert!(parse_strict(r"\left(A\rightarrow B").unwrap_err().message.contains("Missing \\right"));
    assert!(parse_strict(r"\left(A\rightward B\right)").unwrap_err().message.contains("Unsupported command \\rightward"));
}

#[test]
fn accepts_empty_leading_interior_and_trailing_environment_cells() {
    let empty = || MathNode::Row(vec![]);
    let MathNode::Matrix { rows, environment: MatrixEnvironment::Aligned, .. } = parse_strict(r"\begin{aligned}&=x\\&=y\end{aligned}").unwrap() else { panic!() };
    assert_eq!(rows[0][0], empty());
    assert_eq!(values(&rows[0][1]), vec!["=", "x"]);
    assert_eq!(rows[1][0], empty());
    let MathNode::Matrix { rows, .. } = parse_strict(r"\begin{matrix}a&&\\&b&\end{matrix}").unwrap() else { panic!() };
    assert_eq!(rows, vec![vec![sym("a"), empty(), empty()], vec![empty(), sym("b"), empty()]]);
    assert!(matches!(parse(r"\begin{matrix}a\\\end{matrix}"), MathNode::Matrix { rows, .. } if rows == vec![vec![sym("a")]]));
    assert!(matches!(parse(r"\begin{matrix}\\\end{matrix}"), MathNode::Matrix { rows, .. } if rows == vec![vec![empty()]]));
}

#[test]
fn parses_displaylines_as_separate_gathered_rows() {
    let MathNode::Matrix { rows, environment: MatrixEnvironment::Gathered, .. } = parse_strict(r"\displaylines{x=1\\y=2}").unwrap() else { panic!() };
    assert_eq!(values(&rows[0][0]), vec!["x", "=", "1"]);
    assert_eq!(values(&rows[1][0]), vec!["y", "=", "2"]);
    assert!(parse_strict(r"\displaylines[l]{x\\y}").is_err());
    assert!(parse_strict(r"\displaylines{x\\y").is_err());
}

#[test]
fn parses_continued_fraction_alignment_before_its_arguments() {
    for (option, align) in [("", None), ("[]", None), ("[l]", Some(NumeratorAlign::Left)), ("[r]", Some(NumeratorAlign::Right))] {
        assert_eq!(
            parse_strict(&format!(r"\cfrac{option}{{1}}{{23}}")).unwrap(),
            MathNode::Fraction { numerator: Box::new(sym("1")), denominator: Box::new(MathNode::Row(vec![sym("2"), sym("3")])), bar: true, numerator_align: align }
        );
    }
    for option in ["[c]", "[lr]", "[left]", "[l"] {
        assert_eq!(parse_strict(&format!(r"\cfrac{option}{{1}}{{2}}")).unwrap_err().kind, LatexErrorKind::Parse, "{option}");
    }
}

#[test]
fn retains_normalized_array_columns() {
    assert!(matches!(parse_strict(r"\begin{array}{ | l || c r | }a&b&c\end{array}").unwrap(), MathNode::Matrix { columns: Some(c), .. } if c == "|l||cr|"));
    for columns in ["", "||", "p{2cm}", "*{2}{c}", "c@{}c", "lXr"] {
        assert!(parse_strict(&format!(r"\begin{{array}}{{{columns}}}a\end{{array}}")).is_err(), "{columns}");
    }
    assert!(parse_strict(r"\begin{array}a&b\end{array}").is_err());
}

#[test]
fn emits_structural_braces_while_keeping_annotations_as_scripts() {
    let MathNode::Scripts { base, superscript, .. } = parse_strict(r"\overbrace{a+b}^{n}").unwrap() else { panic!() };
    assert!(matches!(*base, MathNode::Brace { over: true, .. }));
    assert_eq!(superscript.as_deref(), Some(&sym("n")));
    let MathNode::Scripts { base, subscript, .. } = parse_strict(r"\underbrace{x}_{k}").unwrap() else { panic!() };
    assert!(matches!(*base, MathNode::Brace { over: false, .. }));
    assert_eq!(subscript.as_deref(), Some(&sym("k")));
}

#[test]
fn recognizes_named_braces_and_rejects_unsupported_delimiter_commands_in_strict_mode() {
    assert!(matches!(parse_strict(r"\left\lbrace x\right\rbrace").unwrap(), MathNode::Delimited { left, right, .. } if left == "{" && right == "}"));
    assert_eq!(values(&parse_strict(r"\lbrace x\rbrace").unwrap()), vec!["{", "x", "}"]);
    for source in [r"\left\unknown x\right)", r"\left(x\right\unknown", r"\big\unknown", r"\left(x\middle\unknown y\right)"] {
        assert!(parse_strict(source).unwrap_err().message.contains("Unsupported delimiter \\unknown"), "{source}");
    }
}

#[test]
fn expands_user_macros() {
    let macros = HashMap::from([("\\R".to_string(), r"\mathbb{R}".to_string())]);
    assert!(matches!(parse_latex(r"\R \to \R", &ParseOptions { macros, ..Default::default() }).unwrap(), MathNode::Row(_)));
}

#[test]
fn reports_useful_strict_mode_errors() {
    assert_eq!(parse_strict(r"\definitelyUnknown{x}").unwrap_err().kind, LatexErrorKind::Parse);
}

#[test]
fn keeps_escaped_braces_inside_raw_text_groups() {
    assert_eq!(parse(r"\text{left \{ only}"), text("left { only"));
    assert_eq!(parse(r"\text{right \} only}"), text("right } only"));
}

#[test]
fn supports_starred_named_operators_and_limits_modifiers() {
    let base = |n: MathNode| if let MathNode::Scripts { base, .. } = n { *base } else { panic!() };
    assert_eq!(base(parse(r"\operatorname*{arg\,max}_{x}")), MathNode::Operator { value: "arg max".into(), limits: true });
    assert_eq!(base(parse(r"\int\limits_0^1")), MathNode::Operator { value: "∫".into(), limits: true });
    assert_eq!(base(parse(r"\sum\nolimits_{i=1}")), MathNode::Operator { value: "∑".into(), limits: false });
}

#[test]
fn interprets_operator_spacing_and_preserves_roman_text_whitespace() {
    assert_eq!(parse_strict(r"\operatorname{arg\,max}").unwrap(), MathNode::Operator { value: "arg max".into(), limits: false });
    assert_eq!(parse_strict(r"\textrm{ if }").unwrap(), MathNode::Variant { variant: MathVariant::Normal, body: Box::new(text(" if ")) });
}

#[test]
fn accepts_the_control_space_in_strict_mode() {
    assert_eq!(parse_strict(r"a\ b").unwrap(), MathNode::Row(vec![sym("a"), MathNode::Space(1), sym("b")]));
    assert!(parse_strict(r"\forall \varepsilon>0\ \exists K\in\mathbb{N}").is_ok());
    for whitespace in ["\n", "\t", "\r\n"] {
        assert_eq!(parse_strict(&format!("a\\{whitespace}b")).unwrap(), MathNode::Row(vec![sym("a"), MathNode::Space(1), sym("b")]));
    }
}

#[test]
fn bounds_source_and_recursive_macro_expansion() {
    let err = parse_latex("12345", &ParseOptions { max_source_length: Some(4), ..Default::default() }).unwrap_err();
    assert!(err.message.contains("4-character limit"));
    let macros = HashMap::from([("a".to_string(), r"\a\a".to_string())]);
    let err = parse_latex(r"\a", &ParseOptions { macros, max_expanded_length: Some(64), ..Default::default() }).unwrap_err();
    assert!(err.message.contains("64-character limit"));
    let macros = HashMap::from([("a".to_string(), "{{x}}".to_string())]);
    let err = parse_latex(r"\a", &ParseOptions { macros, max_depth: Some(1), ..Default::default() }).unwrap_err();
    assert!(err.message.contains("1-level limit"));
    assert_eq!(parse_latex("x", &ParseOptions { max_source_length: Some(0), ..Default::default() }).unwrap_err().kind, LatexErrorKind::Range);
    // The default limit: 100 000 characters.
    assert!(parse_latex(&"x".repeat(100_001), &ParseOptions::default()).unwrap_err().message.contains("100000-character limit"));
}

#[test]
fn fails_quickly_when_malformed_environments_cannot_advance() {
    assert!(parse_latex(r"\begin{matrix}]", &ParseOptions::default()).unwrap_err().message.contains("Missing \\end{matrix}"));
    assert!(parse_latex(r"\begin{matrix}x}", &ParseOptions::default()).unwrap_err().message.contains("Unexpected \"}\" in matrix"));
    assert!(parse_latex(r"\begin{matrix}&}", &ParseOptions::default()).unwrap_err().message.contains("Unexpected \"}\" in matrix"));
}

#[test]
fn bounds_structural_nesting_with_a_parse_error_instead_of_overflowing_the_stack() {
    let source = format!("{}x{}", "{".repeat(80), "}".repeat(80));
    let o = ParseOptions { max_depth: Some(64), ..Default::default() };
    assert!(parse_latex(&source, &o).unwrap_err().message.contains("64-level limit"));
    assert!(parse_latex(&format!("{}x", r"\frac".repeat(80)), &o).unwrap_err().message.contains("64-level limit"));
    // At the default limit the layout still has the stack it needs.
    assert!(render_latex(&format!("{}x{}", "{".repeat(255), "}".repeat(255)), &RenderOptions::default()).is_ok());
    assert!(render_latex(&format!("{}x", r"\sqrt".repeat(200)), &RenderOptions::default()).is_ok());
}
