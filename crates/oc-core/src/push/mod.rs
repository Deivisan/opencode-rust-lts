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

    fn running(&self, app: &App) -> (Vec<String>, Vec<JobRecovery>) {
        let running = self.running.read().clone();
        running(app)
    }
}
