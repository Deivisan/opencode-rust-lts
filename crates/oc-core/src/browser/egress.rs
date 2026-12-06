//! The browser stream tunnel's egress policy (2.4.5 `plugin-browser/src/egress-policy.ts`, 701 lines): which
//! targets a desktop attachment may reach through the server. It applies to the binary stream tunnel and, on an
//! attachment that started with `browser_stream_tunnel` on, to the legacy `tunnel.open` too.
//!
//! - Address classes: `public`, `loopback`, `private` (RFC 1918, CGNAT, ULA), `metadata` (link-local, the cloud
//!   metadata addresses and host names) and `reserved` (unspecified, multicast, broadcast, discard-only, local-use
//!   NAT64). Metadata and reserved targets are always refused; IPv4-mapped, NAT64 and 6to4 addresses are classed by
//!   the IPv4 address they carry.
//! - Loopback is allowed for `localhost`, `*.localhost` and loopback literals, for a grant, or for a name the OS hosts
//!   file maps only to direct loopback (read at most 1 MiB, cached by file identity); private targets only with a
//!   grant or `OPENCODE_BROWSER_ALLOW_PRIVATE_LAN`. Management ports and the server's own ports are refused on both.
//! - `.localhost` must resolve to direct loopback, whatever the grants.
//! - Every resolved address must pass and all must share one class; a name keeps the class it first resolved to for
//!   the life of the process (pin stores of 65,536 public and 4,096 local names, failing closed when full).
//!
//! The decisions and their texts are upstream's. Tests inject the resolver and never connect beyond loopback.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

/// `AddressClass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AddressClass {
    Public,
    Loopback,
    Private,
    Metadata,
    Reserved,
}

/// Hard cap on sticky public host name pins; a full table fails closed on new public hosts without evicting history.
pub const DEFAULT_MAX_PUBLIC_PINS: usize = 65_536;
/// Hard cap on sticky local (loopback/private) host name pins, isolated from public-host traffic.
pub const DEFAULT_MAX_LOCAL_PINS: usize = 4_096;
/// Maximum OS hosts file size parsed for automatic loopback alias authorization (1 MiB).
const MAX_HOSTS_FILE_BYTES: u64 = 1024 * 1024;
/// Node's `autoSelectFamilyAttemptTimeout`: how long one address may take before the next is tried.
const ATTEMPT_TIMEOUT: Duration = Duration::from_millis(250);

/// Non-HTTP infrastructure and management ports refused on loopback and private targets, so a loaded page cannot
/// reach local SSH, mail, SMB, Docker or Kubernetes control planes.
pub const BLOCKED_MANAGEMENT_PORTS: &[u16] = &[22, 23, 25, 111, 135, 137, 138, 139, 445, 2375, 2376, 6443, 10250];

const METADATA_HOSTS: &[&str] = &[
    "metadata",
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "instance-data.ec2.internal",
    "metadata.azure.internal",
    "metadata.packet.net",
    "metadata.platformequinix.com",
];

/// `ResolvedAddress`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub address: String,
    pub family: u8,
}

impl Resolved {
    fn new(address: impl Into<String>, family: u8) -> Self {
        Resolved { address: address.into(), family }
    }
}

/// A failed resolve or connect. `Denied` is upstream's `EgressDeniedError` (a stream answers it with
/// `POLICY_DENIED`); anything else is a plain `Error` (`CONNECT_FAILED`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgressError {
    Denied(String),
    Failed(String),
}

impl EgressError {
    pub fn message(&self) -> &str {
        match self {
            EgressError::Denied(m) | EgressError::Failed(m) => m,
        }
    }

    pub fn is_denied(&self) -> bool {
        matches!(self, EgressError::Denied(_))
    }
}

impl std::fmt::Display for EgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

fn denied(message: &str) -> EgressError {
    EgressError::Denied(message.to_string())
}

/// `PolicyDecision`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    pub class: AddressClass,
    /// Why it was refused (`None` when allowed).
    pub reason: Option<&'static str>,
}

impl Decision {
    fn allow(class: AddressClass) -> Self {
        Decision { allowed: true, class, reason: None }
    }

    fn deny(class: AddressClass, reason: &'static str) -> Self {
        Decision { allowed: false, class, reason: Some(reason) }
    }
}

/// `PinStore`: the class each host name first resolved to, shared by every attachment of the process. Public and
/// local names have separate capacities, so many public names cannot starve local previews.
pub struct PinStore {
    inner: Mutex<Pins>,
    pub max_public: usize,
    pub max_local: usize,
}

#[derive(Default)]
struct Pins {
    public: HashSet<String>,
    local: HashMap<String, AddressClass>,
}

impl PinStore {
    pub fn new() -> Arc<PinStore> {
        Self::with_capacity(DEFAULT_MAX_PUBLIC_PINS, DEFAULT_MAX_LOCAL_PINS)
    }

    pub fn with_capacity(max_public: usize, max_local: usize) -> Arc<PinStore> {
        Arc::new(PinStore { inner: Mutex::new(Pins::default()), max_public, max_local })
    }

    /// The class a name is pinned to.
    pub fn get(&self, name: &str) -> Option<AddressClass> {
        let pins = self.inner.lock();
        if pins.public.contains(name) {
            return Some(AddressClass::Public);
        }
        pins.local.get(name).copied()
    }

    /// Pins a name to a class (tests seed the store with it).
    pub fn pin(&self, name: &str, class: AddressClass) {
        let mut pins = self.inner.lock();
        match class {
            AddressClass::Public => {
                pins.public.insert(name.to_string());
            }
            other => {
                pins.local.insert(name.to_string(), other);
            }
        }
    }
}

/// A DNS resolver (`Resolver`); tests inject one.
pub type Resolver = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<Resolved>, String>> + Send + Sync>;

/// The server's own local ports (`reservedLocalPorts`), read on every decision.
pub type ReservedPorts = Arc<dyn Fn() -> HashSet<u16> + Send + Sync>;

/// `AttachmentPolicyOptions`.
#[derive(Default, Clone)]
pub struct PolicyOptions {
    pub reserved_local_ports: Option<ReservedPorts>,
    /// `None`: `OPENCODE_BROWSER_ALLOW_PRIVATE_LAN` decides.
    pub allow_private_lan: Option<bool>,
    pub pin_store: Option<Arc<PinStore>>,
    pub hosts_file_path: Option<PathBuf>,
    pub resolve: Option<Resolver>,
}

/// `readAllowPrivateLanEnv`: `1`, `true` or `yes` (any case, trimmed).
pub fn read_allow_private_lan_env(value: Option<&str>) -> bool {
    let Some(value) = value else { return false };
    matches!(js_trim(value).to_lowercase().as_str(), "1" | "true" | "yes")
}

/// One attachment's policy (`makePolicy`): its grants, plus the shared pins and the server's reserved ports.
pub struct Policy {
    granted: Mutex<HashMap<String, HashSet<u16>>>,
    allow_private_lan: bool,
    reserved_local_ports: Option<ReservedPorts>,
    pins: Arc<PinStore>,
    hosts_file_path: PathBuf,
    resolve: Option<Resolver>,
}

impl Policy {
    pub fn new(options: PolicyOptions) -> Arc<Policy> {
        let allow_private_lan = options.allow_private_lan.unwrap_or_else(|| {
            read_allow_private_lan_env(std::env::var("OPENCODE_BROWSER_ALLOW_PRIVATE_LAN").ok().as_deref())
        });
        Arc::new(Policy {
            granted: Mutex::new(HashMap::new()),
            allow_private_lan,
            reserved_local_ports: options.reserved_local_ports,
            pins: options.pin_store.unwrap_or_else(PinStore::new),
            hosts_file_path: options.hosts_file_path.unwrap_or_else(default_hosts_file_path),
            resolve: options.resolve,
        })
    }

    fn is_reserved_port(&self, port: u16) -> bool {
        BLOCKED_MANAGEMENT_PORTS.contains(&port) || self.reserved_local_ports.as_ref().is_some_and(|ports| ports().contains(&port))
    }

    fn is_granted(&self, host: &str, port: u16) -> bool {
        self.granted.lock().get(&normalize_host(host)).is_some_and(|ports| ports.contains(&port))
    }

    fn evaluate(&self, host: &str, port: u16, address: &str, hosts_loopback: Option<&HashSet<String>>) -> Decision {
        let normalized = normalize_host(host);
        if normalized.is_empty() || is_metadata_host(&normalized) {
            return Decision::deny(AddressClass::Metadata, "Target blocked by egress policy: metadata target.");
        }
        let class = classify_ip(address);
        if matches!(class, AddressClass::Metadata | AddressClass::Reserved) {
            return Decision::deny(class, "Target blocked by egress policy: reserved target address.");
        }
        // RFC 6761, before grants or the private-LAN opt-in: `.localhost` may only resolve to direct loopback.
        if is_reserved_localhost_domain(&normalized) && !is_direct_loopback_address(address) {
            return Decision::deny(class, "Target blocked by egress policy: .localhost must resolve to loopback.");
        }
        match class {
            AddressClass::Loopback => {
                if self.is_reserved_port(port) {
                    return Decision::deny(class, "Target blocked by egress policy: protected local port.");
                }
                let hosts_authorized =
                    is_direct_loopback_address(address) && hosts_loopback.is_some_and(|hosts| hosts.contains(&normalized));
                if is_loopback_host_name(&normalized) || self.is_granted(&normalized, port) || hosts_authorized {
                    return Decision::allow(class);
                }
                Decision::deny(class, "Target blocked by egress policy: loopback target is not authorized.")
            }
            AddressClass::Private => {
                if self.is_reserved_port(port) {
                    return Decision::deny(class, "Target blocked by egress policy: protected private port.");
                }
                if self.allow_private_lan || self.is_granted(&normalized, port) {
                    return Decision::allow(class);
                }
                Decision::deny(class, "Target blocked by egress policy: private network target is not authorized.")
            }
            _ => Decision::allow(AddressClass::Public),
        }
    }

    /// `grant(host, port, extraPorts)`: lets this attachment reach a private preview host on these ports. Metadata
    /// names and addresses, reserved addresses and management or server-owned ports are refused.
    pub fn grant(&self, host: &str, port: i64, extra_ports: &[i64]) -> Result<(), EgressError> {
        let normalized = normalize_host(host);
        if normalized.is_empty() || is_metadata_host(&normalized) {
            return Err(EgressError::Denied(format!("Cannot grant reserved metadata host: {host}")));
        }
        if let Some(literal) = parse_ip_literal(&normalized)
            && matches!(classify_ip(&literal.address), AddressClass::Metadata | AddressClass::Reserved)
        {
            return Err(EgressError::Denied(format!("Cannot grant reserved address: {host}")));
        }
        let ports: Vec<i64> = std::iter::once(port).chain(extra_ports.iter().copied()).collect();
        for candidate in &ports {
            if !(1..=65_535).contains(candidate) {
                return Err(EgressError::Denied(format!("Invalid port in grant: {candidate}")));
            }
            if self.is_reserved_port(*candidate as u16) {
                return Err(EgressError::Denied(format!("Cannot grant protected management port {candidate}.")));
            }
        }
        let mut granted = self.granted.lock();
        let existing = granted.entry(normalized).or_default();
        existing.extend(ports.iter().map(|p| *p as u16));
        Ok(())
    }

    /// `evaluateAddress(host, port, address)`.
    pub fn evaluate_address(&self, host: &str, port: u16, address: &str) -> Decision {
        self.evaluate(host, port, address, None)
    }

    /// `resolveTarget`: resolves the host once, checks every address, requires one class for all of them and the
    /// class the name was pinned to, and returns the checked addresses.
    pub async fn resolve_target(&self, host: &str, port: u16, cancel: Option<&CancellationToken>) -> Result<Vec<Resolved>, EgressError> {
        let cancelled = || cancel.is_some_and(|c| c.is_cancelled());
        let normalized = normalize_host(host);
        if normalized.is_empty() {
            return Err(denied("Target blocked by egress policy: empty target host."));
        }
        if is_metadata_host(&normalized) {
            return Err(denied("Target blocked by egress policy: metadata target."));
        }
        let literal = parse_ip_literal(&normalized);
        let resolved = match &literal {
            Some(literal) => vec![literal.clone()],
            None => match &self.resolve {
                Some(resolve) => resolve(normalized.clone()).await.map_err(EgressError::Failed)?,
                None => default_resolve(&normalized).await.map_err(EgressError::Failed)?,
            },
        };
        if cancelled() {
            return Err(EgressError::Failed("Browser tunnel connection was cancelled.".into()));
        }
        if resolved.is_empty() {
            return Err(EgressError::Failed(format!("Could not resolve target host: {normalized}")));
        }
        // The hosts file is read whenever a custom name resolves to direct loopback, grant or not.
        let needs_hosts = literal.is_none()
            && !is_loopback_host_name(&normalized)
            && resolved.iter().any(|candidate| is_direct_loopback_address(&candidate.address));
        let hosts_loopback = if needs_hosts { Some(load_hosts_loopback_set(&self.hosts_file_path).await) } else { None };
        if cancelled() {
            return Err(EgressError::Failed("Browser tunnel connection was cancelled.".into()));
        }
        // Every address must pass and share one class, so a dual-record answer cannot smuggle a local address beside
        // a public one.
        let mut uniform: Option<AddressClass> = None;
        for candidate in &resolved {
            let decision = self.evaluate(&normalized, port, &candidate.address, hosts_loopback.as_deref());
            if !decision.allowed {
                return Err(denied(decision.reason.unwrap_or_default()));
            }
            if !matches!(decision.class, AddressClass::Public | AddressClass::Loopback | AddressClass::Private) {
                return Err(denied("Target blocked by egress policy: reserved target address."));
            }
            match uniform {
                None => uniform = Some(decision.class),
                Some(class) if class != decision.class => {
                    return Err(denied("Target blocked by egress policy: mixed address classes."));
                }
                Some(_) => {}
            }
        }
        let Some(uniform) = uniform else { return Err(denied("Target blocked by egress policy: unclassified target.")) };
        // A sticky, process-wide class pin for every name that is neither a literal nor `*.localhost`.
        if literal.is_none() && !is_loopback_host_name(&normalized) {
            let mut pins = self.pins.inner.lock();
            let pinned = if pins.public.contains(&normalized) { Some(AddressClass::Public) } else { pins.local.get(&normalized).copied() };
            match pinned {
                None if uniform == AddressClass::Public => {
                    if pins.public.len() >= self.pins.max_public {
                        return Err(denied("Target blocked by egress policy: DNS pin capacity exceeded."));
                    }
                    pins.public.insert(normalized.clone());
                }
                None => {
                    if pins.local.len() >= self.pins.max_local {
                        return Err(denied("Target blocked by egress policy: local DNS pin capacity exceeded."));
                    }
                    pins.local.insert(normalized.clone(), uniform);
                }
                Some(pinned) if pinned != uniform => {
                    return Err(denied("Target blocked by egress policy: DNS address class changed."));
                }
                Some(_) => {}
            }
        }
        Ok(resolved)
    }
}

/// A connected target: a TCP socket in the server, anything duplex in tests.
pub trait TargetIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static> TargetIo for T {}

/// `resolveAndConnect`: connects only to checked addresses, falling back from one to the next as Node's
/// `autoSelectFamily` does (families alternating, starting with the first answer's), within `timeout`.
pub async fn resolve_and_connect(
    host: &str,
    port: u16,
    policy: &Policy,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<TcpStream, EgressError> {
    let cancelled = || EgressError::Failed("Browser tunnel connection was cancelled.".into());
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let verified = policy.resolve_target(host, port, Some(cancel)).await?;
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let attempts = attempt_order(&verified);
    let connect = async {
        let mut last = None;
        for (index, address) in attempts.iter().enumerate() {
            let target = SocketAddr::new(*address, port);
            let attempt = TcpStream::connect(target);
            let outcome = if index + 1 < attempts.len() {
                match tokio::time::timeout(ATTEMPT_TIMEOUT, attempt).await {
                    Ok(outcome) => outcome,
                    Err(_) => Err(std::io::Error::from(std::io::ErrorKind::TimedOut)),
                }
            } else {
                attempt.await
            };
            match outcome {
                Ok(stream) => return Ok(stream),
                Err(error) => last = Some((error, target)),
            }
        }
        let (error, target) = last.expect("a resolved target has an address");
        Err(EgressError::Failed(format!("connect {} {}:{}", super::files::errno(&error).0, target.ip(), target.port())))
    };
    let stream = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(cancelled()),
        result = tokio::time::timeout(timeout, connect) => match result {
            Ok(result) => result?,
            Err(_) => return Err(EgressError::Failed("Browser tunnel target connection timed out.".into())),
        },
    };
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// The order Node tries a host's addresses in: each address once, families alternating, starting with the family
/// of the first.
fn attempt_order(verified: &[Resolved]) -> Vec<IpAddr> {
    let mut first: Vec<IpAddr> = Vec::new();
    let mut second: Vec<IpAddr> = Vec::new();
    let mut leading = None;
    for candidate in verified {
        let bare = candidate.address.split('%').next().unwrap_or_default();
        let Ok(ip) = bare.parse::<IpAddr>() else { continue };
        let family = if ip.is_ipv4() { 4 } else { 6 };
        let leading = *leading.get_or_insert(family);
        let list = if family == leading { &mut first } else { &mut second };
        if !list.contains(&ip) {
            list.push(ip);
        }
    }
    let mut out = Vec::new();
    for i in 0..first.len().max(second.len()) {
        out.extend(first.get(i));
        out.extend(second.get(i));
    }
    out
}

/// Node's `dns.lookup(host, { all: true, verbatim: true })`.
async fn default_resolve(host: &str) -> Result<Vec<Resolved>, String> {
    let addresses = tokio::net::lookup_host((host, 0)).await.map_err(|_| format!("getaddrinfo ENOTFOUND {host}"))?;
    let mut out: Vec<Resolved> = Vec::new();
    for address in addresses {
        let entry = match address.ip() {
            IpAddr::V4(ip) => Resolved::new(ip.to_string(), 4),
            IpAddr::V6(ip) => Resolved::new(ip.to_string(), 6),
        };
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    Ok(out)
}

/// JavaScript's `String.prototype.trim`.
fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `normalizeHost`: trimmed, without brackets or trailing dots, lowercase.
pub fn normalize_host(host: &str) -> String {
    let trimmed = js_trim(host);
    let trimmed = trimmed.strip_prefix('[').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix(']').unwrap_or(trimmed);
    trimmed.trim_end_matches('.').to_lowercase()
}

/// `isMetadataHost`.
pub fn is_metadata_host(host: &str) -> bool {
    let normalized = normalize_host(host);
    METADATA_HOSTS.contains(&normalized.as_str()) || normalized.ends_with(".metadata.google.internal")
}

fn is_reserved_localhost_domain(normalized: &str) -> bool {
    normalized == "localhost" || normalized.ends_with(".localhost")
}

/// `isLoopbackHostName`: `localhost`, `*.localhost` or a direct loopback literal.
pub fn is_loopback_host_name(host: &str) -> bool {
    let normalized = normalize_host(host);
    if is_reserved_localhost_domain(&normalized) {
        return true;
    }
    parse_ip_literal(&normalized).is_some_and(|literal| is_direct_loopback_address(&literal.address))
}

/// Node's `net.isIP`: 4, 6 or 0. IPv4 is strict dotted decimal; IPv6 may carry a zone (`%eth0`).
fn is_ip(input: &str) -> u8 {
    if input.parse::<Ipv4Addr>().is_ok() {
        return 4;
    }
    let (bare, zone) = match input.split_once('%') {
        Some((bare, zone)) => (bare, Some(zone)),
        None => (input, None),
    };
    if let Some(zone) = zone
        && (zone.is_empty() || !zone.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':')))
    {
        return 0;
    }
    if bare.parse::<Ipv6Addr>().is_ok() { 6 } else { 0 }
}

fn ipv6_groups(address: &str) -> Option<[u16; 8]> {
    address.split('%').next()?.parse::<Ipv6Addr>().ok().map(|ip| ip.segments())
}

fn ipv4_number(address: &str) -> u32 {
    address.parse::<Ipv4Addr>().map(u32::from).unwrap_or(0)
}

/// `isDirectLoopbackAddress`: only `127.0.0.0/8`, `::1` and `::ffff:127.0.0.0/8`, never NAT64, 6to4 or other
/// spellings.
pub fn is_direct_loopback_address(input: &str) -> bool {
    let trimmed = js_trim(input).to_lowercase();
    if trimmed.is_empty() || trimmed.contains('%') {
        return false;
    }
    match is_ip(&trimmed) {
        4 => ipv4_number(&trimmed) >> 24 == 127,
        6 => {
            let Some(g) = ipv6_groups(&trimmed) else { return false };
            if g[..7].iter().all(|x| *x == 0) && g[7] == 1 {
                return true;
            }
            g[..5].iter().all(|x| *x == 0) && g[5] == 0xffff && g[6] >> 8 == 127
        }
        _ => false,
    }
}

/// `defaultHostsFilePath`.
pub fn default_hosts_file_path() -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var("SystemRoot")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var("windir").ok().filter(|v| !v.is_empty()))
            .unwrap_or_else(|| "C:\\Windows".into());
        return PathBuf::from(root).join("System32").join("drivers").join("etc").join("hosts");
    }
    PathBuf::from("/etc/hosts")
}

/// `parseHostsLoopbackEntries`: the names a hosts file maps unambiguously to direct loopback. Names that also
/// appear with any other address, metadata names and IP-looking names are left out.
pub fn parse_hosts_loopback_entries(content: &str) -> HashSet<String> {
    let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut loopback = HashSet::new();
    let mut other = HashSet::new();
    for raw in stripped.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = js_trim(raw.split_once('#').map_or(raw, |(before, _)| before));
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split(|c: char| c.is_whitespace() || c == '\u{feff}').filter(|t| !t.is_empty()).collect();
        if tokens.len() < 2 {
            continue;
        }
        let is_loopback = is_direct_loopback_address(tokens[0]);
        for token in &tokens[1..] {
            let alias = normalize_host(token);
            if alias.is_empty() || is_metadata_host(&alias) || parse_ip_literal(&alias).is_some() {
                continue;
            }
            if is_loopback {
                loopback.insert(alias);
            } else {
                other.insert(alias);
            }
        }
    }
    for conflicted in &other {
        loopback.remove(conflicted);
    }
    loopback
}

/// The identity a cached hosts file was read with.
#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    mtime_ns: i128,
    ctime_ns: i128,
    size: u64,
}

/// Cached hosts files: each path's stamp and loopback names.
type HostsCache = HashMap<PathBuf, (FileStamp, Arc<HashSet<String>>)>;

static HOSTS_CACHE: LazyLock<Mutex<HostsCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// `loadHostsLoopbackSet`: reads the hosts file through one open handle (a regular file of at most 1 MiB, read
/// without blocking on a FIFO), cached by file identity and timestamps. Anything unreadable counts as empty.
pub async fn load_hosts_loopback_set(path: &Path) -> Arc<HashSet<String>> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || read_hosts_file(&path)).await.unwrap_or_default()
}

fn read_hosts_file(path: &Path) -> Arc<HashSet<String>> {
    use std::io::Read;
    let file = match open_nonblocking(path) {
        Ok(file) => file,
        Err(_) => {
            HOSTS_CACHE.lock().remove(path);
            return Arc::default();
        }
    };
    let Ok(info) = file.metadata() else { return Arc::default() };
    if !info.is_file() || info.len() > MAX_HOSTS_FILE_BYTES {
        HOSTS_CACHE.lock().remove(path);
        return Arc::default();
    }
    let stamp = stamp(&info);
    if let Some((cached, hosts)) = HOSTS_CACHE.lock().get(path)
        && *cached == stamp
    {
        return hosts.clone();
    }
    let mut buffer = Vec::new();
    if (&file).take(MAX_HOSTS_FILE_BYTES + 1).read_to_end(&mut buffer).is_err() {
        return Arc::default();
    }
    if buffer.len() as u64 > MAX_HOSTS_FILE_BYTES {
        HOSTS_CACHE.lock().remove(path);
        return Arc::default();
    }
    let hosts = Arc::new(parse_hosts_loopback_entries(&String::from_utf8_lossy(&buffer)));
    let mut cache = HOSTS_CACHE.lock();
    if cache.len() >= 16 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stamp, hosts.clone()));
    hosts
}

#[cfg(unix)]
fn open_nonblocking(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)
}

#[cfg(not(unix))]
fn open_nonblocking(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

#[cfg(unix)]
fn stamp(info: &std::fs::Metadata) -> FileStamp {
    use std::os::unix::fs::MetadataExt;
    FileStamp {
        dev: info.dev(),
        ino: info.ino(),
        mtime_ns: info.mtime() as i128 * 1_000_000_000 + info.mtime_nsec() as i128,
        ctime_ns: info.ctime() as i128 * 1_000_000_000 + info.ctime_nsec() as i128,
        size: info.size(),
    }
}

#[cfg(not(unix))]
fn stamp(info: &std::fs::Metadata) -> FileStamp {
    let ns = |t: std::io::Result<std::time::SystemTime>| {
        t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128)
    };
    FileStamp { dev: 0, ino: 0, mtime_ns: ns(info.modified()), ctime_ns: ns(info.created()), size: info.len() }
}

/// `parseIpLiteral`: an IPv4 or IPv6 literal (a zone is dropped), including the IPv4 spellings a URL accepts
/// (`2130706433`, `0x7f000001`, `0177.0.0.1`, `127.1`).
pub fn parse_ip_literal(host: &str) -> Option<Resolved> {
    let normalized = normalize_host(host);
    if normalized.is_empty() {
        return None;
    }
    let bare = normalized.split('%').next().unwrap_or_default();
    match is_ip(bare) {
        4 => return Some(Resolved::new(bare, 4)),
        6 => return Some(Resolved::new(bare, 6)),
        _ => {}
    }
    if !bare.contains(':') && !bare.is_empty() && bare.chars().all(|c| c.is_ascii_hexdigit() || c == 'x' || c == '.') {
        let parsed = url::Url::parse(&format!("http://{bare}/")).ok()?;
        if let Some(url::Host::Ipv4(ip)) = parsed.host() {
            return Some(Resolved::new(ip.to_string(), 4));
        }
    }
    None
}

/// `classifyIp`.
pub fn classify_ip(input: &str) -> AddressClass {
    let address = js_trim(input.split('%').next().unwrap_or_default()).to_lowercase();
    match is_ip(&address) {
        4 => classify_ipv4(ipv4_number(&address)),
        6 => ipv6_groups(&address).map_or(AddressClass::Reserved, classify_ipv6),
        _ => AddressClass::Reserved,
    }
}

fn classify_ipv4(ip: u32) -> AddressClass {
    let [a, b, c, d] = ip.to_be_bytes();
    // 0.0.0.0/8 ("this network"), 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved, broadcast).
    if a == 0 || a >= 224 {
        return AddressClass::Reserved;
    }
    if a == 127 {
        return AddressClass::Loopback;
    }
    // Link-local and cloud metadata (169.254.0.0/16) and Alibaba's 100.100.100.200.
    if a == 169 && b == 254 {
        return AddressClass::Metadata;
    }
    if a == 100 && b == 100 && c == 100 && d == 200 {
        return AddressClass::Metadata;
    }
    // RFC 1918 and RFC 6598 CGNAT (100.64.0.0/10).
    if a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 100 && (64..=127).contains(&b)) {
        return AddressClass::Private;
    }
    AddressClass::Public
}

fn classify_ipv6(g: [u16; 8]) -> AddressClass {
    if g.iter().all(|x| *x == 0) {
        return AddressClass::Reserved;
    }
    if g[..7].iter().all(|x| *x == 0) && g[7] == 1 {
        return AddressClass::Loopback;
    }
    // Multicast ff00::/8 and RFC 6666 discard-only 100::/64.
    if g[0] & 0xff00 == 0xff00 || (g[0] == 0x0100 && g[1] == 0 && g[2] == 0 && g[3] == 0) {
        return AddressClass::Reserved;
    }
    // RFC 8215 local-use NAT64 64:ff9b:1::/48.
    if g[0] == 0x0064 && g[1] == 0xff9b && g[2] == 1 {
        return AddressClass::Reserved;
    }
    // Link-local fe80::/10 and deprecated site-local fec0::/10.
    if g[0] & 0xffc0 == 0xfe80 || g[0] & 0xffc0 == 0xfec0 {
        return AddressClass::Metadata;
    }
    // AWS IMDS fd00:ec2::254.
    if g == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254] {
        return AddressClass::Metadata;
    }
    let embedded = |hi: u16, lo: u16| ((hi as u32) << 16) | lo as u32;
    // IPv4-mapped ::ffff:0:0/96, IPv4-translated ::ffff:0:0:0/96 and well-known NAT64 64:ff9b::/96.
    let mapped = g[..4].iter().all(|x| *x == 0) && ((g[4] == 0 && g[5] == 0xffff) || (g[4] == 0xffff && g[5] == 0));
    let nat64 = g[0] == 0x0064 && g[1] == 0xff9b && g[2..6].iter().all(|x| *x == 0);
    if mapped || nat64 {
        return classify_ipv4(embedded(g[6], g[7]));
    }
    // 6to4 2002::/16 carries IPv4 in groups 1 and 2.
    if g[0] == 0x2002 {
        return classify_ipv4(embedded(g[1], g[2]));
    }
    // Unique local fc00::/7.
    if g[0] & 0xfe00 == 0xfc00 {
        return AddressClass::Private;
    }
    AddressClass::Public
}

#[cfg(test)]
mod tests {
    //! Upstream's `egress-policy.test.ts` and the policy half of `egress-connect.test.ts`. Resolvers are injected;
    //! nothing here resolves a real name or connects beyond loopback.
    use super::*;

    fn resolver(f: impl Fn(&str) -> Vec<Resolved> + Send + Sync + 'static) -> Resolver {
        let f = Arc::new(f);
        Arc::new(move |host: String| {
            let f = f.clone();
            Box::pin(async move { Ok(f(&host)) })
        })
    }

    fn v4(address: &str) -> Resolved {
        Resolved::new(address, 4)
    }

    fn v6(address: &str) -> Resolved {
        Resolved::new(address, 6)
    }

    fn reserved(ports: &[u16]) -> Option<ReservedPorts> {
        let ports: HashSet<u16> = ports.iter().copied().collect();
        Some(Arc::new(move || ports.clone()))
    }

    #[test]
    fn blocks_metadata_link_local_unspecified_multicast_and_mapped_bypasses() {
        let policy = Policy::new(PolicyOptions { allow_private_lan: Some(true), ..Default::default() });
        let blocked = [
            ("169.254.169.254", "169.254.169.254"),
            ("169.254.170.2", "169.254.170.2"),
            ("100.100.100.200", "100.100.100.200"),
            ("metadata.google.internal", "169.254.169.254"),
            ("metadata.goog", "1.1.1.1"),
            ("fd00:ec2::254", "fd00:ec2::254"),
            ("fe80::1", "fe80::1"),
            ("::ffff:169.254.169.254", "::ffff:169.254.169.254"),
            ("64:ff9b::169.254.169.254", "64:ff9b::169.254.169.254"),
            ("64:ff9b:1:cafe::1", "64:ff9b:1:cafe::1"),
            ("64:ff9b:1::169.254.169.254", "64:ff9b:1::169.254.169.254"),
            ("100::1", "100::1"),
            ("2002:a9fe:a9fe::1", "2002:a9fe:a9fe::1"),
            ("0.0.0.0", "0.0.0.0"),
            ("::", "::"),
            ("224.0.0.1", "224.0.0.1"),
            ("255.255.255.255", "255.255.255.255"),
        ];
        for (host, ip) in blocked {
            assert!(!policy.evaluate_address(host, 80, ip).allowed, "{host} {ip}");
        }
        assert_eq!(parse_ip_literal("2852039166"), Some(v4("169.254.169.254")));
        assert_eq!(parse_ip_literal("0xa9fea9fe"), Some(v4("169.254.169.254")));
        assert_eq!(parse_ip_literal("0177.0.0.1"), Some(v4("127.0.0.1")));
        assert_eq!(parse_ip_literal("127.1"), Some(v4("127.0.0.1")));
        assert_eq!(parse_ip_literal("[::1]"), Some(v6("::1")));
        assert_eq!(parse_ip_literal("fe80::1%eth0"), Some(v6("fe80::1")));
        assert_eq!(parse_ip_literal("example.com"), None);
        assert_eq!(parse_ip_literal("abc"), None);
        assert_eq!(parse_ip_literal("1..2"), None);
        assert_eq!(parse_ip_literal("256.1.1.1.1"), None);
    }

    #[test]
    fn classes_and_their_refusal_texts() {
        let policy = Policy::new(PolicyOptions { allow_private_lan: Some(false), reserved_local_ports: reserved(&[4096]), ..Default::default() });
        let reason = |host: &str, port: u16, ip: &str| policy.evaluate_address(host, port, ip).reason;
        assert_eq!(reason("", 80, "1.1.1.1"), Some("Target blocked by egress policy: metadata target."));
        assert_eq!(reason("instance-data", 80, "1.1.1.1"), Some("Target blocked by egress policy: metadata target."));
        assert_eq!(reason("x.metadata.google.internal.", 80, "1.1.1.1"), Some("Target blocked by egress policy: metadata target."));
        assert_eq!(reason("a.example", 80, "169.254.1.1"), Some("Target blocked by egress policy: reserved target address."));
        assert_eq!(reason("a.example", 80, "not-an-ip"), Some("Target blocked by egress policy: reserved target address."));
        assert_eq!(reason("a.localhost", 80, "10.0.0.1"), Some("Target blocked by egress policy: .localhost must resolve to loopback."));
        assert_eq!(reason("localhost", 4096, "127.0.0.1"), Some("Target blocked by egress policy: protected local port."));
        assert_eq!(reason("a.example", 6443, "10.1.2.3"), Some("Target blocked by egress policy: protected private port."));
        assert_eq!(reason("a.example", 80, "127.0.0.1"), Some("Target blocked by egress policy: loopback target is not authorized."));
        assert_eq!(
            reason("a.example", 80, "172.16.0.1"),
            Some("Target blocked by egress policy: private network target is not authorized.")
        );
        assert_eq!(policy.evaluate_address("a.example", 80, "100.64.0.1").class, AddressClass::Private);
        assert_eq!(policy.evaluate_address("a.example", 80, "fc00::1").class, AddressClass::Private);
        assert_eq!(policy.evaluate_address("a.example", 80, "::ffff:10.0.0.1").class, AddressClass::Private);
        assert_eq!(policy.evaluate_address("a.example", 443, "2606:4700::1111"), Decision::allow(AddressClass::Public));
        assert_eq!(policy.evaluate_address("a.example", 22, "8.8.8.8"), Decision::allow(AddressClass::Public));
        assert_eq!(classify_ip("fec0::1"), AddressClass::Metadata);
        assert_eq!(classify_ip("ff02::1"), AddressClass::Reserved);
        assert_eq!(classify_ip("::ffff:0:7f00:1"), AddressClass::Loopback);
        assert_eq!(classify_ip("2002:7f00:1::1"), AddressClass::Loopback);
        assert_eq!(classify_ip("01.2.3.4"), AddressClass::Reserved);
    }

    #[test]
    fn distinguishes_public_loopback_localhost_and_granted_private() {
        let policy = Policy::new(PolicyOptions { reserved_local_ports: reserved(&[4096]), allow_private_lan: Some(false), ..Default::default() });
        let allowed = |name: &str, port: u16, ip: &str| policy.evaluate_address(name, port, ip).allowed;
        assert!(allowed("example.com", 443, "93.184.216.34"));
        assert!(allowed("localhost", 5173, "::1"));
        assert!(allowed("app.localhost", 24678, "127.0.0.1"));
        assert!(allowed("app.localhost", 24678, "::ffff:127.0.0.1"));
        assert!(!allowed("localhost", 4096, "::1"));
        assert!(!allowed("localhost", 22, "127.0.0.1"));
        assert!(!allowed("127.0.0.1.evil.example", 3001, "127.0.0.1"));
        assert!(!allowed("preview.example", 5173, "127.0.0.1"));
        assert!(!allowed("dev.internal", 5173, "192.168.1.50"));
        policy.grant("dev.internal", 5173, &[24678]).unwrap();
        assert!(allowed("dev.internal", 5173, "192.168.1.50"));
        assert!(allowed("dev.internal", 24678, "192.168.1.50"));
        assert!(!allowed("dev.internal", 9999, "192.168.1.50"));
        assert_eq!(
            policy.grant("169.254.169.254", 80, &[]),
            Err(EgressError::Denied("Cannot grant reserved address: 169.254.169.254".into()))
        );
        assert_eq!(
            policy.grant("localhost", 4096, &[]),
            Err(EgressError::Denied("Cannot grant protected management port 4096.".into()))
        );
        assert_eq!(policy.grant("dev.internal", 22, &[]), Err(EgressError::Denied("Cannot grant protected management port 22.".into())));
        assert_eq!(
            policy.grant("metadata.goog", 80, &[]),
            Err(EgressError::Denied("Cannot grant reserved metadata host: metadata.goog".into()))
        );
        assert_eq!(policy.grant(" ", 80, &[]), Err(EgressError::Denied("Cannot grant reserved metadata host:  ".into())));
        assert_eq!(policy.grant("a.example", 80, &[0]), Err(EgressError::Denied("Invalid port in grant: 0".into())));
        assert_eq!(policy.grant("a.example", 65_536, &[]), Err(EgressError::Denied("Invalid port in grant: 65536".into())));
    }

    #[test]
    fn localhost_resolves_only_to_direct_loopback_whatever_the_grants() {
        let policy = Policy::new(PolicyOptions { allow_private_lan: Some(true), ..Default::default() });
        policy.grant("evil.localhost", 3001, &[]).unwrap();
        for ip in ["93.184.216.34", "192.168.1.50", "10.0.0.5", "64:ff9b::127.0.0.1", "2002:7f00:1::1"] {
            assert!(!policy.evaluate_address("evil.localhost", 3001, ip).allowed, "{ip}");
        }
        assert!(policy.evaluate_address("evil.localhost", 3001, "127.0.0.1").allowed);
        assert!(policy.evaluate_address("evil.localhost", 3001, "::1").allowed);
    }

    #[test]
    fn the_private_lan_env_reads_like_upstream() {
        for on in ["1", "true", " YES ", "True"] {
            assert!(read_allow_private_lan_env(Some(on)), "{on}");
        }
        for off in ["", "0", "on", "y", "false"] {
            assert!(!read_allow_private_lan_env(Some(off)), "{off}");
        }
        assert!(!read_allow_private_lan_env(None));
    }

    #[test]
    fn parses_hosts_file_loopback_entries_strictly() {
        let parsed = parse_hosts_loopback_entries(
            &[
                "\u{feff}# local dev hosts",
                "127.0.0.1\tapp.dev.example  ASSETS.DEV.EXAMPLE. # inline comment",
                "::1 v6.dev.example",
                "::ffff:127.0.0.1 mapped.dev.example",
                "127.0.0.1 conflicted.example",
                "93.184.216.34 conflicted.example",
                "127.0.0.1 metadata.google.internal",
                "192.168.1.50 lan.dev.example",
                "64:ff9b::127.0.0.1 nat64.example",
                "2002:7f00:1::1 sixtofour.example",
                "2130706433 decimal.example",
                "0x7f000001 hex.example",
                "127.1 shorthand.example",
                "::1%lo zoned.example",
            ]
            .join("\r\n"),
        );
        for yes in ["app.dev.example", "assets.dev.example", "v6.dev.example", "mapped.dev.example"] {
            assert!(parsed.contains(yes), "{yes}");
        }
        for no in [
            "conflicted.example",
            "metadata.google.internal",
            "lan.dev.example",
            "nat64.example",
            "sixtofour.example",
            "decimal.example",
            "hex.example",
            "shorthand.example",
            "zoned.example",
        ] {
            assert!(!parsed.contains(no), "{no}");
        }
    }

    fn hosts_file(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts");
        std::fs::write(&path, content).unwrap();
        (dir, path)
    }

    #[tokio::test]
    async fn hosts_file_loopback_aliases_work_on_first_use_but_not_dns_aliases_or_reserved_ports() {
        let (_dir, path) = hosts_file(
            "127.0.0.1 app.dev.example assets.dev.example\n::1 v6.dev.example\n127.0.0.1 conflicted.example\n93.184.216.34 conflicted.example\n",
        );
        let policy = Policy::new(PolicyOptions {
            reserved_local_ports: reserved(&[4096]),
            hosts_file_path: Some(path),
            allow_private_lan: Some(false),
            resolve: Some(resolver(|host| if host == "v6.dev.example" { vec![v6("::1")] } else { vec![v4("127.0.0.1")] })),
            ..Default::default()
        });
        assert_eq!(policy.resolve_target("assets.dev.example", 3001, None).await, Ok(vec![v4("127.0.0.1")]));
        assert_eq!(policy.resolve_target("assets.dev.example", 24678, None).await, Ok(vec![v4("127.0.0.1")]));
        assert_eq!(policy.resolve_target("v6.dev.example", 3001, None).await, Ok(vec![v6("::1")]));
        assert_eq!(
            policy.resolve_target("assets.dev.example", 22, None).await,
            Err(denied("Target blocked by egress policy: protected local port."))
        );
        assert!(policy.resolve_target("assets.dev.example", 4096, None).await.unwrap_err().is_denied());
        assert_eq!(
            policy.resolve_target("conflicted.example", 3001, None).await,
            Err(denied("Target blocked by egress policy: loopback target is not authorized."))
        );
        assert!(policy.resolve_target("127.0.0.1.evil.example", 3001, None).await.unwrap_err().is_denied());
    }

    #[tokio::test]
    async fn rejects_mixed_classes_and_sticky_class_changes() {
        let (_dir, path) = hosts_file("");
        let mixed = Policy::new(PolicyOptions {
            hosts_file_path: Some(path.clone()),
            allow_private_lan: Some(false),
            resolve: Some(resolver(|_| vec![v4("93.184.216.34"), v6("::1")])),
            ..Default::default()
        });
        mixed.grant("preview.example", 5173, &[]).unwrap();
        assert_eq!(
            mixed.resolve_target("preview.example", 5173, None).await,
            Err(denied("Target blocked by egress policy: mixed address classes."))
        );

        let phase = Arc::new(Mutex::new("public"));
        let shared = PinStore::new();
        let phased = phase.clone();
        let a = Policy::new(PolicyOptions {
            pin_store: Some(shared.clone()),
            hosts_file_path: Some(path.clone()),
            allow_private_lan: Some(false),
            resolve: Some(resolver(move |_| match *phased.lock() {
                "public" => vec![v4("93.184.216.34")],
                "private" => vec![v4("192.168.1.50")],
                _ => vec![v4("127.0.0.1")],
            })),
            ..Default::default()
        });
        let b = Policy::new(PolicyOptions {
            pin_store: Some(shared.clone()),
            hosts_file_path: Some(path.clone()),
            allow_private_lan: Some(false),
            resolve: Some(resolver(|_| vec![v4("127.0.0.1")])),
            ..Default::default()
        });
        let changed = Err(denied("Target blocked by egress policy: DNS address class changed."));
        // Public first; a later hosts-file entry for the name is read, yet the public pin still blocks loopback.
        a.resolve_target("edited-live.example", 3001, None).await.unwrap();
        std::fs::write(&path, "127.0.0.1 edited-live.example\n").unwrap();
        *phase.lock() = "loopback";
        assert_eq!(a.resolve_target("edited-live.example", 3001, None).await, changed);
        assert_eq!(b.resolve_target("edited-live.example", 3001, None).await, changed);
        // A granted name moving from public to private, or from loopback to public, is blocked too.
        *phase.lock() = "public";
        a.grant("rebind.evil.example", 3001, &[]).unwrap();
        a.resolve_target("rebind.evil.example", 3001, None).await.unwrap();
        *phase.lock() = "private";
        assert_eq!(a.resolve_target("rebind.evil.example", 3001, None).await, changed);
        *phase.lock() = "loopback";
        a.grant("local-first.example", 3001, &[]).unwrap();
        a.resolve_target("local-first.example", 3001, None).await.unwrap();
        *phase.lock() = "public";
        assert_eq!(a.resolve_target("local-first.example", 3001, None).await, changed);
    }

    #[tokio::test]
    async fn class_continuity_and_local_access_at_public_pin_capacity() {
        let (_dir, path) = hosts_file("127.0.0.1 app.dev.example assets.dev.example\n");
        let flip = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flipped = flip.clone();
        let pins = PinStore::with_capacity(2, 4);
        let policy = Policy::new(PolicyOptions {
            pin_store: Some(pins),
            hosts_file_path: Some(path),
            allow_private_lan: Some(false),
            resolve: Some(resolver(move |host| {
                let local = host == "app.dev.example" || host == "assets.dev.example";
                if local && !flipped.load(std::sync::atomic::Ordering::SeqCst) { vec![v4("127.0.0.1")] } else { vec![v4("93.184.216.34")] }
            })),
            ..Default::default()
        });
        policy.resolve_target("a.example", 443, None).await.unwrap();
        policy.resolve_target("b.example", 443, None).await.unwrap();
        assert_eq!(
            policy.resolve_target("c.example", 443, None).await,
            Err(denied("Target blocked by egress policy: DNS pin capacity exceeded."))
        );
        assert_eq!(policy.resolve_target("a.example", 443, None).await, Ok(vec![v4("93.184.216.34")]));
        policy.grant("app.dev.example", 80, &[]).unwrap();
        assert_eq!(policy.resolve_target("app.dev.example", 80, None).await, Ok(vec![v4("127.0.0.1")]));
        assert_eq!(policy.resolve_target("assets.dev.example", 3001, None).await, Ok(vec![v4("127.0.0.1")]));
        flip.store(true, std::sync::atomic::Ordering::SeqCst);
        let changed = Err(denied("Target blocked by egress policy: DNS address class changed."));
        assert_eq!(policy.resolve_target("app.dev.example", 80, None).await, changed);
        assert_eq!(policy.resolve_target("assets.dev.example", 3001, None).await, changed);
    }

    #[tokio::test]
    async fn local_pins_fail_closed_when_full() {
        let pins = PinStore::with_capacity(4, 1);
        let policy = Policy::new(PolicyOptions {
            pin_store: Some(pins.clone()),
            allow_private_lan: Some(true),
            resolve: Some(resolver(|_| vec![v4("10.0.0.7")])),
            ..Default::default()
        });
        policy.resolve_target("one.lan", 8080, None).await.unwrap();
        assert_eq!(pins.get("one.lan"), Some(AddressClass::Private));
        assert_eq!(
            policy.resolve_target("two.lan", 8080, None).await,
            Err(denied("Target blocked by egress policy: local DNS pin capacity exceeded."))
        );
        // Literals and `*.localhost` are never pinned.
        policy.resolve_target("10.0.0.8", 8080, None).await.unwrap();
        assert_eq!(pins.get("10.0.0.8"), None);
    }

    #[tokio::test]
    async fn a_cancelled_resolve_commits_no_pin() {
        let cancel = CancellationToken::new();
        let pins = PinStore::new();
        let canceller = cancel.clone();
        let policy = Policy::new(PolicyOptions {
            pin_store: Some(pins.clone()),
            resolve: Some(resolver(move |_| {
                canceller.cancel();
                vec![v4("93.184.216.34")]
            })),
            ..Default::default()
        });
        assert_eq!(
            policy.resolve_target("aborted.example", 443, Some(&cancel)).await,
            Err(EgressError::Failed("Browser tunnel connection was cancelled.".into()))
        );
        assert_eq!(pins.get("aborted.example"), None);
    }

    #[tokio::test]
    async fn resolve_failures_are_plain_errors() {
        let policy = Policy::new(PolicyOptions { resolve: Some(resolver(|_| vec![])), ..Default::default() });
        assert_eq!(
            policy.resolve_target("Nothing.Example.", 80, None).await,
            Err(EgressError::Failed("Could not resolve target host: nothing.example".into()))
        );
        assert_eq!(policy.resolve_target("  ", 80, None).await, Err(denied("Target blocked by egress policy: empty target host.")));
        assert_eq!(policy.resolve_target("metadata", 80, None).await, Err(denied("Target blocked by egress policy: metadata target.")));
    }

    #[test]
    fn oversized_or_special_hosts_files_count_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big");
        let mut content = "127.0.0.1 big.example\n".to_string();
        content.push_str(&"#".repeat(MAX_HOSTS_FILE_BYTES as usize));
        std::fs::write(&big, content).unwrap();
        assert!(read_hosts_file(&big).is_empty());
        assert!(read_hosts_file(dir.path()).is_empty());
        assert!(read_hosts_file(&dir.path().join("missing")).is_empty());
        let ok = dir.path().join("ok");
        std::fs::write(&ok, "127.0.0.1 ok.example\n").unwrap();
        assert!(read_hosts_file(&ok).contains("ok.example"));
    }

    #[test]
    fn attempts_alternate_families_from_the_first_answer() {
        let order = attempt_order(&[v6("::1"), v6("::1"), v6("::2"), v4("127.0.0.1"), v4("127.0.0.2")]);
        let ips: Vec<String> = order.iter().map(|ip| ip.to_string()).collect();
        assert_eq!(ips, ["::1", "127.0.0.1", "::2", "127.0.0.2"]);
    }

    /// `egress-connect.test.ts`: the second checked address is used when the first refuses, without a second lookup.
    #[tokio::test]
    async fn falls_back_to_the_reachable_checked_address_without_a_second_lookup() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let lookups = Arc::new(Mutex::new(Vec::new()));
        let seen = lookups.clone();
        let policy = Policy::new(PolicyOptions {
            resolve: Some(resolver(move |host| {
                seen.lock().push(host.to_string());
                vec![v6("::1"), v4("127.0.0.1")]
            })),
            ..Default::default()
        });
        policy.grant("preview.example.invalid", i64::from(port), &[]).unwrap();
        let socket = resolve_and_connect("preview.example.invalid", port, &policy, &CancellationToken::new(), Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(socket.peer_addr().unwrap().ip().to_string(), "127.0.0.1");
        assert_eq!(*lookups.lock(), ["preview.example.invalid"]);
    }

    #[tokio::test]
    async fn refusals_never_connect_and_refused_ports_read_like_node() {
        let policy = Policy::new(PolicyOptions { reserved_local_ports: reserved(&[4096]), allow_private_lan: Some(false), ..Default::default() });
        let cancel = CancellationToken::new();
        let refused = |host: &'static str, port: u16| {
            let (policy, cancel) = (policy.clone(), cancel.clone());
            async move { resolve_and_connect(host, port, &policy, &cancel, Duration::from_secs(10)).await.unwrap_err() }
        };
        assert_eq!(refused("169.254.169.254", 80).await, denied("Target blocked by egress policy: reserved target address."));
        assert_eq!(refused("10.0.0.1", 80).await, denied("Target blocked by egress policy: private network target is not authorized."));
        assert_eq!(refused("127.0.0.1", 4096).await, denied("Target blocked by egress policy: protected local port."));
        assert_eq!(refused("0.0.0.0", 80).await, denied("Target blocked by egress policy: reserved target address."));
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let cancel2 = CancellationToken::new();
        assert_eq!(
            resolve_and_connect("127.0.0.1", port, &policy, &cancel2, Duration::from_secs(10)).await.unwrap_err(),
            EgressError::Failed(format!("connect ECONNREFUSED 127.0.0.1:{port}"))
        );
        cancel2.cancel();
        assert_eq!(
            resolve_and_connect("127.0.0.1", port, &policy, &cancel2, Duration::from_secs(10)).await.unwrap_err(),
            EgressError::Failed("Browser tunnel connection was cancelled.".into())
        );
    }
}
