//! Machines (2.4.5 `core/src/machine/`, behind the `machines` flag): other computers this server works on through
//! a worker that dials in over a WebSocket. Only the HTTP/WebSocket parts are ported: the iroh transport, peer links
//! between two machines and worker pull mode are not.

pub mod driver;
pub mod files;
pub mod frames;
pub mod identity;
pub mod join;
pub mod link;
pub mod machines;
pub mod noise;
pub mod path;
pub mod wire;
#[cfg(feature = "worker")]
pub mod worker;

pub use driver::{Machine, MachineError};
pub use machines::Machines;
