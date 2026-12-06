//! `session/runner/live-text.ts` (2.4.5, #68097): the text streamed so far for the open text part of locally running
//! assistant messages, keyed by assistant message. Deltas are only published as ephemeral events, so message reads
//! overlay it onto the running text part; a client that loads a session mid-stream then reads the text clients were
//! sent so far instead of an empty part.

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use serde_json::Value;

static LIVE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

pub fn set(message_id: &str, text: &str) {
    LIVE.lock().insert(message_id.to_string(), text.to_string());
}

/// Adds a published delta to the message's open text, if it has one.
pub fn append(message_id: &str, delta: &str) {
    if let Some(text) = LIVE.lock().get_mut(message_id) {
        text.push_str(delta);
    }
}

pub fn clear(message_id: &str) {
    LIVE.lock().remove(message_id);
}

/// `overlay(message)` over an encoded message: the last text part of an assistant message gets the text streamed so
/// far.
pub fn overlay(message: &mut Value) {
    if message.get("type").and_then(Value::as_str) != Some("assistant") {
        return;
    }
    let Some(id) = message.get("id").and_then(Value::as_str) else { return };
    let Some(text) = LIVE.lock().get(id).cloned() else { return };
    let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else { return };
    if let Some(part) = content.iter_mut().rev().find(|p| p.get("type").and_then(Value::as_str) == Some("text")) {
        part["text"] = Value::String(text);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    fn message(id: &str, texts: &[&str]) -> serde_json::Value {
        let content: Vec<_> = texts.iter().map(|t| json!({"type": "text", "text": t})).collect();
        json!({"id": id, "type": "assistant", "agent": "build", "model": {"id": "model", "providerID": "provider"},
            "content": content, "time": {"created": 0}})
    }

    /// session-live-text.test.ts "adds the text streamed so far to the open text part until it ends".
    #[test]
    fn adds_the_text_streamed_so_far_to_the_open_text_part_until_it_ends() {
        let running = message("msg_live_text_1", &[""]);
        super::set("msg_live_text_1", "");
        super::append("msg_live_text_1", "Hel");
        let mut overlaid = running.clone();
        super::overlay(&mut overlaid);
        assert_eq!(overlaid["content"][0]["text"], "Hel");
        super::append("msg_live_text_1", "lo");
        let mut overlaid = running.clone();
        super::overlay(&mut overlaid);
        assert_eq!(overlaid["content"][0]["text"], "Hello");

        super::clear("msg_live_text_1");
        let mut cleared = running.clone();
        super::overlay(&mut cleared);
        assert_eq!(cleared, running);
    }

    /// session-live-text.test.ts "overlays only the last text part".
    #[test]
    fn overlays_only_the_last_text_part() {
        let running = message("msg_live_text_2", &["First", ""]);
        super::set("msg_live_text_2", "");
        super::append("msg_live_text_2", "Second");
        let mut overlaid = running.clone();
        super::overlay(&mut overlaid);
        assert_eq!(overlaid["content"], json!([{"type": "text", "text": "First"}, {"type": "text", "text": "Second"}]));

        super::clear("msg_live_text_2");
        let mut cleared = running.clone();
        super::overlay(&mut cleared);
        assert_eq!(cleared, running);
    }

    /// A delta for a message without open text (its part ended) is dropped.
    #[test]
    fn a_delta_without_open_text_is_dropped() {
        super::append("msg_live_text_3", "late");
        let running = message("msg_live_text_3", &[""]);
        let mut same = running.clone();
        super::overlay(&mut same);
        assert_eq!(same, running);
    }
}
