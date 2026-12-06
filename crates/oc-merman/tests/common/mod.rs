use oc_merman::{Palette, Rgba};

/// `fixtures/corpus.json`: the TS renderer's styled lines for every Mermaid source in the merman tests.
const CORPUS: &str = include_str!("../fixtures/corpus.json");

fn parse_hex(value: &str) -> Rgba {
    let byte = |at: usize| u8::from_str_radix(&value[at..at + 2], 16).unwrap();
    Rgba::new(byte(0), byte(2), byte(4), byte(6))
}

/// The palette the corpus was drawn with (`resolveOpenCodeDiagramPalette` for the `opencode` dark theme).
pub fn corpus_palette(corpus: &serde_json::Value) -> Palette {
    let c = |name: &str| parse_hex(corpus["palette"][name].as_str().unwrap());
    Palette {
        text: c("text"),
        primary: c("primary"),
        secondary: c("secondary"),
        muted: c("muted"),
        warning: c("warning"),
        background: c("background"),
        request: c("request"),
        response: c("response"),
        note: c("note"),
        note_background: c("noteBackground"),
        box_text: c("boxText"),
        box_border: c("boxBorder"),
        line: c("line"),
        label_background: c("labelBackground"),
        group: c("group"),
        group_text: c("groupText"),
        marker: c("marker"),
        note_border: c("noteBorder"),
        note_text: c("noteText"),
        note_connector: c("noteConnector"),
    }
}

#[allow(dead_code)]
pub fn corpus() -> serde_json::Value {
    serde_json::from_str(CORPUS).unwrap()
}
