//! JSON text-frame reference protocol.
//!
//! This is a documented stand-in for the tournament protocol, which is not
//! known yet. It maps 1:1 onto [`mm_core::domain::Event`] and
//! [`mm_core::domain::Command`], so a real protocol is a new [`Codec`]
//! implementation and nothing else changes.
//!
//! Every inbound frame carries `seq` (monotonic, starting anywhere) and
//! `ts_ns` (the venue clock, nanoseconds). [`JsonCodec`] requires `seq` to
//! advance by exactly one; anything else is a
//! [`CodecError::SequenceGap`] and the caller sends the [resync frames]. After
//! a resync the next frame starts a new sequence, so any starting `seq` is
//! accepted.
//!
//! # Protocol
//!
//! | Direction | `type` | Fields | Maps to |
//! | --- | --- | --- | --- |
//! | in | `book` | `seq`, `ts_ns`, `bid_px?`, `bid_qty?`, `ask_px?`, `ask_qty?` | `Event::Book` |
//! | in | `trade` | `seq`, `ts_ns`, `px`, `qty`, `aggressor` (`buy`/`sell`) | `Event::Trade` |
//! | in | `ack` | `seq`, `ts_ns`, `id` | `Event::Ack` |
//! | in | `fill` | `seq`, `ts_ns`, `id`, `side` (`buy`/`sell`), `px`, `qty` | `Event::Fill` |
//! | in | `cancel_ack` | `seq`, `ts_ns`, `id` | `Event::CancelAck` |
//! | in | `reject` | `seq`, `ts_ns`, `id`, `reason` | `Event::Reject` |
//! | out | `place` | `id`, `side`, `px`, `qty`, `post_only` | `Command::Place` |
//! | out | `cancel` | `id` | `Command::Cancel` |
//! | out (resync) | `cancel_all` | — | asks the venue to drop our orders |
//! | out (resync) | `snapshot_request` | — | asks for a fresh book snapshot |
//!
//! A book level is present when both its price and quantity are present and
//! the quantity is positive; a level with one field missing or a zero quantity
//! is malformed. `qty` on `trade` and `fill` must be positive (`Qty` is a
//! `NonZeroU32`). `reason` is one of `post_only_would_cross`,
//! `too_late_to_cancel`, `unknown_order`, or `other`; an unknown reason maps to
//! `Other`. Unknown extra fields are ignored so the reference codec tolerates
//! additive venue changes.
//!
//! [resync frames]: Codec::resync

use std::num::NonZeroU32;

use mm_core::domain::{
    Approved, BookView, Command, Event, Level, Nanos, OrderId, Px, Qty, RejectReason, Side,
    TapeTrade,
};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::Codec;

/// Why a JSON frame could not become a domain event.
#[derive(Debug, Error)]
pub enum CodecError {
    /// `seq` did not advance by exactly one. The reference codec stays in this
    /// state until [`Codec::resync`] is called.
    #[error("sequence gap: expected seq {expected}, got {got}")]
    SequenceGap { expected: u64, got: u64 },
    /// The JSON was valid but the values cannot be represented in the domain
    /// (for example a zero trade quantity).
    #[error("malformed frame: {0}")]
    Malformed(String),
    /// The frame was not valid JSON, or did not match the tagged schema.
    #[error("invalid frame: {0}")]
    Json(#[from] serde_json::Error),
}

/// The reference JSON codec.
///
/// State is only the last accepted `seq`; resync clears it so the next frame
/// starts a new sequence.
#[derive(Debug, Default, Clone)]
pub struct JsonCodec {
    last_seq: Option<u64>,
}

impl JsonCodec {
    /// A codec that will accept any first sequence number.
    pub fn new() -> Self {
        Self::default()
    }

    /// The last accepted sequence number, if any.
    pub fn last_seq(&self) -> Option<u64> {
        self.last_seq
    }
}

impl Codec for JsonCodec {
    type Error = CodecError;

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Event>) -> Result<(), Self::Error> {
        let inbound: Inbound = serde_json::from_slice(frame)?;
        let seq = inbound.seq();
        if let Some(last) = self.last_seq {
            let expected = last.saturating_add(1);
            if seq != expected {
                return Err(CodecError::SequenceGap { expected, got: seq });
            }
        }
        let event = inbound.into_event()?;
        self.last_seq = Some(seq);
        out.push(event);
        Ok(())
    }

    fn encode(&mut self, command: &Approved) -> Vec<u8> {
        let value = match command.command() {
            Command::Place {
                id,
                side,
                px,
                qty,
                post_only,
            } => json!({
                "type": "place",
                "id": id.0,
                "side": side_word(*side),
                "px": px.0,
                "qty": qty.get(),
                "post_only": post_only,
            }),
            Command::Cancel { id } => json!({
                "type": "cancel",
                "id": id.0,
            }),
        };
        to_bytes(&value)
    }

    fn resync(&mut self) -> Vec<Vec<u8>> {
        self.last_seq = None;
        vec![
            to_bytes(&json!({ "type": "cancel_all" })),
            to_bytes(&json!({ "type": "snapshot_request" })),
        ]
    }
}

/// An inbound frame. The `type` tag selects the variant.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Inbound {
    Book {
        seq: u64,
        ts_ns: u64,
        bid_px: Option<i64>,
        bid_qty: Option<u32>,
        ask_px: Option<i64>,
        ask_qty: Option<u32>,
    },
    Trade {
        seq: u64,
        ts_ns: u64,
        px: i64,
        qty: u32,
        aggressor: WireSide,
    },
    Ack {
        seq: u64,
        ts_ns: u64,
        id: u64,
    },
    Fill {
        seq: u64,
        ts_ns: u64,
        id: u64,
        side: WireSide,
        px: i64,
        qty: u32,
    },
    CancelAck {
        seq: u64,
        ts_ns: u64,
        id: u64,
    },
    Reject {
        seq: u64,
        ts_ns: u64,
        id: u64,
        reason: WireReject,
    },
}

impl Inbound {
    fn seq(&self) -> u64 {
        match self {
            Inbound::Book { seq, .. }
            | Inbound::Trade { seq, .. }
            | Inbound::Ack { seq, .. }
            | Inbound::Fill { seq, .. }
            | Inbound::CancelAck { seq, .. }
            | Inbound::Reject { seq, .. } => *seq,
        }
    }

    fn into_event(self) -> Result<Event, CodecError> {
        match self {
            Inbound::Book {
                ts_ns,
                bid_px,
                bid_qty,
                ask_px,
                ask_qty,
                ..
            } => Ok(Event::Book {
                at: Nanos(ts_ns),
                view: BookView {
                    bid: level(bid_px, bid_qty)?,
                    ask: level(ask_px, ask_qty)?,
                },
            }),
            Inbound::Trade {
                ts_ns,
                px,
                qty,
                aggressor,
                ..
            } => Ok(Event::Trade {
                at: Nanos(ts_ns),
                trade: TapeTrade {
                    px: Px(px),
                    qty: positive_qty(qty)?,
                    aggressor: aggressor.into(),
                },
            }),
            Inbound::Ack { ts_ns, id, .. } => Ok(Event::Ack {
                at: Nanos(ts_ns),
                id: OrderId(id),
            }),
            Inbound::Fill {
                ts_ns,
                id,
                side,
                px,
                qty,
                ..
            } => Ok(Event::Fill {
                at: Nanos(ts_ns),
                id: OrderId(id),
                side: side.into(),
                px: Px(px),
                qty: positive_qty(qty)?,
            }),
            Inbound::CancelAck { ts_ns, id, .. } => Ok(Event::CancelAck {
                at: Nanos(ts_ns),
                id: OrderId(id),
            }),
            Inbound::Reject {
                ts_ns, id, reason, ..
            } => Ok(Event::Reject {
                at: Nanos(ts_ns),
                id: OrderId(id),
                reason: reason.into(),
            }),
        }
    }
}

/// A wire side or aggressor: `"buy"` or `"sell"`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireSide {
    Buy,
    Sell,
}

impl From<WireSide> for Side {
    fn from(side: WireSide) -> Self {
        match side {
            WireSide::Buy => Side::Bid,
            WireSide::Sell => Side::Ask,
        }
    }
}

/// A wire reject reason.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireReject {
    PostOnlyWouldCross,
    TooLateToCancel,
    UnknownOrder,
    Other,
}

impl From<WireReject> for RejectReason {
    fn from(reason: WireReject) -> Self {
        match reason {
            WireReject::PostOnlyWouldCross => RejectReason::PostOnlyWouldCross,
            WireReject::TooLateToCancel => RejectReason::TooLateToCancel,
            WireReject::UnknownOrder => RejectReason::UnknownOrder,
            WireReject::Other => RejectReason::Other,
        }
    }
}

/// Convert an optional book level.
fn level(px: Option<i64>, qty: Option<u32>) -> Result<Option<Level>, CodecError> {
    match (px, qty) {
        (None, None) => Ok(None),
        (Some(px), Some(qty)) if qty > 0 => Ok(Some(Level { px: Px(px), qty })),
        (Some(_), Some(_)) => Err(CodecError::Malformed(
            "book level quantity must be positive".to_string(),
        )),
        _ => Err(CodecError::Malformed(
            "book level needs both px and qty".to_string(),
        )),
    }
}

/// Convert a wire quantity to the non-zero domain type.
fn positive_qty(qty: u32) -> Result<Qty, CodecError> {
    NonZeroU32::new(qty)
        .ok_or_else(|| CodecError::Malformed("quantity must be positive".to_string()))
}

/// `buy`/`sell` for outbound frames.
fn side_word(side: Side) -> &'static str {
    match side {
        Side::Bid => "buy",
        Side::Ask => "sell",
    }
}

/// Serialise a JSON value. Serialising a `Value` cannot fail, but the signature
/// of `to_vec` allows it, so fall back to an empty frame rather than panic.
fn to_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}
