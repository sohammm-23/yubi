// TODO(skeleton): bodies are filled in by the simulator book worker.
#![allow(dead_code, unused_variables)]

//! Price-time priority limit order book on integer ticks.

use std::collections::{BTreeMap, VecDeque};

use mm_core::domain::{BookView, Level, Px, Qty, RejectReason, Side};
use serde::{Deserialize, Serialize};

/// Identifies a simulator participant.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct ParticipantId(pub u32);

/// Time in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Tif {
    #[default]
    Gtc,
    Ioc,
}

/// An order entering the book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRequest {
    pub owner: ParticipantId,
    pub id: u64,
    pub side: Side,
    pub px: Px,
    pub qty: Qty,
    pub tif: Tif,
    pub post_only: bool,
}

/// A resting order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resting {
    pub owner: ParticipantId,
    pub id: u64,
    pub qty: Qty,
}

/// One match between a maker and a taker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchFill {
    pub maker: ParticipantId,
    pub maker_order: u64,
    pub taker: ParticipantId,
    pub taker_order: u64,
    pub px: Px,
    pub qty: Qty,
    pub aggressor: Side,
}

/// The result of submitting one order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitResult {
    pub fills: Vec<MatchFill>,
    pub rested: Option<Qty>,
    pub rejected: Option<RejectReason>,
}

/// A two-sided book. Each side is price-ordered, FIFO within a level.
#[derive(Debug, Clone)]
pub struct Book {
    bids: BTreeMap<Px, VecDeque<Resting>>,
    asks: BTreeMap<Px, VecDeque<Resting>>,
}

impl Default for Book {
    fn default() -> Self {
        Self::new()
    }
}

impl Book {
    pub fn new() -> Self {
        todo!()
    }

    /// Match an incoming order, then rest the remainder unless it is IOC.
    pub fn submit(&mut self, req: OrderRequest) -> SubmitResult {
        todo!()
    }

    /// Cancel one order, returning its unfilled quantity when found.
    pub fn cancel(&mut self, owner: ParticipantId, id: u64) -> Option<Qty> {
        todo!()
    }

    pub fn best_bid(&self) -> Option<Level> {
        todo!()
    }

    pub fn best_ask(&self) -> Option<Level> {
        todo!()
    }

    pub fn view(&self) -> BookView {
        todo!()
    }

    /// All levels on one side, best first.
    pub fn depth(&self, side: Side) -> Vec<Level> {
        todo!()
    }
}
