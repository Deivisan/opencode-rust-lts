# oc-latex

Unicode math for the terminal. A port of upstream `packages/latex` (`@opencode/latex`, opencode 2.4.5), which
the built-in `opencode.latex` TUI plugin uses to draw Markdown math.

`render_latex(source, &options)` parses TeX and lays it out as a grid of cells: fractions with a bar, roots
with a drawn radical, scripts (compact Unicode super/subscripts where they exist), limits under and over big
operators, stretched delimiters, `matrix`/`pmatrix`/`bmatrix`/`Bmatrix`/`vmatrix`/`Vmatrix`/`smallmatrix`, `cases`,
`aligned`/`align`/`gathered`/`gather` and `array` with rules, over/under braces, accents, the font
variants (`\mathbb`, `\mathcal`, `\mathfrak`, `\mathbf`, ...), `\text`, `\operatorname` and `\color`/`\textcolor`.
Strict mode fails on unknown commands; caller macros expand within upstream's limits on source length,
expansion count, expanded length and nesting depth.
`render_inline_latex` / `inline_latex_text` give the one-row form for inline math (`a/b`, `√x`,
`(a, b; c, d)`), or nothing when it does not render, so the caller shows the TeX as typed.

| module | upstream | contents |
|---|---|---|
| `parser` | `parser.ts` | `parse_latex`, caller macros, strict mode |
| `layout` | `layout.ts` | boxes, packing, scripts, fractions, roots, matrices, delimiters |
| `inline` | `inline.ts` | `linear`, `render_inline_latex`, `inline_latex_text` |
| `symbols` | `symbols.ts` | command, operator, accent and script tables |
| `limits` | `limits.ts` | source, expansion and depth limits |
| `text` | `layout.ts` (`cellWidth`) | cell widths, graphemes, JS whitespace and UTF-16 lengths |
| `types` | `types.ts` | `MathNode`, `MathLayout`, `MathCell`, `RenderOptions`, `LatexError` |

Deeply nested input runs on a thread with a larger stack, so the recursion depth upstream allows does not
overflow a default stack.

Tests: `tests/upstream.rs` ports upstream's latex tests; `tests/fixtures.rs` compares 380 formulas recorded from
the 2.4.5 package (`tests/fixtures/latex.json`: strict display geometry, text and cell styles, non-strict text
and the inline form).
