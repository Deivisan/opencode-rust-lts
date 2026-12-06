//! `PushSender` (2.4.3 `core/src/push/sender.ts`): seals a notification for every phone that wants it and posts it
//! to the phone's relay callback URL, records who got it (`push:sent:<id>`) so a later clear reaches only them, and
//! removes a phone whose relay answers 404 or 410.
//!
//! The posts go through a [`Relay`]. The server's is [`HttpRelay`]; tests put a local mock in its place with
//! [`PushSender::set_relay`], so nothing they do reaches a real relay.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::list::{Bell, Level, PushList, Stored};
use oc_storage::Database;

const MAX_MESSAGE_BYTES: i64 = 2600;
const MAX_BODY_CHARS: usize = 200;
const ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(1);
const TIMEOUT: Duration = Duration::from_secs(10);
const SENT_PREFIX: &str = "push:sent:";

fn sent_key(id: &str) -> String {
    format!("{SENT_PREFIX}{id}")
}

/// Which phones were sent a notification.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Sent {
    #[serde(rename = "sessionID")]
    session_id: String,
    devices: Vec<String>,
}

/// Posts a JSON body to a relay callback URL: the status, or nothing when there was no answer in time.
#[async_trait::async_trait]
pub trait Relay: Send + Sync {
    async fn post(&self, url: &str, body: &Value) -> Option<u16>;
}

/// The relay over HTTPS: no redirects followed, ten seconds for the whole exchange.
pub struct HttpRelay {
    client: reqwest::Client,
}

impl HttpRelay {
    pub fn new() -> HttpRelay {
        let client = oc_util::http::client_builder().redirect(reqwest::redirect::Policy::none()).build().expect("reqwest client");
        HttpRelay { client }
    }
}

impl Default for HttpRelay {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl Relay for HttpRelay {
    async fn post(&self, url: &str, body: &Value) -> Option<u16> {
        let exchange = async {
            let response = self.client.post(url).json(body).send().await.ok()?;
            let status = response.status().as_u16();
            let _ = response.bytes().await;
            Some(status)
        };
        tokio::time::timeout(TIMEOUT, exchange).await.ok().flatten()
    }
}

/// What the watcher sends.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    /// What a later clear names: the permission request, the form, or the session for a finished turn.
    pub id: String,
    /// `turn`, `form` or `permission`, or `plugin` for one a plugin sent (2.4.5).
    pub kind: &'static str,
    /// The top-level session, and the folder it works in.
    pub session_id: String,
    pub directory: String,
    /// When the event happened, in ms since the epoch.
    pub time: u64,
    pub title: String,
    pub body: String,
    pub data: Map<String, Value>,
    /// The session waits on the person, so phones at level `attention` get it.
    pub attention: bool,
}

/// The notification as a `push.send` hook sees it (`PushSender.Notification`).
pub fn notification_json(notification: &Notification) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("id".into(), json!(notification.id));
    out.insert("type".into(), json!(notification.kind));
    out.insert("sessionID".into(), json!(notification.session_id));
    out.insert("directory".into(), json!(notification.directory));
    out.insert("time".into(), json!(notification.time));
    out.insert("title".into(), json!(notification.title));
    out.insert("body".into(), json!(notification.body));
    out.insert("data".into(), Value::Object(notification.data.clone()));
    out.insert("attention".into(), json!(notification.attention));
    out
}

/// A phone's level for a session: its own bell, else the shared bell, else its default.
pub fn level(device: &Stored, sessions: &indexmap::IndexMap<String, Bell>, session_id: &str) -> Level {
    device
        .sessions
        .get(session_id)
        .or_else(|| sessions.get(session_id))
        .map(|bell| bell.level)
        .unwrap_or(device.settings.default)
}

/// UTF-8 bytes of a value as `JSON.stringify` writes it.
fn json_bytes(value: &Value) -> i64 {
    serde_json::to_string(value).map_or(0, |text| text.len() as i64)
}

/// Drops characters from the end of `text` until its JSON is at least `bytes` shorter, then adds "…". Nothing when
/// nothing is left.
fn shorten(text: &str, bytes: i64) -> Option<String> {
    let mut chars: Vec<char> = text.chars().collect();
    let mut dropped = 0i64;
    while dropped < bytes + 3 {
        let Some(last) = chars.pop() else { break };
        dropped += json_bytes(&Value::String(last.to_string())) - 2;
    }
    if chars.is_empty() {
        return None;
    }
    Some(chars.into_iter().collect::<String>() + "…")
}

type Data = Map<String, Value>;

fn with(data: &Data, key: &str, value: Value) -> Data {
    let mut data = data.clone();
    data.insert(key.to_string(), value);
    data
}

fn truncated(data: &Data) -> Data {
    with(data, "truncated", Value::Bool(true))
}

fn without(data: &Data, key: &str) -> Data {
    let mut data = data.clone();
    data.shift_remove(key);
    data
}

/// The JSON a phone decrypts, cut so the box stays within the relay's limit. Anything cut or left out of `data` sets
/// `truncated: true`; the ids, title and body are never cut. Bulk goes before small facts: the inline reply, the
/// text, the error message, the resources, the form's option descriptions, then its field description. When that is
/// not enough, only the ids and small facts go, without the directory.
pub fn message(notification: &Notification) -> String {
    let chars: Vec<char> = notification.body.chars().collect();
    let body = if chars.len() > MAX_BODY_CHARS {
        chars[..MAX_BODY_CHARS - 1].iter().collect::<String>() + "…"
    } else {
        notification.body.clone()
    };
    let make = |data: &Data, directory: Option<&str>| {
        let mut out = Map::new();
        out.insert("v".into(), json!(1));
        out.insert("type".into(), json!(notification.kind));
        out.insert("id".into(), json!(notification.id));
        out.insert("time".into(), json!(notification.time));
        out.insert("sessionID".into(), json!(notification.session_id));
        if let Some(directory) = directory {
            out.insert("directory".into(), json!(directory));
        }
        if notification.attention {
            out.insert("attention".into(), json!(true));
        }
        out.insert("title".into(), json!(notification.title));
        out.insert("body".into(), json!(body));
        out.insert("data".into(), Value::Object(data.clone()));
        Value::Object(out).to_string()
    };
    let over = |data: &Data| make(data, Some(&notification.directory)).len() as i64 - MAX_MESSAGE_BYTES;

    let mut data = notification.data.clone();
    for step in 0..6 {
        if over(&data) <= 0 {
            break;
        }
        data = match step {
            0 if data.contains_key("inlineReply") => truncated(&without(&data, "inlineReply")),
            1 if data.contains_key("text") => truncated(&without(&data, "text")),
            2 => cut_error(&data, &over),
            3 => cut_resources(&data, &over),
            4 => cut_field(&data, &over, |field, _| {
                let options = field.get("options").and_then(Value::as_array)?;
                if !options.iter().any(|option| option.get("description").is_some()) {
                    return None;
                }
                let options: Vec<Value> = options
                    .iter()
                    .map(|option| {
                        let mut kept = Map::new();
                        for key in ["label", "value"] {
                            if let Some(value) = option.get(key) {
                                kept.insert(key.into(), value.clone());
                            }
                        }
                        Value::Object(kept)
                    })
                    .collect();
                Some(with(field, "options", Value::Array(options)))
            }),
            5 => cut_field(&data, &over, |field, over| {
                let description = field.get("description")?.as_str()?;
                Some(match shorten(description, over(field)) {
                    Some(short) => with(field, "description", Value::String(short)),
                    None => without(field, "description"),
                })
            }),
            _ => data,
        };
    }
    if over(&data) <= 0 {
        return make(&data, Some(&notification.directory));
    }
    let mut small = Map::new();
    for key in ["requestID", "formID", "replySessionID", "kind", "fieldCount", "decisions", "outcome", "messageID", "idleMessageID", "background"] {
        if let Some(value) = data.get(key) {
            small.insert(key.into(), value.clone());
        }
    }
    small.insert("truncated".into(), Value::Bool(true));
    make(&small, None)
}

fn cut_error(data: &Data, over: &dyn Fn(&Data) -> i64) -> Data {
    let Some(error) = data.get("error").and_then(Value::as_object) else { return data.clone() };
    let Some(text) = error.get("message").and_then(Value::as_str) else { return data.clone() };
    let marked = truncated(data);
    let error = match shorten(text, over(&marked)) {
        Some(short) => with(error, "message", Value::String(short)),
        None => without(error, "message"),
    };
    with(&marked, "error", Value::Object(error))
}

/// Keeps resources in order while they fit. The first that doesn't is shortened if that fits, and the rest are
/// dropped.
fn cut_resources(data: &Data, over: &dyn Fn(&Data) -> i64) -> Data {
    let Some(all) = data.get("resources").and_then(Value::as_array) else { return data.clone() };
    let cut = |kept: &[Value]| {
        let mut out = with(data, "resources", Value::Array(kept.to_vec()));
        if kept.len() < all.len() {
            out.insert("resourceCount".into(), json!(all.len()));
        }
        truncated(&out)
    };
    let mut kept: Vec<Value> = Vec::new();
    for item in all {
        let mut next = kept.clone();
        next.push(item.clone());
        let bytes = over(&cut(&next));
        if bytes > 0 {
            if let Some(short) = item.as_str().and_then(|item| shorten(item, bytes)) {
                kept.push(Value::String(short));
            }
            return cut(&kept);
        }
        kept = next;
    }
    cut(&kept)
}

/// A cut to the form's first field; `change` gives nothing when it has nothing to cut.
fn cut_field(data: &Data, over: &dyn Fn(&Data) -> i64, change: impl Fn(&Data, &dyn Fn(&Data) -> i64) -> Option<Data>) -> Data {
    let Some(field) = data.get("fields").and_then(Value::as_array).and_then(|fields| fields.first()).and_then(Value::as_object) else {
        return data.clone();
    };
    let cut = |field: &Data| truncated(&with(data, "fields", json!([Value::Object(field.clone())])));
    match change(field, &|field: &Data| over(&cut(field))) {
        Some(next) => cut(&next),
        None => data.clone(),
    }
}

/// Counts posts still in flight, so tests can wait for the sender to settle.
#[derive(Default)]
struct InFlight {
    count: parking_lot::Mutex<usize>,
    idle: tokio::sync::Notify,
}

struct Guard(Arc<InFlight>);

impl Guard {
    fn new(flight: &Arc<InFlight>) -> Guard {
        *flight.count.lock() += 1;
        Guard(flight.clone())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut count = self.0.count.lock();
        *count -= 1;
        if *count == 0 {
            self.0.idle.notify_waiters();
        }
    }
}

pub struct PushSender {
    list: Arc<PushList>,
    db: Database,
    relay: RwLock<Arc<dyn Relay>>,
    flight: Arc<InFlight>,
}

impl PushSender {
    pub fn new(list: Arc<PushList>, db: Database, relay: Arc<dyn Relay>) -> PushSender {
        PushSender { list, db, relay: RwLock::new(relay), flight: Arc::default() }
    }

    /// Puts another relay in place, such as a local mock in tests.
    pub fn set_relay(&self, relay: Arc<dyn Relay>) {
        *self.relay.write() = relay;
    }

    /// Waits until no post is in flight.
    pub async fn settled(&self) {
        loop {
            let notified = self.flight.idle.notified();
            if *self.flight.count.lock() == 0 {
                return;
            }
            notified.await;
        }
    }

    fn get_sent(&self, id: &str) -> anyhow::Result<Option<Sent>> {
        Ok(self.db.kv_get(&sent_key(id))?.and_then(|value| serde_json::from_value(value).ok()))
    }

    /// Posts a sealed box to one phone in the background, three tries for a relay that fails or does not answer. A
    /// relay that answers gone removes the phone.
    fn push(&self, device: &Stored, text: String, silent: bool) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let Some(sealed) = super::crypto::seal(&device.secret, &device.id, &text) else {
            tracing::warn!(deviceID = device.id, "Failed to send a push notification");
            return;
        };
        let body = if silent { json!({ "box": sealed, "silent": true }) } else { json!({ "box": sealed }) };
        let relay = self.relay.read().clone();
        let list = self.list.clone();
        let (id, url) = (device.id.clone(), device.callback_url.clone());
        let guard = Guard::new(&self.flight);
        handle.spawn(async move {
            let _guard = guard;
            for attempt in 1..=ATTEMPTS {
                let status = relay.post(&url, &body).await;
                match status {
                    Some(404 | 410) => {
                        if let Err(error) = list.remove_gone(&id, &url) {
                            tracing::warn!(deviceID = id, %error, "Failed to send a push notification");
                        }
                        return;
                    }
                    Some(status) if status < 300 => return,
                    Some(status) if status < 500 => {
                        tracing::warn!(deviceID = id, status, "relay rejected a push notification");
                        return;
                    }
                    _ => {}
                }
                if attempt < ATTEMPTS {
                    tokio::time::sleep(RETRY_DELAY).await;
                }
            }
            tracing::warn!(deviceID = id, attempts = ATTEMPTS, "gave up sending a push notification");
        });
    }

    /// Sends to every phone that wants it: none while everything is paused; a paused phone, or one whose level for
    /// the session is `none` (or `attention` for something that does not wait on the person), is left out. The
    /// phones are recorded before the posts start, so a clear that comes while they are in flight still reaches them.
    pub fn send(&self, notification: &Notification) {
        if let Err(error) = self.deliver(notification) {
            tracing::warn!(%error, "Failed to send a push notification");
        }
    }

    fn deliver(&self, notification: &Notification) -> anyhow::Result<()> {
        let targets = self.list.targets()?;
        if targets.settings.paused {
            return Ok(());
        }
        let devices: Vec<&Stored> = targets
            .devices
            .iter()
            .filter(|device| {
                if device.paused {
                    return false;
                }
                match level(device, &targets.sessions, &notification.session_id) {
                    Level::None => false,
                    Level::Attention => notification.attention,
                    Level::All => true,
                }
            })
            .collect();
        if devices.is_empty() {
            return Ok(());
        }
        let mut recorded = self.get_sent(&notification.id)?.map(|sent| sent.devices).unwrap_or_default();
        for device in &devices {
            if !recorded.contains(&device.id) {
                recorded.push(device.id.clone());
            }
        }
        let sent = Sent { session_id: notification.session_id.clone(), devices: recorded };
        self.db.kv_set(&sent_key(&notification.id), &serde_json::to_value(&sent)?)?;
        let text = message(notification);
        for device in devices {
            self.push(device, text.clone(), false);
        }
        Ok(())
    }

    /// Removes the notifications sent under these ids from the phones that got them, with a silent box each.
    pub fn clear(&self, ids: &[String], time: u64) {
        if let Err(error) = self.clear_ids(ids, time) {
            tracing::warn!(%error, "Failed to clear a push notification");
        }
    }

    fn clear_ids(&self, ids: &[String], time: u64) -> anyhow::Result<()> {
        let mut cleared: Vec<(String, Sent)> = Vec::new();
        for id in ids {
            let sent = self.get_sent(id)?;
            self.db.kv_remove(&sent_key(id))?;
            if let Some(sent) = sent {
                cleared.push((id.clone(), sent));
            }
        }
        if cleared.is_empty() {
            return Ok(());
        }
        let targets = self.list.targets()?;
        for (id, sent) in &cleared {
            for device in targets.devices.iter().filter(|device| sent.devices.contains(&device.id)) {
                let text = json!({ "v": 1, "type": "clear", "ids": [id], "time": time }).to_string();
                self.push(device, text, true);
            }
        }
        Ok(())
    }

    /// Removes every notification sent for a top-level session, for when it is archived or deleted.
    pub fn clear_session(&self, session_id: &str, time: u64) {
        let ids = (|| -> anyhow::Result<Vec<String>> {
            let mut ids = Vec::new();
            let mut after: Option<String> = None;
            loop {
                let (page, next) = self.db.kv_scan(SENT_PREFIX, after.as_deref(), Some(1000))?;
                for (key, value) in page {
                    let sent: Option<Sent> = serde_json::from_value(value).ok();
                    if sent.is_some_and(|sent| sent.session_id == session_id) {
                        ids.push(key[SENT_PREFIX.len()..].to_string());
                    }
                }
                match next {
                    Some(next) => after = Some(next),
                    None => return Ok(ids),
                }
            }
        })();
        match ids {
            Ok(ids) => self.clear(&ids, time),
            Err(error) => tracing::warn!(%error, "Failed to clear a push notification"),
        }
    }
}
