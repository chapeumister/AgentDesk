#![forbid(unsafe_code)]

//! An attended transport with separate relay and end-to-end authentication.
//! The host grants or denies diagnostic access after invitation verification.

mod endpoint;
mod invitation;
mod socket;

pub use endpoint::RelayEndpoint;
pub use invitation::Invitation;
pub use socket::{Channel, RelaySocket, validate_relay};

use proto::Frame;
use serde::{Deserialize, Serialize};

pub const DEFAULT_RELAY: &str = "ws://127.0.0.1:8787";

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Packet {
    Accepted,
    Denied,
    Tool { frame: Frame },
}
