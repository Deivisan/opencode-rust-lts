//! Durable `execute` runs (`codemode/tool.ts` `runs`, `cancelLive`, 2.4.5). With `full_codemode` on, a direct
//! execute call saves `{runID}` on its running part (`session.tool.durable`) once its program starts, so a restarted
//! server can tell which run the call was waiting on. Inside a Code Mode job the run is the job (`cm_<id>`); otherwise
//! it gets a fresh `cmr_<id>`.
//!
//! ocd has no interpreter snapshots, so a run is never suspended or resumed: a call that ends without a result is
//! cancelled here, and its snapshot (if 2.4.5 left one) removed. A planned handoff leaves the call running for the
//! next server, which reports it interrupted.

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

struct Live {
    session_id: String,
    cancel: CancellationToken,
    /// Tells this registration apart from a later one under the same run ID.
    token: u64,
}

static RUNS: LazyLock<Mutex<HashMap<String, Live>>> = LazyLock::new(Default::default);
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The run ID of an execute call: its job's ID inside a Code Mode job, else a fresh `cmr_<ascending>`.
pub fn run_id(job: Option<&str>) -> String {
    job.map(str::to_string).unwrap_or_else(|| oc_schema::id::ascending("cmr"))
}

/// A run registered in this process; dropping it forgets the run.
pub struct Registered {
    run_id: String,
    token: u64,
}

impl Drop for Registered {
    fn drop(&mut self) {
        let mut runs = RUNS.lock();
        if runs.get(&self.run_id).is_some_and(|live| live.token == self.token) {
            runs.remove(&self.run_id);
        }
    }
}

/// Registers a run whose program stops when `cancel` fires.
pub fn register(run_id: &str, session_id: &str, cancel: CancellationToken) -> Registered {
    let token = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    RUNS.lock().insert(run_id.to_string(), Live { session_id: session_id.to_string(), cancel, token });
    Registered { run_id: run_id.to_string(), token }
}

/// `cancelLive`: interrupts a run still registered in this process, when it belongs to `session_id`.
pub fn cancel_live(run_id: &str, session_id: &str) {
    let live = {
        let mut runs = RUNS.lock();
        if runs.get(run_id).is_none_or(|live| live.session_id != session_id) {
            return;
        }
        runs.remove(run_id)
    };
    if let Some(live) = live {
        live.cancel.cancel();
    }
}

/// What a direct execute call needs to run durably (`full_codemode` on).
#[derive(Clone)]
pub struct Durable {
    pub app: std::sync::Arc<crate::app::App>,
    /// The Code Mode job the call runs in, whose ID is the run's.
    pub job: Option<String>,
}

impl Durable {
    /// `handoff`: the server is handing its Code Mode scripts to the next one, and nobody stopped this session.
    pub fn handing_off(&self, session_id: &str) -> bool {
        handing_off(&self.app, session_id)
    }
}

/// Refusal of a new Code Mode script while a planned handoff saves every running one (`tool.ts`, `codemode/tool.ts`).
pub const HANDOFF_REFUSED: &str =
    "The server is restarting, so this Code Mode script was not started. Run it again after the restart.";

/// The step's handoff signal with `full_codemode` on: a planned Code Mode handoff is in flight and the execution is
/// not being stopped by the user.
pub fn handing_off(app: &crate::app::App, session_id: &str) -> bool {
    app.server_handoff.active()
        && app.coordinator.get().and_then(|c| c.interruption(session_id)) != Some(crate::coordinator::Reason::User)
}

/// Whether a run is registered in this process.
pub fn is_live(run_id: &str) -> bool {
    RUNS.lock().contains_key(run_id)
}

/// The execute call's cancel phase: stops the run here and removes the snapshot a later wait would have resumed,
/// when it belongs to this run and session.
pub fn cancel(cache: &std::path::Path, run_id: &str, session_id: &str) {
    cancel_live(run_id, session_id);
    let store = crate::codemode_snapshots::Store::new(cache);
    if let Some(saved) = store.read(run_id)
        && (saved.header.run_id != run_id || saved.header.session_id != session_id)
    {
        return;
    }
    store.remove(run_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_cancel() {
        assert_eq!(run_id(Some("cm_1")), "cm_1");
        assert!(run_id(None).starts_with("cmr_"));
        let token = CancellationToken::new();
        let registered = register("cmr_test_live", "ses_a", token.clone());
        assert!(is_live("cmr_test_live"));
        // Another session's cancel leaves the run alone.
        cancel_live("cmr_test_live", "ses_b");
        assert!(!token.is_cancelled());
        cancel_live("cmr_test_live", "ses_a");
        assert!(token.is_cancelled());
        assert!(!is_live("cmr_test_live"));
        drop(registered);
        let later = register("cmr_test_live", "ses_a", CancellationToken::new());
        drop(later);
        assert!(!is_live("cmr_test_live"));
    }
}
