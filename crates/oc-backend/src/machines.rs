//! Machines over the API (2.4.5 `handlers/machine.ts`), behind the `machines` flag in the server's base
//! configuration: the link's WebSocket endpoint, and the machine routes.

use std::sync::Arc;

use async_trait::async_trait;
use oc_machine::driver::Connection;
use oc_machine::join::InviteReach;
use oc_machine::machines::Error;
use oc_machine::frames::{Carrier, Closed};
use oc_server::backend::MachineLinkAttachment;
use oc_server::ApiError;
use tokio::sync::{Mutex, Semaphore, mpsc};

use crate::engine::Engine;

/// Handshakes in progress across the server: what strangers can hold open at once, each for at most ten seconds.
pub const MAX_HANDSHAKES: usize = 32;
static HANDSHAKES: Semaphore = Semaphore::const_new(MAX_HANDSHAKES);

/// What `machine.*` answers while the flag is off.
pub const DISABLED: &str = "Machines are disabled; enable experimental.machines";

/// The server's socket as the link's carrier: `send` returns once the socket task took the message.
struct SocketCarrier {
    inbound: Mutex<mpsc::Receiver<Vec<u8>>>,
    outbound: mpsc::Sender<Vec<u8>>,
}

#[async_trait]
impl Carrier for SocketCarrier {
    async fn send(&self, message: Vec<u8>) {
        let _ = self.outbound.send(message).await;
    }

    async fn receive(&self) -> Result<Vec<u8>, Closed> {
        self.inbound.lock().await.recv().await.ok_or(Closed)
    }

    fn describe(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "type": "websocket" }))
    }
}

impl Engine {
    /// `machinesEnabled`: the `machines` flag in the server's base configuration (the global config directory).
    pub async fn machines_on(&self) -> bool {
        let directory = self.app.global.config.display().to_string();
        match self.locations.get(&directory).await {
            Ok(loc) => oc_config::flag::enabled(&loc.location.entries, "machines"),
            Err(_) => false,
        }
    }

    /// `requireEnabled`: 403 while the flag is off.
    pub async fn require_machines(&self) -> Result<Arc<oc_machine::Machines>, ApiError> {
        if self.machines_on().await { Ok(self.app.machines()) } else { Err(ApiError::forbidden(DISABLED)) }
    }

    /// `MachineLink.serve`: a place is taken before the upgrade and held until the handshake has ended; with none free
    /// the request is answered 503. The link then serves the machine the handshake proved until it is lost, replaced
    /// or removed, and the socket closes.
    pub async fn machine_link(&self) -> Result<MachineLinkAttachment, ApiError> {
        if !self.machines_on().await {
            return Err(ApiError::Empty(axum::http::StatusCode::NOT_FOUND));
        }
        let Ok(permit) = HANDSHAKES.try_acquire() else { return Err(ApiError::Empty(axum::http::StatusCode::SERVICE_UNAVAILABLE)) };
        let (inbound_tx, inbound_rx) = mpsc::channel(1);
        let (outbound_tx, outbound_rx) = mpsc::channel(1);
        let carrier: Arc<dyn Carrier> = Arc::new(SocketCarrier { inbound: Mutex::new(inbound_rx), outbound: outbound_tx });
        let machines = self.app.machines();
        tokio::spawn(async move {
            let identity = machines.identity().clone();
            let served = oc_machine::link::serve(carrier, &identity, machines.as_ref(), &Default::default()).await;
            drop(permit);
            let Ok(served) = served else { return };
            let ended = served.outbox.ended();
            let (machine, connection): (String, Connection) = Connection::from_served(served);
            let _ = machines.connect(&machine, connection).await;
            ended.cancel();
        });
        Ok(MachineLinkAttachment { inbound: inbound_tx, outbound: outbound_rx })
    }
}

/// `MachineNotFoundError`.
pub fn machine_not_found(machine: &str, message: impl Into<String>) -> ApiError {
    ApiError::typed(oc_server::generated::MachineNotFoundErrorEncoded { tag: Default::default(), machine: machine.into(), message: message.into() })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Engine {
    /// `machine.list`.
    pub async fn machine_list(&self) -> Result<Vec<serde_json::Value>, ApiError> {
        Ok(self.require_machines().await?.list())
    }

    /// `machine.add`: makes the machine known (an existing one is fine) and prints its join string, URL reach only.
    pub async fn machine_add(&self, name: &str, reach: &[String], replace: Option<bool>) -> Result<serde_json::Value, ApiError> {
        let machines = self.require_machines().await?;
        if !oc_machine::wire::is_name(name) {
            return Err(ApiError::invalid_request(Error::InvalidName(name.into()).to_string()).with_kind("invalid_name").with_field("name"));
        }
        let reach: Vec<InviteReach> = reach.iter().cloned().map(InviteReach::Url).collect();
        let expires = now_ms() + oc_machine::machines::INVITE_TTL;
        let length = oc_machine::join::encoded_length(&reach, expires);
        if length > oc_machine::join::MAX_LENGTH {
            return Err(ApiError::invalid_request(Error::JoinTooLong(length).to_string()).with_kind("join_too_long").with_field("reach"));
        }
        let id = match machines.add(name).await {
            Ok(id) | Err(Error::AlreadyExists(id)) => id,
            Err(Error::InvalidName(_)) => {
                return Err(ApiError::invalid_request(Error::InvalidName(name.into()).to_string()).with_kind("invalid_name").with_field("name"));
            }
            Err(e) => return Err(ApiError::defect(e.to_string())),
        };
        let join = match machines.invite(&id, &reach, replace == Some(true)).await {
            Ok(join) => join,
            Err(e @ Error::AlreadyPaired(_)) => return Err(ApiError::conflict(e.to_string(), Some(id))),
            Err(e @ Error::JoinTooLong(_)) => return Err(ApiError::invalid_request(e.to_string()).with_kind("join_too_long").with_field("reach")),
            Err(e @ Error::NotFound(_)) => return Err(machine_not_found(&id, e.to_string())),
            Err(e) => return Err(ApiError::defect(e.to_string())),
        };
        let decoded = oc_machine::join::decode(&join).ok_or_else(|| ApiError::defect("Server produced an unreadable join string"))?;
        Ok(serde_json::json!({
            "name": id,
            "join": join,
            "expires": decoded.expires,
            "reach": decoded.reach.iter().map(InviteReach::to_json).collect::<Vec<_>>(),
        }))
    }

    /// `machine.remove`: forgets the machine and closes its links.
    pub async fn machine_remove(&self, name: &str) -> Result<(), ApiError> {
        let machines = self.require_machines().await?;
        if !machines.remove(name).await {
            return Err(machine_not_found(name, format!("No machine named {}.", serde_json::to_string(name).unwrap_or_default())));
        }
        Ok(())
    }

    /// `machine.update`: asks the machine's worker to update itself, and answers its first reply.
    pub async fn machine_update(&self, name: &str, version: Option<&str>, mode: Option<&str>) -> Result<serde_json::Value, ApiError> {
        use oc_machine::driver::{MachineError, Offline, UpdateError};
        use oc_machine::machines::UpdateOutcome;
        let machines = self.require_machines().await?;
        let result = match machines.update(name, version, mode).await {
            Ok(result) => result,
            Err(UpdateOutcome::NotFound(id)) => return Err(machine_not_found(&id, Error::NotFound(id.clone()).to_string())),
            Err(UpdateOutcome::Update(error)) => {
                return Err(match error {
                    e @ UpdateError::InvalidVersion(_) => ApiError::invalid_request(e.to_string()).with_kind("invalid_version").with_field("version"),
                    UpdateError::Machine(MachineError::NotSent { offline: Offline::Refused(reason), .. }) => {
                        ApiError::service_unavailable(format!("{name} is offline: {}", reason.describe()), Some(name.into()))
                    }
                    UpdateError::Machine(MachineError::NotSent { .. }) => ApiError::service_unavailable(
                        format!("{name} is offline; its worker updates once it reconnects and is asked again."),
                        Some(name.into()),
                    ),
                    UpdateError::Machine(_) => {
                        ApiError::service_unavailable(format!("Lost connection to {name}; the update may or may not have started."), Some(name.into()))
                    }
                    e @ UpdateError::Timeout { .. } => ApiError::service_unavailable(e.to_string(), Some(name.into())),
                    e @ UpdateError::Failed { .. } => ApiError::conflict(e.to_string(), Some(name.into())),
                });
            }
        };
        let mut data = serde_json::json!({ "machine": name, "version": result.version, "state": result.state });
        if let Some(n) = result.running_processes {
            data["runningProcesses"] = n.into();
        }
        if let Some(n) = result.active_forwards {
            data["activeForwards"] = n.into();
        }
        Ok(data)
    }
}

/// `MACHINE_FILE_READ_PATH`.
pub const FILE_READ_PATH: &str = "/api/experimental/machine/file/read";
/// How often a file read lost with its machine's link is asked again, and for how long, before its response ends.
const RESUME_EVERY: std::time::Duration = std::time::Duration::from_millis(500);
const RESUME_FOR: std::time::Duration = std::time::Duration::from_secs(15);

fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn invalid_path(message: impl Into<String>) -> ApiError {
    ApiError::invalid_request(message).with_field("path")
}

/// A machine that cannot be reached, with the reason its worker was refused when there is one.
fn offline(machine: &str, cause: Option<&oc_machine::MachineError>) -> ApiError {
    use oc_machine::driver::Offline;
    let message = match cause {
        Some(oc_machine::MachineError::NotSent { offline: Offline::Refused(reason), .. }) => {
            format!("machine {machine} is offline: {}", reason.describe())
        }
        _ => format!("machine {machine} is offline"),
    };
    ApiError::service_unavailable(message, Some(machine.into()))
}

/// A workspace whose provider could not wake it: this server registers no workspace provider.
fn unavailable(workspace: &str) -> ApiError {
    ApiError::service_unavailable(format!("workspace {workspace} is unavailable"), Some(workspace.into()))
}

/// A machine path's machine and its absolute path there, by that machine's own rules.
struct Located {
    machine: String,
    driver: Arc<oc_machine::Machine>,
    rules: oc_machine::path::Rules,
    absolute: String,
}

/// `fileErrors`: a file call's failure as the routes answer it.
fn file_error(error: oc_machine::driver::FileError, machine: &str, text: &str, kind: &str) -> ApiError {
    use oc_machine::driver::FileError;
    match error {
        FileError::NotFound { .. } | FileError::WrongKind { .. } => {
            ApiError::file_not_found_message(text, format!("{kind} not found: {text}"))
        }
        FileError::Failed { transient: true, cause, .. } => offline(machine, cause.as_ref()),
        FileError::Failed { cause: Some(cause @ oc_machine::MachineError::NotSent { .. }), .. } => offline(machine, Some(&cause)),
        FileError::Failed { message, .. } => {
            // The machine answered and refused, such as a file it may not open or a listing too large to send.
            let full = format!("{machine} could not serve {text}: {message}");
            let lower = message.to_lowercase();
            if ["eacces", "eperm", "permission denied", "access is denied"].iter().any(|m| lower.contains(m)) {
                ApiError::forbidden(full)
            } else {
                ApiError::conflict(full, Some(text.into()))
            }
        }
    }
}

impl Engine {
    /// `parse`: a machine or workspace path's environment and the path as written there, before anything is asked.
    async fn machine_path(&self, text: &str) -> Result<(String, String), ApiError> {
        self.require_machines().await?;
        match oc_machine::path::parse(text) {
            Some(parsed)
                if (oc_machine::path::is_workspace_id(&parsed.environment) || oc_machine::wire::is_name(&parsed.environment))
                    && !text.contains('\0') =>
            {
                Ok((parsed.environment, parsed.path))
            }
            _ => Err(invalid_path(format!("Not a machine path: {}. Write <machine>:/… or <machine>:~/…", quoted(text)))),
        }
    }

    /// A workspace path: a workspace this server does not know is not found; one it knows has no provider here to
    /// wake it, so it is unavailable once the path is absolute.
    fn workspace_path(&self, workspace: &str, written: &str) -> ApiError {
        use rusqlite::OptionalExtension;
        let exists = self
            .app
            .db
            .with(|c| c.query_row("SELECT 1 FROM workspace WHERE id = ?", [workspace], |_| Ok(())).optional())
            .ok()
            .flatten()
            .is_some();
        if !exists {
            return machine_not_found(workspace, format!("No workspace named {}.", quoted(workspace)));
        }
        if written == "~" || written.starts_with("~/") || written.starts_with('/') {
            return unavailable(workspace);
        }
        invalid_path(oc_machine::path::Typed::NotAbsolute { machine: workspace.into(), windows: false }.to_string())
    }

    /// `locate`: a paired, connected machine, with `~` resolved to its home, and its path absolute by its own rules.
    async fn locate(&self, text: &str) -> Result<Located, ApiError> {
        let (machine, written) = self.machine_path(text).await?;
        if oc_machine::path::is_workspace_id(&machine) {
            return Err(self.workspace_path(&machine, &written));
        }
        let machines = self.app.machines();
        let driver = machines.ready(&machine).map_err(|error| match error {
            Error::Machine(cause) => offline(&machine, Some(&cause)),
            other => machine_not_found(&machine, other.to_string()),
        })?;
        let rules = oc_machine::path::Rules { windows: driver.rules().windows };
        let windows = rules.windows;
        let home = written == "~" || written.starts_with("~/") || (windows && written.starts_with("~\\"));
        let rooted = if home {
            let home = driver.home().map_err(|_| offline(&machine, None))?;
            rules.join(&home, &written[1..])
        } else {
            written
        };
        // A UNC share or a device path is refused before the machine is asked: reaching for a share signs the machine
        // in to that server, which a path in a markdown image could name.
        if windows && rooted.len() >= 2 && rooted.as_bytes()[..2].iter().all(|b| *b == b'\\' || *b == b'/') {
            return Err(invalid_path(format!(
                "Windows network shares and device paths are not read on machines: {}. Write {machine}:C:\\… or {machine}:~/…",
                quoted(text)
            )));
        }
        // On Windows only a drive with its root (`C:\`) is absolute.
        let absolute = if windows { rules.root(&rooted).len() > 2 } else { rules.is_absolute(&rooted) };
        if !absolute {
            return Err(invalid_path(oc_machine::path::Typed::NotAbsolute { machine, windows }.to_string()));
        }
        Ok(Located { machine, driver, rules, absolute: rules.normalize(&rooted) })
    }

    /// `machine.file.ticket`: the path is checked here; the server signs the ticket when it has a password.
    pub async fn machine_file_ticket(&self, text: &str) -> Result<String, ApiError> {
        self.machine_path(text).await?;
        let query: String = form_urlencoded::Serializer::new(String::new()).append_pair("path", text).finish();
        Ok(format!("{FILE_READ_PATH}?{query}"))
    }

    /// `machine.file.read`: a one-byte read follows symlinks, checks the kind, size and mtime, and opens the file, so a
    /// file the machine may not open is refused before any header is sent. The bytes are then read ahead in ranges; a
    /// read lost with the link is asked again for a while, and a file that changed ends the response short.
    pub async fn machine_file_read(&self, text: &str) -> Result<oc_server::FsFile, ApiError> {
        let file = self.locate(text).await?;
        let (info, _) = file.driver.read(&file.absolute, Some((0, 1))).await.map_err(|e| file_error(e, &file.machine, text, "File"))?;
        let name = file.rules.basename(&file.absolute);
        let mime = oc_tools::mime::lookup(std::path::Path::new(&name));
        let (driver, absolute, shown) = (file.driver.clone(), file.absolute.clone(), text.to_string());
        let read = move |offset: u64, length: u64| {
            let (driver, absolute, shown, info) = (driver.clone(), absolute.clone(), shown.clone(), info.clone());
            let stream = oc_machine::files::read_ahead(offset, length, None, move |offset, length| {
                let (driver, absolute, shown, info) = (driver.clone(), absolute.clone(), shown.clone(), info.clone());
                async move {
                    let deadline = tokio::time::Instant::now() + RESUME_FOR;
                    let (now, bytes) = loop {
                        match driver.read(&absolute, Some((offset, length))).await {
                            Ok(read) => break read,
                            Err(e) if e.is_transient() && tokio::time::Instant::now() + RESUME_EVERY <= deadline => {
                                tokio::time::sleep(RESUME_EVERY).await;
                            }
                            Err(e) => return Err(std::io::Error::other(e.to_string())),
                        }
                    };
                    if now.size != info.size || now.mtime_ms != info.mtime_ms {
                        return Err(std::io::Error::other(format!("{shown} changed while it was read")));
                    }
                    Ok(bytes)
                }
            });
            futures::StreamExt::boxed(futures::StreamExt::map(stream, |item| item.map(bytes::Bytes::from)))
        };
        Ok(oc_server::FsFile {
            size: info.size,
            mtime_ms: (info.mtime_ms > 0.0).then(|| info.mtime_ms.trunc() as i64),
            mime,
            source: oc_server::FsSource::Ranged(oc_server::backend::RangeReader { name, read: Arc::new(read) }),
        })
    }

    /// `machine.file.list`: files and directories, directories first. A symlink shows as what it points to, found
    /// with a zero-byte read; a dangling link, or one whose target the machine refuses, is left out.
    pub async fn machine_file_list(&self, text: &str) -> Result<Vec<serde_json::Value>, ApiError> {
        use futures::StreamExt;
        use oc_machine::driver::FileError;
        use oc_machine::wire::FileType;
        let file = self.locate(text).await?;
        let entries = file.driver.list(&file.absolute).await.map_err(|e| file_error(e, &file.machine, text, "Directory"))?;
        let (driver, rules, absolute) = (&file.driver, file.rules, &file.absolute);
        let kinds: Vec<Result<Option<(String, FileType)>, FileError>> = futures::stream::iter(entries)
            .map(|entry| async move {
                if entry.kind != FileType::Symlink {
                    return Ok(Some((entry.name, entry.kind)));
                }
                match driver.read(&rules.join(absolute, &entry.name), Some((0, 0))).await {
                    Ok((info, _)) => Ok(Some((entry.name, info.kind))),
                    Err(FileError::WrongKind { actual, .. }) => Ok(Some((entry.name, actual))),
                    Err(e @ FileError::Failed { transient: true, .. }) => Err(e),
                    Err(e @ FileError::Failed { cause: Some(oc_machine::MachineError::NotSent { .. }), .. }) => Err(e),
                    Err(_) => Ok(None),
                }
            })
            .buffered(8)
            .collect()
            .await;
        let mut items: Vec<(String, bool)> = Vec::new();
        for kind in kinds {
            match kind.map_err(|e| file_error(e, &file.machine, text, "Directory"))? {
                Some((name, FileType::File)) => items.push((name, false)),
                Some((name, FileType::Directory)) => items.push((name, true)),
                _ => {}
            }
        }
        let mut items: Vec<(String, bool)> = items
            .into_iter()
            .map(|(name, directory)| (oc_machine::path::resource(&file.machine, &rules.join(absolute, &name), rules), directory))
            .collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| oc_schema::collate::locale_compare(&a.0, &b.0)));
        Ok(items
            .into_iter()
            .map(|(path, directory)| serde_json::json!({ "path": path, "type": if directory { "directory" } else { "file" } }))
            .collect())
    }
}
