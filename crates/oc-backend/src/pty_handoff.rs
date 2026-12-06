//! The persistent PTY handoff endpoint's work (`persistent-pty-handoff.ts` and `codemode/handoff-signal.ts`, 2.4.5,
//! #68329): mark a Code Mode handoff in flight whether or not a daemon exists, prepare the daemon's ticket, and
//! answer. Concurrent requests share one run, cached for the ticket's lifetime, so a client retry does not prepare a
//! second ticket. A failure clears the signal and the cache, and so does a shutdown.
//!
//! The release build's Code Mode prepare hook is a no-op ("The durable Code Mode handoff fills this in") and the daemon
//! handoff has no time cap, so neither is modelled here. Only `full_codemode` reads the signal (S9).

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The process daemon's ticket lifetime; a Code Mode handoff lasts as long as the ticket it replaces.
pub const TTL: Duration = Duration::from_secs(120);

/// `ServerHandoff`: "this server is handing its Code Mode scripts to the next one". Separate from the PTY service's
/// `handoff_prepared`, which only says a daemon ticket was issued.
pub struct ServerHandoff {
    ttl: Duration,
    epoch: Instant,
    /// Milliseconds after `epoch` the signal expires at; 0 when cleared.
    expires_at: AtomicU64,
}

impl Default for ServerHandoff {
    fn default() -> Self {
        ServerHandoff::new(TTL)
    }
}

impl ServerHandoff {
    pub fn new(ttl: Duration) -> Self {
        ServerHandoff { ttl, epoch: Instant::now(), expires_at: AtomicU64::new(0) }
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64 + 1
    }

    /// Starts a handoff whose signal stays active until it expires or is cleared.
    pub fn begin(&self) {
        self.expires_at.store(self.now() + self.ttl.as_millis() as u64, Ordering::SeqCst);
    }

    pub fn clear(&self) {
        self.expires_at.store(0, Ordering::SeqCst);
    }

    pub fn active(&self) -> bool {
        self.now() < self.expires_at.load(Ordering::SeqCst)
    }
}

/// The endpoint: one shared run, cached for [`TTL`].
pub struct Endpoint<T> {
    pub signal: ServerHandoff,
    ttl: Duration,
    cache: tokio::sync::Mutex<Option<(Instant, T)>>,
}

impl<T: Clone> Default for Endpoint<T> {
    fn default() -> Self {
        Endpoint::new(TTL)
    }
}

impl<T: Clone> Endpoint<T> {
    pub fn new(ttl: Duration) -> Self {
        Endpoint { signal: ServerHandoff::new(ttl), ttl, cache: tokio::sync::Mutex::new(None) }
    }

    /// `persistentPty.handoff`: the cached answer while it is fresh, otherwise a new run of `prepare` (the daemon's
    /// ticket). A request arriving while a run is in flight waits for it and shares its answer.
    pub async fn handoff<E, F, Fut>(&self, prepare: F) -> Result<T, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let mut cache = self.cache.lock().await;
        if let Some((at, value)) = cache.as_ref()
            && at.elapsed() < self.ttl
        {
            return Ok(value.clone());
        }
        *cache = None;
        // Whatever the PTY state, this server is handing its Code Mode scripts to the next one.
        self.signal.begin();
        match prepare().await {
            Ok(value) => {
                *cache = Some((Instant::now(), value.clone()));
                Ok(value)
            }
            Err(error) => {
                // A failed handoff must not leave scripts thinking the next server will take them.
                self.signal.clear();
                Err(error)
            }
        }
    }

    /// The client's fallback after a failed handoff (`persistentPty.shutdown`): no ticket, no signal, and a later
    /// request starts over.
    pub async fn shutdown(&self) {
        self.signal.clear();
        *self.cache.lock().await = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    // persistent-pty-handoff.test.ts (2.4.5)

    #[tokio::test]
    async fn marks_a_handoff_in_flight_even_when_no_daemon_answers() {
        let endpoint: Endpoint<Option<&str>> = Endpoint::new(Duration::from_secs(10));
        let seen = endpoint
            .handoff(|| async {
                assert!(endpoint.signal.active());
                Ok::<_, ()>(None)
            })
            .await;
        assert_eq!(seen, Ok(None));
        assert!(endpoint.signal.active());
    }

    #[tokio::test]
    async fn clears_the_signal_and_allows_a_retry_when_the_daemon_handoff_fails() {
        let endpoint: Endpoint<&str> = Endpoint::new(Duration::from_secs(10));
        let calls = AtomicUsize::new(0);
        let run = || async {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 { Err("daemon gone") } else { Ok("next") }
        };
        assert_eq!(endpoint.handoff(run).await, Err("daemon gone"));
        assert!(!endpoint.signal.active());
        assert_eq!(endpoint.handoff(run).await, Ok("next"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(endpoint.signal.active());
    }

    #[tokio::test]
    async fn single_flights_concurrent_requests() {
        let endpoint: Arc<Endpoint<&str>> = Arc::new(Endpoint::new(Duration::from_secs(10)));
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let first = tokio::spawn({
            let (endpoint, calls) = (endpoint.clone(), calls.clone());
            async move {
                endpoint
                    .handoff(|| async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let _ = started_tx.send(());
                        let _ = release_rx.await;
                        Ok::<_, ()>("next")
                    })
                    .await
            }
        });
        started_rx.await.unwrap();
        let second = tokio::spawn({
            let (endpoint, calls) = (endpoint.clone(), calls.clone());
            async move {
                endpoint
                    .handoff(|| async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, ()>("other")
                    })
                    .await
            }
        });
        release_tx.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Ok("next"));
        assert_eq!(second.await.unwrap(), Ok("next"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(endpoint.signal.active());
    }

    #[tokio::test]
    async fn shutdown_clears_the_signal_and_a_later_request_prepares_a_new_handoff() {
        let endpoint: Endpoint<&str> = Endpoint::new(Duration::from_secs(10));
        let calls = AtomicUsize::new(0);
        let run = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, ()>("next")
        };
        assert_eq!(endpoint.handoff(run).await, Ok("next"));
        assert_eq!(endpoint.handoff(run).await, Ok("next"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(endpoint.signal.active());
        endpoint.shutdown().await;
        assert!(!endpoint.signal.active());
        assert_eq!(endpoint.handoff(run).await, Ok("next"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(endpoint.signal.active());
    }

    #[tokio::test]
    async fn the_answer_expires_with_the_ticket() {
        let endpoint: Endpoint<&str> = Endpoint::new(Duration::from_millis(30));
        let calls = AtomicUsize::new(0);
        let run = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, ()>("next")
        };
        endpoint.handoff(run).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!endpoint.signal.active());
        endpoint.handoff(run).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
