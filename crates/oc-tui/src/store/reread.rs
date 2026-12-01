//! Re-reading a transcript keeps the loaded history (2.4.3, #66035; `message.sync` in `client/src/solid/data.ts`).
//!
//! A new read of the newest page that starts inside the loaded history keeps the older pages the reader loaded. When
//! more than one page arrived while their events were missed, up to three older pages (20, 40, then 140 messages)
//! close the gap; after a longer absence only the newest messages stay, as on a first read, so the transcript never
//! skips messages. Kept messages that were still running are read again.

use crate::api::types::Message;
use crate::api::{ApiError, Client};
use serde_json::Value;

/// `bridgePageLimits`: sizes of the older pages that a new read of the newest page may read to reach the loaded
/// history. They grow: a short gap costs one small page, and the longest gap that is closed costs three requests.
pub const BRIDGE_PAGE_LIMITS: [u32; 3] = [20, 40, 140];

/// `unsettled`: a message that later events still change. A client that missed those events holds it as it was.
pub fn unsettled(m: &Message) -> bool {
    match m.kind.as_str() {
        "assistant" => {
            m.time.completed.is_none()
                || m.content.iter().any(|c| matches!(c, crate::api::types::Content::Tool(t) if t.state.status == "streaming" || t.state.status == "running"))
        }
        "shell" | "compaction" => m.status.as_deref() == Some("running"),
        _ => false,
    }
}

/// `before`: the loaded messages older than a newer read that starts at `first`, or `None` when the read does not
/// start inside the loaded history.
pub fn before<'a, T: AsRef<str>>(history: &'a [T], first: Option<&str>) -> Option<&'a [T]> {
    let at = history.iter().position(|m| Some(m.as_ref()) == first)?;
    Some(&history[..at])
}

/// `apart`: whether messages lie between the loaded history and a newer read, both oldest first: neither starts
/// inside the other.
pub fn apart<A: AsRef<str>, B: AsRef<str>>(history: &[A], fetched: &[B]) -> bool {
    let (Some(oldest), Some(first)) = (history.first(), fetched.first()) else { return false };
    !history.iter().any(|m| m.as_ref() == first.as_ref()) && !fetched.iter().any(|m| m.as_ref() == oldest.as_ref())
}

impl AsRef<str> for Message {
    fn as_ref(&self) -> &str {
        &self.id
    }
}

/// A read of the newest messages: `fetched` newest first, `next` the cursor past the oldest page read, and
/// `refreshed` the kept messages that were still running, read again.
#[derive(Debug, Default)]
pub struct Read {
    pub fetched: Vec<Message>,
    pub next: Option<String>,
    pub refreshed: Vec<Message>,
}

/// `message.sync`'s reads: the newest page (`limit` messages), older pages while they lie apart from `history` (the
/// loaded history from [`super::Store::history_snapshot`]: IDs oldest first, each with whether it is unsettled), then
/// the kept unsettled messages again. A kept message the server no longer has is left as it is.
pub async fn read_newest(client: &Client, sid: &str, limit: u32, history: &[(String, bool)]) -> anyhow::Result<Read> {
    let ids: Vec<&str> = history.iter().map(|(id, _)| id.as_str()).collect();
    let parse = |data: Vec<Value>| data.into_iter().filter_map(Message::from_value).collect::<Vec<_>>();
    let page = client.messages_refs(sid, limit, None).await?;
    let mut next = page.cursor.next.filter(|n| !n.is_empty());
    let mut fetched = parse(page.data);
    for size in BRIDGE_PAGE_LIMITS {
        let Some(cursor) = next.clone() else { break };
        let oldest_first: Vec<&str> = fetched.iter().rev().map(|m| m.id.as_str()).collect();
        if !apart(&ids, &oldest_first) {
            break;
        }
        let page = client.messages_refs(sid, size, Some(&cursor)).await?;
        next = page.cursor.next.filter(|n| !n.is_empty());
        fetched.extend(parse(page.data));
    }
    let first = fetched.last().map(|m| m.id.as_str());
    let stale: Vec<String> = before(history.iter().map(|(id, _)| id).collect::<Vec<_>>().as_slice(), first)
        .map(|kept| kept.iter().map(|id| id.to_string()).filter(|id| history.iter().any(|(h, u)| h == id && *u)).collect())
        .unwrap_or_default();
    let reads = stale.iter().map(|id| client.message_get_refs(sid, id));
    let mut refreshed = Vec::new();
    for r in futures::future::join_all(reads).await {
        match r {
            Ok(v) => refreshed.extend(Message::from_value(v)),
            Err(e) if e.downcast_ref::<ApiError>().is_some_and(|a| a.tag == "MessageNotFoundError") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Read { fetched, next, refreshed })
}
