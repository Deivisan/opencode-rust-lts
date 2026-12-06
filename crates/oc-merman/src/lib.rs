//! Mermaid diagrams as styled terminal cells: flowcharts, sequence, state, timeline, gitGraph and Gantt diagrams
//! laid out as opencode's `@opencode/merman` package lays them out (`packages/merman`, and the Rust port of it
//! in `packages/cli-rs/crates/mermaid`, both opencode 2.4.5).
// Bounds checks keep TS's inclusive `right = left + width - 1` form, so each condition reads as its source.
#![allow(clippy::int_plus_one)]

pub mod core;
pub mod flowchart;
pub mod gantt;
pub mod gitgraph;
mod palette;
mod render;
pub mod sequence;
pub mod state;
pub mod timeline;

pub use core::color::Rgba;
pub use palette::{Palette, PaletteInput};
pub use render::{Diagram, Rendered, Run, render};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Flowchart,
    Sequence,
    State,
    Timeline,
    GitGraph,
    Gantt,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Flowchart => "flowchart",
            Self::Sequence => "sequence",
            Self::State => "state",
            Self::Timeline => "timeline",
            Self::GitGraph => "gitGraph",
            Self::Gantt => "gantt",
        }
    }
}

/// An otherwise valid diagram contains syntax this renderer does not support (TS `MermaidSyntaxError`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub kind: Kind,
    /// 1-based.
    pub line: usize,
    pub source: String,
    pub reason: String,
}

impl SyntaxError {
    pub fn new(kind: Kind, line: usize, source: &str, reason: &str) -> Self {
        Self { kind, line, source: source.to_string(), reason: reason.to_string() }
    }

    pub fn unsupported(kind: Kind, line: usize, source: &str) -> Self {
        Self::new(kind, line, source, "Unsupported syntax")
    }
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} in {} diagram at line {}: \"{}\"", self.reason, self.kind.name(), self.line, self.source)
    }
}

/// Detects the diagram kind from its first meaningful line.
pub fn detect(content: &str) -> Option<Kind> {
    if flowchart::parser::is_flowchart(content) {
        return Some(Kind::Flowchart);
    }
    if gantt::is_gantt(content) {
        return Some(Kind::Gantt);
    }
    if gitgraph::is_gitgraph(content) {
        return Some(Kind::GitGraph);
    }
    if sequence::parser::is_sequence(content) {
        return Some(Kind::Sequence);
    }
    if state::parser::is_state(content) {
        return Some(Kind::State);
    }
    if timeline::is_timeline(content) {
        return Some(Kind::Timeline);
    }
    None
}
