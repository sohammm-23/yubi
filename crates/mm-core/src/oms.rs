// TODO(skeleton): bodies are filled in by the OMS worker.
#![allow(dead_code, unused_variables)]

//! The single owner of order state, position, and cash.

use std::collections::BTreeMap;

use crate::domain::{Cash, Command, Event, OrderId, Position, Px, Qty, Side, TargetTicks};

/// How an order finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminal {
    Filled,
    Cancelled,
    Rejected,
}

/// The state of one order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderState {
    PendingNew,
    Live,
    PendingCancel,
    Done(Terminal),
}

/// One tracked order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub id: OrderId,
    pub side: Side,
    pub px: Px,
    pub qty: Qty,
    pub filled: u32,
    pub state: OrderState,
}

/// An invariant violation. Any violation latches the kill switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    Overfill {
        id: OrderId,
    },
    FillAfterTerminal {
        id: OrderId,
    },
    UnknownOrderFill {
        id: OrderId,
    },
    IllegalTransition {
        id: OrderId,
        from: OrderState,
        event: &'static str,
    },
}

/// Derived exposure. Never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Exposure {
    pub position: i64,
    pub open_buy: i64,
    pub open_sell: i64,
    pub worst_long: i64,
    pub worst_short: i64,
    pub open_orders: u32,
}

/// One of our fills, returned by [`Oms::on_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnFill {
    pub side: Side,
    pub px: Px,
    pub qty: Qty,
}

/// Order manager.
#[derive(Debug, Clone)]
pub struct Oms {
    orders: BTreeMap<OrderId, Order>,
    position: i64,
    cash: i64,
    next_id: u64,
    violations: Vec<Violation>,
}

impl Default for Oms {
    fn default() -> Self {
        Self::new()
    }
}

impl Oms {
    pub fn new() -> Self {
        todo!()
    }

    /// Allocate the next monotonic order id.
    pub fn next_id(&mut self) -> OrderId {
        todo!()
    }

    /// Apply a venue message. Returns the fill when the event was a fill.
    pub fn on_event(&mut self, e: &Event) -> Option<OwnFill> {
        todo!()
    }

    /// Record a command that passed the risk gate.
    pub fn on_sent(&mut self, c: &Command) {
        todo!()
    }

    /// Turn the target book into the fewest cancels and places.
    pub fn reconcile(&mut self, target: &TargetTicks, out: &mut Vec<Command>) {
        todo!()
    }

    /// Cancel every non-terminal order.
    pub fn cancel_all(&mut self, out: &mut Vec<Command>) {
        todo!()
    }

    pub fn position(&self) -> Position {
        todo!()
    }

    pub fn cash(&self) -> Cash {
        todo!()
    }

    /// Exposure derived on every read.
    pub fn exposure(&self) -> Exposure {
        todo!()
    }

    pub fn orders(&self) -> impl Iterator<Item = &Order> {
        self.orders.values()
    }

    pub fn order(&self, id: OrderId) -> Option<&Order> {
        todo!()
    }

    /// Best non-terminal own price on `side`.
    pub fn own_live_px(&self, side: Side) -> Option<Px> {
        todo!()
    }

    pub fn violations(&self) -> &[Violation] {
        &self.violations
    }
}
