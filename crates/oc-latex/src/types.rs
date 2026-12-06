use std::collections::HashMap;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathVariant {
    Normal,
    Bold,
    Italic,
    Sans,
    Monospace,
    DoubleStruck,
    Script,
    Fraktur,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolRole {
    Ordinary,
    Binary,
    Relation,
    Operator,
    Punctuation,
    Opening,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatrixEnvironment {
    Matrix,
    Pmatrix,
    Bmatrix,
    BigBmatrix,
    Vmatrix,
    BigVmatrix,
    Cases,
    Aligned,
    Align,
    Gathered,
    Gather,
    Smallmatrix,
    Array,
}

impl MatrixEnvironment {
    pub const ALL: [MatrixEnvironment; 13] = [
        MatrixEnvironment::Matrix,
        MatrixEnvironment::Pmatrix,
        MatrixEnvironment::Bmatrix,
        MatrixEnvironment::BigBmatrix,
        MatrixEnvironment::Vmatrix,
        MatrixEnvironment::BigVmatrix,
        MatrixEnvironment::Cases,
        MatrixEnvironment::Aligned,
        MatrixEnvironment::Align,
        MatrixEnvironment::Gathered,
        MatrixEnvironment::Gather,
        MatrixEnvironment::Smallmatrix,
        MatrixEnvironment::Array,
    ];

    pub fn name(self) -> &'static str {
        match self {
            MatrixEnvironment::Matrix => "matrix",
            MatrixEnvironment::Pmatrix => "pmatrix",
            MatrixEnvironment::Bmatrix => "bmatrix",
            MatrixEnvironment::BigBmatrix => "Bmatrix",
            MatrixEnvironment::Vmatrix => "vmatrix",
            MatrixEnvironment::BigVmatrix => "Vmatrix",
            MatrixEnvironment::Cases => "cases",
            MatrixEnvironment::Aligned => "aligned",
            MatrixEnvironment::Align => "align",
            MatrixEnvironment::Gathered => "gathered",
            MatrixEnvironment::Gather => "gather",
            MatrixEnvironment::Smallmatrix => "smallmatrix",
            MatrixEnvironment::Array => "array",
        }
    }

    pub fn from_name(name: &str) -> Option<MatrixEnvironment> {
        MatrixEnvironment::ALL.into_iter().find(|e| e.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccentKind {
    Hat,
    Widehat,
    Bar,
    Overline,
    Underline,
    Vec,
    Tilde,
    Dot,
    Ddot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumeratorAlign {
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MathNode {
    Row(Vec<MathNode>),
    Symbol { value: String, role: Option<SymbolRole> },
    Text(String),
    Space(i64),
    Fraction { numerator: Box<MathNode>, denominator: Box<MathNode>, bar: bool, numerator_align: Option<NumeratorAlign> },
    Root { body: Box<MathNode>, index: Option<Box<MathNode>> },
    Scripts { base: Box<MathNode>, superscript: Option<Box<MathNode>>, subscript: Option<Box<MathNode>> },
    Delimited { left: String, body: Box<MathNode>, right: String },
    Matrix { rows: Vec<Vec<MathNode>>, environment: MatrixEnvironment, columns: Option<String> },
    /// `over`: an overbrace, else an underbrace.
    Brace { body: Box<MathNode>, over: bool },
    Accent { accent: AccentKind, body: Box<MathNode> },
    Variant { variant: MathVariant, body: Box<MathNode> },
    Operator { value: String, limits: bool },
    OverUnder { base: Box<MathNode>, over: Option<Box<MathNode>>, under: Option<Box<MathNode>> },
    Color { color: String, body: Box<MathNode> },
}

impl MathNode {
    pub fn symbol(value: impl Into<String>, role: Option<SymbolRole>) -> MathNode {
        MathNode::Symbol { value: value.into(), role }
    }
    pub fn text(value: impl Into<String>) -> MathNode {
        MathNode::Text(value.into())
    }
}

#[derive(Clone, Debug, Default)]
pub struct ParseOptions {
    pub macros: HashMap<String, String>,
    pub max_expand: Option<i64>,
    /// Maximum accepted input length (UTF-16 code units, as upstream counts them).
    pub max_source_length: Option<i64>,
    /// Maximum length after user-macro expansion; defaults to `max_source_length`.
    pub max_expanded_length: Option<i64>,
    /// Maximum structural nesting depth.
    pub max_depth: Option<i64>,
    pub strict: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatexErrorKind {
    /// `LatexParseError`: incomplete or unsupported TeX.
    Parse,
    /// `RangeError`: an option out of range.
    Range,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatexError {
    pub kind: LatexErrorKind,
    pub message: String,
    pub position: usize,
}

impl LatexError {
    pub fn parse(message: impl Into<String>, position: usize) -> LatexError {
        LatexError { kind: LatexErrorKind::Parse, message: format!("{} at offset {position}", message.into()), position }
    }
    pub fn range(message: impl Into<String>) -> LatexError {
        LatexError { kind: LatexErrorKind::Range, message: message.into(), position: 0 }
    }
}

impl fmt::Display for LatexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LatexError {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MathStyle {
    pub color: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub dim: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathCell {
    pub ch: String,
    pub style: Option<MathStyle>,
}

/// A laid-out formula: `height` rows of `width` cells; `baseline` is the row neighbors align on. A cell left empty
/// is a space; a wide glyph's second cell is empty.
#[derive(Clone, Debug, PartialEq)]
pub struct MathLayout {
    pub width: usize,
    pub height: usize,
    pub baseline: usize,
    pub cells: Vec<Vec<Option<MathCell>>>,
}

impl fmt::Display for MathLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rows: Vec<String> = self
            .cells
            .iter()
            .map(|row| {
                let mut out = String::new();
                let mut x = 0;
                while x < self.width {
                    let cell = row.get(x).and_then(Option::as_ref);
                    out.push_str(cell.map(|c| c.ch.as_str()).unwrap_or(" "));
                    if let Some(c) = cell {
                        let w = crate::text::cell_width(&c.ch);
                        if w > 1 {
                            x += w - 1;
                        }
                    }
                    x += 1;
                }
                crate::text::trim_end(&out).to_string()
            })
            .collect();
        f.write_str(&rows.join("\n"))
    }
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub parse: ParseOptions,
    pub display_mode: bool,
    pub compact_scripts: bool,
    /// Also use the Unicode script letters that only read well at text size, as inline math does.
    pub inline: bool,
    pub color: Option<String>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions { parse: ParseOptions::default(), display_mode: true, compact_scripts: true, inline: false, color: None }
    }
}

impl RenderOptions {
    pub fn strict() -> RenderOptions {
        RenderOptions { parse: ParseOptions { strict: true, ..Default::default() }, ..Default::default() }
    }
}
