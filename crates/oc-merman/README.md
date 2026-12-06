# oc-merman

Mermaid diagrams as styled terminal cells, for the built-in `opencode.merman` TUI plugin. A port of upstream
`packages/merman` (opencode 2.4.5), taken from the Rust port of it that ships in the same release
(`packages/cli-rs/crates/mermaid`) with its host bindings replaced: the crate takes a `Palette` and returns rows
of styled runs, and oc-tui draws them in the Markdown.

`render(source, width, &palette)` detects the diagram from its first meaningful line and lays it out for
`min(120, width)` columns (`layoutMaxWidth`): flowcharts (`flowchart`/`graph` in every direction; boxes,
rounded, stadium, subroutine, database and decision nodes; solid, dotted, thick, two-way and invisible edges with
labels; subgraphs with their own direction; `classDef`, `class`, `style` and `linkStyle` accepted and ignored), sequence
diagrams (participants and actors, every arrow kind, notes, activations, `autonumber`, `box`, `alt`/`else` and
`loop`), state diagrams (`stateDiagram`/`-v2`: composites, choices, notes, `direction`), timelines, `gitGraph` and
Gantt charts. Horizontal flowcharts that do not fit fold to top-down, as upstream does. It answers:

- `Rendered::Diagram`: the rows, and the width upstream measures (`getTextSize().width`, blanks the layout wrote
  included), which decides whether a diagram fits a narrower view;
- `Rendered::Syntax { kind, prefix }`: a statement upstream does not support (`MermaidSyntaxError`); `prefix` is
  the diagram of the lines before it when only blank lines follow (a fence still streaming in);
- `Rendered::Code`: not a diagram, too large for the canvas (250,000 cells), or a layout dead end; the caller
  keeps the code block.

`Palette::new(&PaletteInput)` is `createOpenCodeDiagramPalette`; oc-tui resolves its input from the theme
(`resolveOpenCodeDiagramPalette`).

Tests: `tests/oracle.rs` renders the 502 cases of `tests/fixtures/corpus.json`, recorded from the 2.4.5
TypeScript renderer (`createMermaidCodeBlockRenderer`): every Mermaid source in upstream's merman tests and
layout-audit fixtures at terminal widths 120 and 40, compared line by line and style by style. The same sources
were also checked at widths 110, 100, 96, 80, 74, 56 and 36 (1,757 cases, all equal). `tests/limits.rs` keeps
hostile diagrams (self-nesting groups, a hundred parallel labelled transitions, a Gantt axis that cannot move)
bounded in time.
