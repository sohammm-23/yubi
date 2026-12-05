// TODO(skeleton): `run` is filled in by the venue worker.
#![allow(dead_code, unused_variables)]

//! Live tournament adapter. The only crate with async, and the only crate that
//! knows a wire format.

use mm_core::agent::Agent;
use mm_core::domain::{Approved, Event};
use thiserror::Error;

/// Translates between wire frames and domain events/commands.
///
/// Wire types never leave a codec.
pub trait Codec {
    type Error: std::error::Error + Send + Sync + 'static;

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Event>) -> Result<(), Self::Error>;

    fn encode(&mut self, command: &Approved) -> Vec<u8>;

    fn resync(&mut self) -> Vec<Vec<u8>>;
}

/// Why the live loop stopped.
#[derive(Debug, Error)]
pub enum VenueError {
    #[error("websocket error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("codec error: {0}")]
    Codec(String),
    #[error("connection closed")]
    Closed,
}

/// Connect, decode frames, step the agent, and send approved commands.
pub async fn run<C: Codec>(url: &str, codec: C, agent: Agent) -> Result<(), VenueError> {
    todo!()
}
