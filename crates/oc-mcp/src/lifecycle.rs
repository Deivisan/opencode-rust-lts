//! A server's lifecycle state apart from its connection (`packages/core/src/mcp/lifecycle.ts`, `McpLifecycle`).
//! Invalid combinations can't be written: `Disabled` carries no retained tools or backoff, `Idle` and `NeedsAuth`
//! carry no backoff, and `Failed` owns its error.

use tokio::sync::watch;

use crate::resilience::{Retained, Retry};
use crate::types::Status;

/// An attempt in flight: when it began and a latch that opens once it settles.
pub(crate) struct Starting {
    pub started: tokio::time::Instant,
    pub settled: watch::Sender<bool>,
    pub retained: Option<Retained>,
    pub retry: Option<Retry>,
}

impl Starting {
    pub fn new(started: tokio::time::Instant) -> Starting {
        Starting { started, settled: watch::channel(false).0, retained: None, retry: None }
    }
}

pub(crate) enum Phase {
    Starting(Starting),
    /// Nothing in flight and nothing wrong: connected while the connection is live, between connections otherwise.
    Idle { retained: Option<Retained> },
    Disabled,
    NeedsAuth { error: String, retained: Option<Retained> },
    Failed { error: String, retained: Option<Retained>, retry: Option<Retry> },
}

pub(crate) enum Transition {
    /// An attempt begins at `started`.
    Connecting(tokio::time::Instant),
    /// The attempt ended without anything wrong: it connected, was interrupted, or its server went away.
    Settled,
    Retain(Option<Retained>),
    Reset(Option<Retained>),
    Disabled,
    NeedsAuth { error: String, retained: Option<Retained> },
    Failed { error: String, retained: Option<Retained>, retry: Option<Retry> },
}

impl Phase {
    pub fn starting(&self) -> Option<&Starting> {
        match self {
            Phase::Starting(starting) => Some(starting),
            _ => None,
        }
    }

    pub fn disabled(&self) -> bool {
        matches!(self, Phase::Disabled)
    }

    pub fn needs_auth(&self) -> bool {
        matches!(self, Phase::NeedsAuth { .. })
    }

    pub fn retained(&self) -> Option<&Retained> {
        match self {
            Phase::Starting(Starting { retained, .. })
            | Phase::Idle { retained }
            | Phase::NeedsAuth { retained, .. }
            | Phase::Failed { retained, .. } => retained.as_ref(),
            Phase::Disabled => None,
        }
    }

    pub fn retry(&self) -> Option<Retry> {
        match self {
            Phase::Starting(Starting { retry, .. }) | Phase::Failed { retry, .. } => *retry,
            _ => None,
        }
    }

    /// `offline`: what a server reports while it has no live connection.
    pub fn offline(&self) -> Status {
        match self {
            Phase::Starting(_) | Phase::Idle { .. } => Status::Pending,
            Phase::Disabled => Status::Disabled,
            Phase::NeedsAuth { error, .. } => Status::NeedsAuth { error: error.clone() },
            Phase::Failed { error, .. } => Status::Failed { error: error.clone() },
        }
    }

    /// `unavailable`: why a request can't reach the server.
    pub fn unavailable(&self, server: &str) -> String {
        match self {
            Phase::Failed { error, retry: Some(_), .. } => {
                format!("MCP server \"{server}\" lost its connection: {error}. It reconnects on the next call; try again shortly.")
            }
            Phase::Failed { error, .. } => format!("MCP server \"{server}\" is not connected: {error}. Reconnect it from /mcps."),
            Phase::NeedsAuth { error, .. } => format!("MCP server \"{server}\" needs authentication: {error}. Sign in from /mcps."),
            Phase::Disabled => format!("MCP server \"{server}\" is disabled."),
            Phase::Starting(_) | Phase::Idle { .. } => format!("MCP server \"{server}\" is not connected."),
        }
    }

    /// `next`, applied in place. Leaving an attempt opens its latch (`settle`), so no one waits out its startup window
    /// for nothing; a server still starting keeps the startup window it began with. Returns whether retained tools
    /// appeared or vanished.
    pub fn advance(&mut self, transition: Transition) -> bool {
        let had = self.retained().is_some();
        let next = match transition {
            Transition::Connecting(started) => match self {
                Phase::Starting(_) => None,
                _ => Some(Phase::Starting(Starting { retained: self.retained().cloned(), retry: self.retry(), ..Starting::new(started) })),
            },
            Transition::Settled => match self {
                Phase::Starting(starting) => Some(Phase::Idle { retained: starting.retained.take() }),
                _ => None,
            },
            Transition::Retain(retained) => match self {
                // A new phase upstream, so the attempt's latch opens; the attempt keeps it, open.
                Phase::Starting(starting) => {
                    starting.settled.send_replace(true);
                    starting.retained = retained;
                    None
                }
                Phase::Idle { .. } => Some(Phase::Idle { retained }),
                Phase::Failed { retained: kept, .. } | Phase::NeedsAuth { retained: kept, .. } => {
                    if retained.is_none() {
                        *kept = None;
                    }
                    None
                }
                Phase::Disabled => None,
            },
            Transition::Reset(retained) => Some(Phase::Idle { retained }),
            Transition::Disabled => Some(Phase::Disabled),
            Transition::NeedsAuth { error, retained } => Some(Phase::NeedsAuth { error, retained }),
            Transition::Failed { error, retained, retry } => Some(Phase::Failed { error, retained, retry }),
        };
        if let Some(next) = next
            && let Phase::Starting(previous) = std::mem::replace(self, next)
        {
            previous.settled.send_replace(true);
        }
        had != self.retained().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn retained() -> Option<Retained> {
        Some(Retained { tools: Arc::new(Vec::new()), instructions: None, skills: Arc::new(Vec::new()) })
    }

    #[test]
    fn retained_tools_follow_the_transitions() {
        let now = tokio::time::Instant::now();
        let mut phase = Phase::Starting(Starting::new(now));
        let latch = phase.starting().unwrap().settled.subscribe();
        assert!(phase.advance(Transition::Retain(retained())));
        // Retaining opens the first attempt's latch; the attempt keeps its window.
        assert!(*latch.borrow());
        assert!(!phase.advance(Transition::Connecting(now)));
        assert!(phase.starting().is_some_and(|s| s.retained.is_some() && s.started == now));
        assert!(!phase.advance(Transition::Settled));
        assert!(matches!(phase, Phase::Idle { retained: Some(_) }));
        let retry = Retry::now();
        assert!(!phase.advance(Transition::Failed { error: "x".into(), retained: retained(), retry: Some(retry) }));
        assert!(!phase.advance(Transition::Connecting(now)));
        assert_eq!(phase.retry(), Some(retry));
        assert!(phase.advance(Transition::Reset(None)));
        assert!(phase.advance(Transition::NeedsAuth { error: "no".into(), retained: retained() }));
        assert_eq!(phase.retry(), None);
        assert!(phase.advance(Transition::Retain(None)));
        assert!(matches!(&phase, Phase::NeedsAuth { error, retained: None } if error == "no"));
        assert!(!phase.advance(Transition::Retain(retained())));
        assert!(!phase.advance(Transition::Disabled));
        assert!(!phase.advance(Transition::Retain(retained())));
        assert!(phase.retained().is_none());
    }

    #[test]
    fn unavailable_messages() {
        let failed = |retry| Phase::Failed { error: "boom".into(), retained: None, retry };
        assert_eq!(
            failed(None).unavailable("s"),
            "MCP server \"s\" is not connected: boom. Reconnect it from /mcps."
        );
        assert_eq!(
            failed(Some(Retry::now())).unavailable("s"),
            "MCP server \"s\" lost its connection: boom. It reconnects on the next call; try again shortly."
        );
        assert_eq!(
            Phase::NeedsAuth { error: "x".into(), retained: None }.unavailable("s"),
            "MCP server \"s\" needs authentication: x. Sign in from /mcps."
        );
        assert_eq!(Phase::Disabled.unavailable("s"), "MCP server \"s\" is disabled.");
        assert_eq!(Phase::Idle { retained: None }.unavailable("s"), "MCP server \"s\" is not connected.");
    }
}
