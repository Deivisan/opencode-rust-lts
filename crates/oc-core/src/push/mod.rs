//! Push notifications for the mobile apps (2.4.3 `core/src/push`): the phones and bells ([`list`]), the sealed boxes
//! ([`crypto`]), the relay posts ([`sender`]) and the bus watcher that decides what to send ([`watcher`]). On in a
//! release build, with no flag.

pub mod crypto;
pub mod list;
pub mod sender;
pub mod watcher;

use std::sync::Arc;

use oc_storage::Database;
use oc_tools::host::JobRecovery;
use parking_lot::RwLock;

use crate::app::App;
use crate::bus::Bus;
use list::{Clock, PushList};
use sender::{HttpRelay, PushSender, Relay};

/// The descendants executing right now and the running background jobs, which decide whether a finished turn is the
/// last one.
pub type Running = Arc<dyn Fn(&App) -> (Vec<String>, Vec<JobRecovery>) + Send + Sync>;

fn running(app: &App) -> (Vec<String>, Vec<JobRecovery>) {
    (app.coordinator.get().map(|c| c.active()).unwrap_or_default(), app.jobs.running_background())
}

/// Why a plugin's `push.send` failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSendError {
    SessionNotFound(String),
    Failed(String),
}

pub struct Push {
    pub list: Arc<PushList>,
    pub sender: Arc<PushSender>,
    running: RwLock<Running>,
}

impl Push {
    pub fn new(db: Database, bus: Bus, relay: Arc<dyn Relay>, clock: Clock) -> Arc<Push> {
        let list = Arc::new(PushList::new(db.clone(), bus, clock));
        let sender = Arc::new(PushSender::new(list.clone(), db, relay));
        Arc::new(Push { list, sender, running: RwLock::new(Arc::new(running)) })
    }

    /// The server's service: the app's `kv` table and bus, the HTTPS relay and the system clock.
    pub fn for_app(app: &App) -> Arc<Push> {
        Push::new(app.db.clone(), app.bus.clone(), Arc::new(HttpRelay::new()), list::system_clock())
    }

    /// Starts the watcher on the app's bus.
    pub fn watch(self: &Arc<Self>, app: &Arc<App>) {
        watcher::watch(self, app);
    }

    /// Reads the executing descendants and background jobs from elsewhere (tests).
    pub fn set_running(&self, running: Running) {
        *self.running.write() = running;
    }

    /// A plugin's `experimental.push.send` (2.4.5, #67461): runs the calling location's `push.send` hooks, then sends
    /// to the phones that want it. Nothing happens while no phone is registered. `Err` names a missing session.
    pub async fn plugin_send(&self, app: &App, location: &str, input: &serde_json::Value) -> Result<(), PluginSendError> {
        use serde_json::{json, Value};
        let session_id = input.get("sessionID").and_then(Value::as_str).unwrap_or_default();
        let session = app.sessions.get(session_id).map_err(|_| PluginSendError::SessionNotFound(session_id.to_string()))?;
        if !self.list.has_devices().map_err(|e| PluginSendError::Failed(e.to_string()))? {
            return Ok(());
        }
        let notification = sender::Notification {
            id: input.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
            kind: "plugin",
            session_id: session.id.clone(),
            directory: session.location.directory.clone(),
            time: self.list.now(),
            title: input
                .get("title")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| session.title.clone().filter(|title| !title.is_empty()).unwrap_or_else(|| "OpenCode".into())),
            body: input.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
            data: serde_json::Map::new(),
            attention: input.get("attention").and_then(Value::as_bool).unwrap_or(false),
        };
        let mut event = sender::notification_json(&notification);
        event.insert("skip".into(), json!(false));
        let event = app.plugins.trigger(location, "push.send", Value::Object(event)).await.map_err(|e| PluginSendError::Failed(e.to_string()))?;
        if event.get("skip").and_then(Value::as_bool) == Some(true) {
            return Ok(());
        }
        self.sender.send(&watcher::hooked(&notification, &event));
        Ok(())
    }

    /// A plugin's `experimental.push.clear`: removes what was sent under the ids from the phones that got them.
    pub fn plugin_clear(&self, ids: &[String]) {
        self.sender.clear(ids, self.list.now());
    }

    fn running(&self, app: &App) -> (Vec<String>, Vec<JobRecovery>) {
        let running = self.running.read().clone();
        running(app)
    }
}
