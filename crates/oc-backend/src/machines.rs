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
