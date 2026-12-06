//! `SessionSearchBuild` (`core/src/session/search-build.ts`, 2.4.5): the one-time build of existing history. The
//! server runs it in the background; it waits for [`SearchBuild::start`], which a location with `sqlite_fts` on
//! calls, then builds from the persisted cursor until done. Triggers keep the index current after that.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oc_storage::Database;
use tokio::sync::Notify;

use super::index::{self, Ensured, Stored};

/// Pause between transactions so requests waiting on the write lock get a turn.
const PAUSE: Duration = Duration::from_millis(5);
const BUSY: Duration = Duration::from_secs(1);
/// Rows in a row that fail on their own before the failure is taken to be the database's, not the rows'.
const MAX_FAILURES: usize = 3;

pub struct SearchBuild {
    db: Database,
    started: AtomicBool,
    notify: Notify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Failed,
}

/// Runs `f` again after [`BUSY`] while another connection holds the write lock.
async fn retry_on_busy<T>(mut f: impl FnMut() -> anyhow::Result<T>) -> anyhow::Result<T> {
    loop {
        match f() {
            Err(e) if index::is_busy(&e) => tokio::time::sleep(BUSY).await,
            other => return other,
        }
    }
}

impl SearchBuild {
    pub fn new(db: Database) -> Arc<Self> {
        Arc::new(SearchBuild { db, started: AtomicBool::new(false), notify: Notify::new() })
    }

    /// Lets [`SearchBuild::run`] go, once a location has the `sqlite_fts` flag on. Later calls do nothing.
    pub fn start(&self) {
        if !self.started.swap(true, Ordering::SeqCst) {
            self.notify.notify_waiters();
            self.notify.notify_one();
        }
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    /// Waits for [`SearchBuild::start`], then runs the build until it is done. A build that failed before is retried
    /// once. The server runs this once per process.
    pub async fn run(self: Arc<Self>) {
        while !self.is_started() {
            let notified = self.notify.notified();
            if self.is_started() {
                break;
            }
            notified.await;
        }
        let ensured = match retry_on_busy(|| index::ensure(&self.db)).await {
            Ok(ensured) => ensured,
            Err(e) => {
                tracing::error!(cause = %e, "session search build stopped");
                return;
            }
        };
        let state = match ensured {
            Ensured::Unsupported(reason) => {
                tracing::warn!(reason, "session search is not supported by this SQLite");
                return;
            }
            Ensured::Newer => return,
            Ensured::Ready(state) => state,
        };
        if state.status == "done" {
            return;
        }
        if state.status == "failed"
            && let Err(e) = retry_on_busy(|| index::retry(&self.db)).await
        {
            tracing::error!(cause = %e, "session search build stopped");
            return;
        }
        if let Err(e) = self.build().await {
            tracing::error!(cause = %e, "session search build stopped");
        }
    }

    async fn chunk(&self, limit: Option<usize>, skip: bool) -> anyhow::Result<(bool, Duration)> {
        let begun = Instant::now();
        let done = retry_on_busy(|| index::build_chunk(&self.db, limit, skip)).await?;
        Ok((done, begun.elapsed()))
    }

    /// Builds chunk by chunk. A chunk that fails is retried one row at a time, so one bad row only skips itself;
    /// [`MAX_FAILURES`] rows in a row failing marks the build failed.
    pub async fn build(&self) -> anyhow::Result<Outcome> {
        let started = Instant::now();
        let (mut chunks, mut slowest, mut single, mut failures) = (0usize, Duration::ZERO, 0usize, 0usize);
        tracing::info!("session search build started");
        loop {
            match self.chunk((single > 0).then_some(1), false).await {
                Ok((done, took)) => {
                    chunks += 1;
                    slowest = slowest.max(took);
                    single = single.saturating_sub(1);
                    failures = 0;
                    if done {
                        let skipped = match retry_on_busy(|| index::state(&self.db)).await? {
                            Some(Stored::State(state)) => state.skipped,
                            _ => 0,
                        };
                        tracing::info!(
                            ms = started.elapsed().as_millis() as u64,
                            chunks,
                            slowestChunkMs = slowest.as_millis() as u64,
                            skipped,
                            "session search build finished"
                        );
                        return Ok(Outcome::Done);
                    }
                    tokio::time::sleep(PAUSE).await;
                }
                Err(cause) => {
                    if single == 0 {
                        single = index::CHUNK_LIMIT;
                        continue;
                    }
                    failures += 1;
                    if failures >= MAX_FAILURES {
                        let message = format!("{cause:#}");
                        retry_on_busy(|| index::fail(&self.db, &message)).await?;
                        tracing::error!(cause = %message, "session search build failed");
                        return Ok(Outcome::Failed);
                    }
                    tracing::warn!(cause = %cause, "session search skipped a row it could not index");
                    self.chunk(Some(1), true).await?;
                }
            }
        }
    }
}
