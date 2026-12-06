//! The browser stream tunnel's process-wide gateway (2.4.5 `core/src/experimental/browser-tunnel.ts` with
//! `plugin-browser/src/tunnel-host.ts`): the upgrade tickets `tunnel.ticket` issues and the server's WebSocket route
//! consumes, the server's own ports that page traffic must never reach, the shared DNS pin store and the limits
//! every attachment's streams count against.
//!
//! A ticket is 32 random bytes (base64url), bound to one attachment (session, connection, attempt), its location and
//! protocol, valid for 30 seconds and usable once. At most 2,048 are pending; an attachment's end revokes its own.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use futures::future::BoxFuture;
use oc_schema::types::LocationRef;
use parking_lot::Mutex;

use super::egress::{PinStore, ReservedPorts};
use super::stream_mux::Socket;

pub const STREAM_CAPABILITY: &str = "tunnel.ws.v1";
pub const BROWSER_TUNNEL_PATH: &str = "/api/experimental/browser/tunnel";
pub const CLOSE_ATTACHMENT_CLOSED: u16 = 4001;
pub const CLOSE_ATTACHMENT_REPLACED: u16 = 4002;
pub const PROTOCOL_VERSION: u32 = 1;

const DEFAULT_TTL: Duration = Duration::from_secs(30);
const MAX_PENDING_TICKETS: usize = 2_048;

/// What runs once the server upgraded a ticket's request: the attachment takes the socket.
pub type OnUpgrade = Box<dyn FnOnce(Socket) -> BoxFuture<'static, ()> + Send>;

/// `TicketBinding`.
pub struct TicketBinding {
    pub location: LocationRef,
    pub session: String,
    pub connection: String,
    pub generation: u64,
    pub protocol: u32,
    pub on_upgrade: OnUpgrade,
}

/// `IssuedTicket`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedTicket {
    pub ticket: String,
    pub expires_in: u64,
    pub protocol: u32,
    pub path: &'static str,
}

struct Entry {
    binding: TicketBinding,
    attachment: String,
    expires_at: Instant,
}

#[derive(Default)]
struct Tickets {
    by_ticket: HashMap<String, Entry>,
    by_attachment: HashMap<String, HashSet<String>>,
}

impl Tickets {
    fn remove(&mut self, ticket: &str) -> Option<Entry> {
        let entry = self.by_ticket.remove(ticket)?;
        if let Some(set) = self.by_attachment.get_mut(&entry.attachment) {
            set.remove(ticket);
            if set.is_empty() {
                self.by_attachment.remove(&entry.attachment);
            }
        }
        Some(entry)
    }

    fn sweep(&mut self, now: Instant) {
        let expired: Vec<String> = self.by_ticket.iter().filter(|(_, e)| e.expires_at <= now).map(|(t, _)| t.clone()).collect();
        for ticket in expired {
            self.remove(&ticket);
        }
    }
}

fn attachment_key(session: &str, connection: &str, generation: u64) -> String {
    format!("{session}\0{connection}\0{generation}")
}

/// `GlobalLimits` (`createGlobalLimits`): streams, pending connects and buffered bytes across every attachment.
pub struct GlobalLimits {
    pub max_streams: usize,
    pub max_pending_connects: usize,
    pub max_buffered_bytes: usize,
    counts: Mutex<(usize, usize, usize)>,
}

impl GlobalLimits {
    pub fn new(max_streams: usize, max_pending_connects: usize, max_buffered_bytes: usize) -> Arc<GlobalLimits> {
        Arc::new(GlobalLimits { max_streams, max_pending_connects, max_buffered_bytes, counts: Mutex::new((0, 0, 0)) })
    }

    /// 512 streams, 128 pending connects and 64 MiB, as upstream's `defaultGlobalLimits`.
    pub fn default_limits() -> Arc<GlobalLimits> {
        Self::new(512, 128, 64 * 1024 * 1024)
    }

    pub fn try_acquire_stream(&self) -> bool {
        let mut c = self.counts.lock();
        if c.0 >= self.max_streams {
            return false;
        }
        c.0 += 1;
        true
    }

    pub fn release_stream(&self) {
        let mut c = self.counts.lock();
        c.0 = c.0.saturating_sub(1);
    }

    pub fn try_acquire_pending_connect(&self) -> bool {
        let mut c = self.counts.lock();
        if c.1 >= self.max_pending_connects {
            return false;
        }
        c.1 += 1;
        true
    }

    pub fn release_pending_connect(&self) {
        let mut c = self.counts.lock();
        c.1 = c.1.saturating_sub(1);
    }

    pub fn try_reserve_bytes(&self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let mut c = self.counts.lock();
        if c.2 + bytes > self.max_buffered_bytes {
            return false;
        }
        c.2 += bytes;
        true
    }

    pub fn release_bytes(&self, bytes: usize) {
        let mut c = self.counts.lock();
        c.2 = c.2.saturating_sub(bytes);
    }

    /// Streams, pending connects and buffered bytes in use.
    pub fn usage(&self) -> (usize, usize, usize) {
        *self.counts.lock()
    }
}

/// `BrowserTunnelGateway`.
pub struct Gateway {
    ttl: Mutex<Duration>,
    tickets: Mutex<Tickets>,
    reserved: Arc<Mutex<HashSet<u16>>>,
    pins: Arc<PinStore>,
    limits: Arc<GlobalLimits>,
}

impl Default for Gateway {
    fn default() -> Self {
        Gateway {
            ttl: Mutex::new(DEFAULT_TTL),
            tickets: Mutex::new(Tickets::default()),
            reserved: Arc::default(),
            pins: PinStore::new(),
            limits: GlobalLimits::default_limits(),
        }
    }
}

impl Gateway {
    pub fn new() -> Arc<Gateway> {
        Arc::new(Gateway::default())
    }

    /// Sets the tickets' lifetime (at least a second); tests shorten it.
    pub fn set_ttl(&self, ttl: Duration) {
        *self.ttl.lock() = ttl.max(Duration::from_secs(1));
    }

    fn ttl(&self) -> Duration {
        self.ttl.lock().max(Duration::from_secs(1))
    }

    /// `issueTicket`.
    pub fn issue(&self, binding: TicketBinding) -> Result<IssuedTicket, String> {
        let ttl = self.ttl();
        let now = Instant::now();
        let mut tickets = self.tickets.lock();
        tickets.sweep(now);
        if tickets.by_ticket.len() >= MAX_PENDING_TICKETS {
            return Err("Too many pending browser tunnel upgrade tickets.".into());
        }
        let mut bytes = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rng(), &mut bytes);
        let ticket = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let attachment = attachment_key(&binding.session, &binding.connection, binding.generation);
        let protocol = binding.protocol;
        tickets.by_attachment.entry(attachment.clone()).or_default().insert(ticket.clone());
        tickets.by_ticket.insert(ticket.clone(), Entry { binding, attachment, expires_at: now + ttl });
        let expires_in = ((ttl.as_millis() as f64) / 1000.0).round().max(1.0) as u64;
        Ok(IssuedTicket { ticket, expires_in, protocol, path: BROWSER_TUNNEL_PATH })
    }

    /// `consumeTicket`: the binding of a live ticket whose session, connection, protocol and location all match,
    /// removed so it can never be replayed. A ticket that does not match stays until it expires.
    pub fn consume(&self, ticket: &str, location: &LocationRef, session: &str, connection: &str, protocol: f64) -> Option<TicketBinding> {
        let now = Instant::now();
        let mut tickets = self.tickets.lock();
        let entry = tickets.by_ticket.get(ticket)?;
        if entry.expires_at <= now {
            tickets.remove(ticket);
            return None;
        }
        let binding = &entry.binding;
        if binding.session != session
            || binding.connection != connection
            || binding.protocol as f64 != protocol
            || binding.location.directory != location.directory
            || binding.location.workspace_id != location.workspace_id
        {
            return None;
        }
        tickets.remove(ticket).map(|entry| entry.binding)
    }

    /// `revokeAttachment`: forgets every pending ticket of one attachment.
    pub fn revoke_attachment(&self, session: &str, connection: &str, generation: u64) {
        let key = attachment_key(session, connection, generation);
        let mut tickets = self.tickets.lock();
        let Some(set) = tickets.by_attachment.get(&key).cloned() else { return };
        for ticket in set {
            tickets.remove(&ticket);
        }
    }

    /// Pending tickets (tests).
    pub fn pending(&self) -> usize {
        self.tickets.lock().by_ticket.len()
    }

    pub fn add_reserved_local_port(&self, port: u16) {
        if port >= 1 {
            self.reserved.lock().insert(port);
        }
    }

    pub fn remove_reserved_local_port(&self, port: u16) {
        self.reserved.lock().remove(&port);
    }

    /// `reservedLocalPorts`, read at every policy decision.
    pub fn reserved_local_ports(&self) -> ReservedPorts {
        let reserved = self.reserved.clone();
        Arc::new(move || reserved.lock().clone())
    }

    pub fn pin_store(&self) -> Arc<PinStore> {
        self.pins.clone()
    }

    pub fn limits(&self) -> Arc<GlobalLimits> {
        self.limits.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(session: &str, connection: &str, generation: u64) -> TicketBinding {
        TicketBinding {
            location: LocationRef { directory: "/work".into(), workspace_id: None },
            session: session.into(),
            connection: connection.into(),
            generation,
            protocol: 1,
            on_upgrade: Box::new(|_| Box::pin(async {})),
        }
    }

    fn at(directory: &str) -> LocationRef {
        LocationRef { directory: directory.into(), workspace_id: None }
    }

    #[test]
    fn tickets_are_single_use_and_bound_to_their_attachment() {
        let gateway = Gateway::new();
        let issued = gateway.issue(binding("ses_1", "c1", 0)).unwrap();
        assert_eq!((issued.expires_in, issued.protocol, issued.path), (30, 1, BROWSER_TUNNEL_PATH));
        assert_eq!(issued.ticket.len(), 43);
        assert!(issued.ticket.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        // Mismatches leave the ticket in place.
        assert!(gateway.consume(&issued.ticket, &at("/other"), "ses_1", "c1", 1.0).is_none());
        assert!(gateway.consume(&issued.ticket, &at("/work"), "ses_2", "c1", 1.0).is_none());
        assert!(gateway.consume(&issued.ticket, &at("/work"), "ses_1", "c2", 1.0).is_none());
        assert!(gateway.consume(&issued.ticket, &at("/work"), "ses_1", "c1", 2.0).is_none());
        let workspace = LocationRef { directory: "/work".into(), workspace_id: Some("wrk_1".into()) };
        assert!(gateway.consume(&issued.ticket, &workspace, "ses_1", "c1", 1.0).is_none());
        assert!(gateway.consume("unknown", &at("/work"), "ses_1", "c1", 1.0).is_none());
        let consumed = gateway.consume(&issued.ticket, &at("/work"), "ses_1", "c1", 1.0).unwrap();
        assert_eq!(consumed.generation, 0);
        assert!(gateway.consume(&issued.ticket, &at("/work"), "ses_1", "c1", 1.0).is_none());
        assert_eq!(gateway.pending(), 0);
    }

    #[test]
    fn revoking_an_attachment_forgets_only_its_tickets() {
        let gateway = Gateway::new();
        let a = gateway.issue(binding("ses_1", "c1", 0)).unwrap();
        let b = gateway.issue(binding("ses_1", "c1", 0)).unwrap();
        let other = gateway.issue(binding("ses_1", "c1", 1)).unwrap();
        gateway.revoke_attachment("ses_1", "c1", 0);
        assert!(gateway.consume(&a.ticket, &at("/work"), "ses_1", "c1", 1.0).is_none());
        assert!(gateway.consume(&b.ticket, &at("/work"), "ses_1", "c1", 1.0).is_none());
        assert!(gateway.consume(&other.ticket, &at("/work"), "ses_1", "c1", 1.0).is_some());
    }

    #[test]
    fn tickets_expire_and_pending_tickets_are_capped() {
        let gateway = Gateway::new();
        gateway.set_ttl(Duration::from_millis(10));
        let issued = gateway.issue(binding("ses_1", "c1", 0)).unwrap();
        assert_eq!(issued.expires_in, 1);
        std::thread::sleep(Duration::from_millis(1100));
        assert!(gateway.consume(&issued.ticket, &at("/work"), "ses_1", "c1", 1.0).is_none());
        assert_eq!(gateway.pending(), 0);

        let gateway = Gateway::new();
        for _ in 0..MAX_PENDING_TICKETS {
            gateway.issue(binding("ses_1", "c1", 0)).unwrap();
        }
        assert_eq!(gateway.issue(binding("ses_1", "c1", 0)).unwrap_err(), "Too many pending browser tunnel upgrade tickets.");
    }

    #[test]
    fn reserved_ports_and_limits() {
        let gateway = Gateway::new();
        gateway.add_reserved_local_port(4096);
        gateway.add_reserved_local_port(0);
        let ports = gateway.reserved_local_ports();
        assert_eq!(ports(), HashSet::from([4096]));
        gateway.remove_reserved_local_port(4096);
        assert!(ports().is_empty());
        let limits = GlobalLimits::new(1, 1, 10);
        assert!(limits.try_acquire_stream());
        assert!(!limits.try_acquire_stream());
        limits.release_stream();
        assert!(limits.try_acquire_stream());
        assert!(limits.try_reserve_bytes(10));
        assert!(!limits.try_reserve_bytes(1));
        assert!(limits.try_reserve_bytes(0));
        limits.release_bytes(4);
        assert!(limits.try_reserve_bytes(4));
    }
}
