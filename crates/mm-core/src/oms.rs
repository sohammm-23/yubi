//! The single owner of order state, position, and cash.

use std::collections::BTreeMap;

use crate::domain::{
    Cash, Command, Event, OrderId, Position, Px, Qty, RejectReason, Side, TargetTicks,
};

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

impl OrderState {
    /// An order counts toward exposure and the live book while it is not done.
    fn is_open(self) -> bool {
        matches!(
            self,
            OrderState::PendingNew | OrderState::Live | OrderState::PendingCancel
        )
    }

    /// Whether the order may still rest at the venue.
    fn is_working(self) -> bool {
        matches!(self, OrderState::PendingNew | OrderState::Live)
    }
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

impl Order {
    /// Quantity still working, saturating at zero so an overfill cannot go
    /// negative.
    fn remaining(&self) -> u32 {
        self.qty.get().saturating_sub(self.filled)
    }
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

/// How many terminal orders the OMS remembers for duplicate detection.
pub const DONE_CAPACITY: usize = 4096;

/// Order manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Oms {
    /// Orders that are not terminal (PendingNew, Live, PendingCancel). The hot
    /// paths (exposure, reconcile, own prices) only scan this map.
    orders: BTreeMap<OrderId, Order>,
    /// Terminal orders, kept so duplicate and late messages are still
    /// recognised. Capped at [`DONE_CAPACITY`] (oldest ids evicted) so a long
    /// live session uses bounded memory and constant time per event.
    done: BTreeMap<OrderId, Order>,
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
        Self {
            orders: BTreeMap::new(),
            done: BTreeMap::new(),
            position: 0,
            cash: 0,
            next_id: 1,
            violations: Vec::new(),
        }
    }

    /// Allocate the next monotonic order id.
    pub fn next_id(&mut self) -> OrderId {
        let id = OrderId(self.next_id);
        // Never reused. At `u64::MAX` this would repeat, but no run can get
        // there; saturating avoids a debug overflow panic in the meantime.
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Apply a venue message. Returns the fill when the event was a fill.
    pub fn on_event(&mut self, e: &Event) -> Option<OwnFill> {
        let fill = self.apply_event(e);
        if let Event::Ack { id, .. }
        | Event::Fill { id, .. }
        | Event::CancelAck { id, .. }
        | Event::Reject { id, .. } = e
        {
            self.retire_if_done(*id);
        }
        fill
    }

    /// Move an order that reached a terminal state from `orders` to `done`.
    fn retire_if_done(&mut self, id: OrderId) {
        let terminal = self
            .orders
            .get(&id)
            .is_some_and(|o| matches!(o.state, OrderState::Done(_)));
        if !terminal {
            return;
        }
        if let Some(order) = self.orders.remove(&id) {
            self.done.insert(id, order);
            while self.done.len() > DONE_CAPACITY {
                self.done.pop_first();
            }
        }
    }

    fn apply_event(&mut self, e: &Event) -> Option<OwnFill> {
        match e {
            Event::Ack { id, .. } => {
                if let Some(o) = self.orders.get_mut(id)
                    && o.state == OrderState::PendingNew
                {
                    o.state = OrderState::Live;
                }
                None
            }
            Event::Fill {
                id, side, px, qty, ..
            } => {
                // Never drop a fill: move position and cash before looking at
                // order state. `side` is our order's side, so this is correct
                // even when the id is unknown.
                let signed_qty = side.sign().saturating_mul(i64::from(qty.get()));
                self.position = self.position.saturating_add(signed_qty);
                let notional = side
                    .sign()
                    .saturating_mul(px.0)
                    .saturating_mul(i64::from(qty.get()));
                self.cash = self.cash.saturating_sub(notional);

                let state = self
                    .orders
                    .get(id)
                    .or_else(|| self.done.get(id))
                    .map(|o| o.state);
                match state {
                    None => self
                        .violations
                        .push(Violation::UnknownOrderFill { id: *id }),
                    Some(OrderState::Done(Terminal::Cancelled | Terminal::Rejected)) => {
                        self.violations
                            .push(Violation::FillAfterTerminal { id: *id });
                    }
                    Some(OrderState::Done(Terminal::Filled)) => {
                        // Fills carry no execution id, so a redelivered fill is
                        // indistinguishable from a fresh partial fill. We apply
                        // it and flag it here if it pushes the order past its
                        // quantity; a duplicate that still fits is silently
                        // treated as another partial fill.
                        self.violations.push(Violation::Overfill { id: *id });
                    }
                    Some(OrderState::PendingNew | OrderState::Live | OrderState::PendingCancel) => {
                        let mut overfilled = false;
                        if let Some(o) = self.orders.get_mut(id) {
                            o.filled = o.filled.saturating_add(qty.get());
                            if o.filled > o.qty.get() {
                                overfilled = true;
                                o.state = OrderState::Done(Terminal::Filled);
                            } else if o.filled == o.qty.get() {
                                o.state = OrderState::Done(Terminal::Filled);
                            }
                        }
                        if overfilled {
                            self.violations.push(Violation::Overfill { id: *id });
                        }
                    }
                }
                Some(OwnFill {
                    side: *side,
                    px: *px,
                    qty: *qty,
                })
            }
            Event::Reject { id, reason, .. } => {
                if *reason == RejectReason::TooLateToCancel {
                    if let Some(o) = self.orders.get_mut(id)
                        && o.state == OrderState::PendingCancel
                    {
                        o.state = OrderState::Live;
                    }
                } else if let Some(o) = self.orders.get_mut(id)
                    && matches!(
                        o.state,
                        OrderState::PendingNew | OrderState::Live | OrderState::PendingCancel
                    )
                {
                    o.state = OrderState::Done(Terminal::Rejected);
                }
                None
            }
            Event::CancelAck { id, .. } => {
                if let Some(o) = self.orders.get_mut(id)
                    && matches!(
                        o.state,
                        OrderState::PendingNew | OrderState::Live | OrderState::PendingCancel
                    )
                {
                    // A venue-initiated cancel while the order is still
                    // PendingNew or Live is legal, not a violation.
                    o.state = OrderState::Done(Terminal::Cancelled);
                }
                None
            }
            Event::Book { .. } | Event::Trade { .. } | Event::Timer { .. } => None,
        }
    }

    /// Record a command that passed the risk gate.
    pub fn on_sent(&mut self, c: &Command) {
        match c {
            Command::Place {
                id, side, px, qty, ..
            } => {
                self.orders.insert(
                    *id,
                    Order {
                        id: *id,
                        side: *side,
                        px: *px,
                        qty: *qty,
                        filled: 0,
                        state: OrderState::PendingNew,
                    },
                );
            }
            Command::Cancel { id } => {
                if let Some(o) = self.orders.get_mut(id) {
                    match o.state {
                        OrderState::PendingNew | OrderState::Live => {
                            o.state = OrderState::PendingCancel;
                        }
                        OrderState::PendingCancel | OrderState::Done(_) => {}
                    }
                }
            }
        }
    }

    /// Turn the target book into the fewest cancels and places.
    ///
    /// Output order is every cancel (bid side first, then ask side), then every
    /// place (bid then ask). Order state is not touched here; that happens in
    /// [`Oms::on_sent`] after the risk gate approves the command.
    ///
    /// This is [`Oms::reconcile_with`] with no hysteresis, the pre-`QuoteConfig`
    /// behaviour: an order is kept only when its price and remaining size
    /// already equal the target.
    pub fn reconcile(&mut self, target: &TargetTicks, out: &mut Vec<Command>) {
        self.reconcile_with(target, 0, out);
    }

    /// Turn the target book into the fewest cancels and places, keeping a
    /// resting quote that is close enough to the new target.
    ///
    /// A working order (PendingNew or Live) on a side is kept instead of being
    /// cancelled and replaced when all of the following hold:
    ///
    /// * That side still has a target.
    /// * It rests on the **safe** side of the target, never more aggressive
    ///   than it. For a bid that is `target_px - requote_ticks <= resting_px <=
    ///   target_px`; for an ask it is `target_px <= resting_px <= target_px +
    ///   requote_ticks`. Keeping a quote that became tighter than the target
    ///   (the target moved away from the market: a bid target fell or an ask
    ///   target rose) is never allowed, so that direction always requotes at
    ///   once.
    /// * Its remaining quantity is at least one lot and no larger than the
    ///   target size. A partially filled order therefore stays in place (this
    ///   is the "do not cancel/replace a partially filled order" rule); a
    ///   target that shrank below the resting size is replaced.
    ///
    /// With `requote_ticks == 0` the price test reduces to an exact match and
    /// the size test to an exact remaining-size match, so this is byte-for-byte
    /// the behaviour of [`Oms::reconcile`] before hysteresis existed.
    pub fn reconcile_with(
        &mut self,
        target: &TargetTicks,
        requote_ticks: i64,
        out: &mut Vec<Command>,
    ) {
        // At most one place per side. Kept in a fixed array so `reconcile`
        // does not allocate.
        let mut places: [Option<Command>; 2] = [None, None];

        for (index, side) in [Side::Bid, Side::Ask].into_iter().enumerate() {
            let wanted = match side {
                Side::Bid => target.bid,
                Side::Ask => target.ask,
            };

            match wanted {
                None => {
                    for order in self.orders.values() {
                        if order.side == side && order.state.is_working() {
                            out.push(Command::Cancel { id: order.id });
                        }
                    }
                }
                Some((px, qty)) => {
                    // Keep the lowest-id candidate that is close enough, so it
                    // keeps queue priority.
                    let keep = self.keep_candidate(side, px, qty, requote_ticks);

                    for order in self.orders.values() {
                        if order.side != side || !order.state.is_working() {
                            continue;
                        }
                        if Some(order.id) != keep {
                            out.push(Command::Cancel { id: order.id });
                        }
                    }

                    if keep.is_none() {
                        let id = self.next_id();
                        places[index] = Some(Command::Place {
                            id,
                            side,
                            px,
                            qty,
                            post_only: true,
                        });
                    }
                }
            }
        }

        out.extend(places.into_iter().flatten());
    }

    /// Lowest-id working order on `side` that may be kept for this target.
    fn keep_candidate(
        &self,
        side: Side,
        target_px: Px,
        target_qty: Qty,
        requote_ticks: i64,
    ) -> Option<OrderId> {
        let mut keep: Option<OrderId> = None;
        for order in self.orders.values() {
            if order.side != side || !order.state.is_working() {
                continue;
            }
            let remaining = order.remaining();
            let price_ok = match side {
                // A bid may sit at the target or up to `requote_ticks` below
                // it, never above it (above would be more aggressive).
                Side::Bid => {
                    target_px.0.saturating_sub(requote_ticks) <= order.px.0
                        && order.px.0 <= target_px.0
                }
                // An ask may sit at the target or up to `requote_ticks` above
                // it, never below it (below would be more aggressive).
                Side::Ask => {
                    target_px.0 <= order.px.0
                        && order.px.0 <= target_px.0.saturating_add(requote_ticks)
                }
            };
            let size_ok = if requote_ticks == 0 {
                remaining == target_qty.get()
            } else {
                remaining >= 1 && remaining <= target_qty.get()
            };
            if price_ok && size_ok {
                match keep {
                    Some(current) if current <= order.id => {}
                    _ => keep = Some(order.id),
                }
            }
        }
        keep
    }

    /// Cancel every non-terminal order.
    pub fn cancel_all(&mut self, out: &mut Vec<Command>) {
        for order in self.orders.values() {
            if order.state.is_working() {
                out.push(Command::Cancel { id: order.id });
            }
        }
    }

    pub fn position(&self) -> Position {
        Position(self.position)
    }

    pub fn cash(&self) -> Cash {
        Cash(self.cash)
    }

    /// Exposure derived on every read.
    pub fn exposure(&self) -> Exposure {
        let mut open_buy: i64 = 0;
        let mut open_sell: i64 = 0;
        let mut open_orders: u32 = 0;
        for order in self.orders.values() {
            if !order.state.is_open() {
                continue;
            }
            let remaining = i64::from(order.remaining());
            match order.side {
                Side::Bid => open_buy = open_buy.saturating_add(remaining),
                Side::Ask => open_sell = open_sell.saturating_add(remaining),
            }
            open_orders = open_orders.saturating_add(1);
        }
        Exposure {
            position: self.position,
            open_buy,
            open_sell,
            worst_long: self.position.saturating_add(open_buy),
            worst_short: self.position.saturating_sub(open_sell),
            open_orders,
        }
    }

    /// Every tracked order: open ones first, then retained terminal ones,
    /// each in id order. Used by tests and the checker, not the hot path.
    pub fn orders(&self) -> impl Iterator<Item = &Order> {
        self.orders.values().chain(self.done.values())
    }

    pub fn order(&self, id: OrderId) -> Option<&Order> {
        self.orders.get(&id).or_else(|| self.done.get(&id))
    }

    /// Total remaining quantity of non-terminal own orders resting exactly at
    /// `px` on `side`.
    ///
    /// Used to remove our own size from the top of book before the signals see
    /// it. Includes PendingNew and PendingCancel orders, since both may still
    /// rest at the venue.
    pub fn own_remaining_at(&self, side: Side, px: Px) -> u32 {
        let mut total: u32 = 0;
        for order in self.orders.values() {
            if order.side == side && order.state.is_open() && order.px == px {
                total = total.saturating_add(order.remaining());
            }
        }
        total
    }

    /// Best non-terminal own price on `side`.
    pub fn own_live_px(&self, side: Side) -> Option<Px> {
        let mut best: Option<Px> = None;
        for order in self.orders.values() {
            if order.side != side || !order.state.is_open() {
                continue;
            }
            best = Some(match (best, side) {
                (None, _) => order.px,
                (Some(current), Side::Bid) => current.max(order.px),
                (Some(current), Side::Ask) => current.min(order.px),
            });
        }
        best
    }

    pub fn violations(&self) -> &[Violation] {
        &self.violations
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Nanos;

    fn q(n: u32) -> Qty {
        Qty::new(n).expect("quantity must be nonzero")
    }

    fn place(oms: &mut Oms, side: Side, px: i64, qty: u32) -> OrderId {
        let id = oms.next_id();
        oms.on_sent(&Command::Place {
            id,
            side,
            px: Px(px),
            qty: q(qty),
            post_only: true,
        });
        id
    }

    fn ack(id: OrderId) -> Event {
        Event::Ack { at: Nanos(1), id }
    }

    fn fill(id: OrderId, side: Side, px: i64, qty: u32) -> Event {
        Event::Fill {
            at: Nanos(2),
            id,
            side,
            px: Px(px),
            qty: q(qty),
        }
    }

    fn cancel_ack(id: OrderId) -> Event {
        Event::CancelAck { at: Nanos(3), id }
    }

    fn reject(id: OrderId, reason: RejectReason) -> Event {
        Event::Reject {
            at: Nanos(4),
            id,
            reason,
        }
    }

    fn state(oms: &Oms, id: OrderId) -> OrderState {
        oms.order(id).expect("order exists").state
    }

    #[test]
    fn terminal_orders_are_retired_and_bounded() {
        // Regression: every order used to stay in the scanned map forever, so
        // exposure/reconcile cost grew with run length (quadratic runs, and an
        // unbounded leak in a live session).
        let mut oms = Oms::new();
        let mut last = OrderId(0);
        for i in 0..(DONE_CAPACITY + 100) {
            let id = place(&mut oms, Side::Bid, 100, 1);
            oms.on_event(&ack(id));
            if i % 2 == 0 {
                oms.on_event(&fill(id, Side::Bid, 100, 1));
            } else {
                oms.on_sent(&Command::Cancel { id });
                oms.on_event(&cancel_ack(id));
            }
            last = id;
        }
        assert_eq!(oms.orders.len(), 0, "no open orders remain in the hot map");
        assert_eq!(oms.done.len(), DONE_CAPACITY, "terminal orders are capped");
        // A retired order still answers lookups and duplicates stay no-ops.
        assert_eq!(state(&oms, last), OrderState::Done(Terminal::Cancelled));
        let before = oms.clone();
        oms.on_event(&cancel_ack(last));
        oms.on_event(&ack(last));
        assert_eq!(oms, before);
        // A late fill on a retired order is still applied and flagged.
        oms.on_event(&fill(last, Side::Bid, 100, 1));
        assert!(matches!(
            oms.violations().last(),
            Some(Violation::FillAfterTerminal { .. })
        ));
    }

    #[test]
    fn ids_start_at_one_and_increase() {
        let mut oms = Oms::new();
        assert_eq!(oms.next_id(), OrderId(1));
        assert_eq!(oms.next_id(), OrderId(2));
        assert_eq!(oms.next_id(), OrderId(3));
    }

    #[test]
    fn pending_new_ack_goes_live() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        assert_eq!(state(&oms, id), OrderState::PendingNew);
        assert!(oms.on_event(&ack(id)).is_none());
        assert_eq!(state(&oms, id), OrderState::Live);
    }

    #[test]
    fn pending_new_partial_fill_stays_pending_new() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        let own = oms.on_event(&fill(id, Side::Bid, 100, 4)).expect("fill");
        assert_eq!(
            own,
            OwnFill {
                side: Side::Bid,
                px: Px(100),
                qty: q(4)
            }
        );
        assert_eq!(state(&oms, id), OrderState::PendingNew);
        assert_eq!(oms.order(id).expect("order").filled, 4);
    }

    #[test]
    fn pending_new_reject_goes_rejected() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&reject(id, RejectReason::PostOnlyWouldCross));
        assert_eq!(state(&oms, id), OrderState::Done(Terminal::Rejected));
    }

    #[test]
    fn cancel_sent_from_pending_new_goes_pending_cancel() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id });
        assert_eq!(state(&oms, id), OrderState::PendingCancel);
    }

    #[test]
    fn live_partial_fill_stays_live() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Ask, 100, 10);
        oms.on_event(&ack(id));
        oms.on_event(&fill(id, Side::Ask, 100, 3));
        assert_eq!(state(&oms, id), OrderState::Live);
        assert_eq!(oms.order(id).expect("order").filled, 3);
        assert_eq!(oms.position(), Position(-3));
        // Selling brings cash in: cash -= sign * px * qty = +300.
        assert_eq!(oms.cash(), Cash(300));
    }

    #[test]
    fn duplicate_ack_is_noop() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&ack(id));
        let before = oms.clone();
        assert!(oms.on_event(&ack(id)).is_none());
        assert_eq!(oms, before);
    }

    #[test]
    fn cancel_sent_from_live_goes_pending_cancel() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&ack(id));
        oms.on_sent(&Command::Cancel { id });
        assert_eq!(state(&oms, id), OrderState::PendingCancel);
    }

    #[test]
    fn pending_cancel_partial_fill_stays_pending_cancel() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id });
        oms.on_event(&fill(id, Side::Bid, 100, 2));
        assert_eq!(state(&oms, id), OrderState::PendingCancel);
        assert_eq!(oms.order(id).expect("order").filled, 2);
    }

    #[test]
    fn pending_cancel_cancel_ack_goes_cancelled() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id });
        oms.on_event(&cancel_ack(id));
        assert_eq!(state(&oms, id), OrderState::Done(Terminal::Cancelled));
    }

    #[test]
    fn pending_cancel_too_late_reject_goes_live() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id });
        oms.on_event(&reject(id, RejectReason::TooLateToCancel));
        assert_eq!(state(&oms, id), OrderState::Live);
    }

    #[test]
    fn pending_cancel_late_ack_is_noop() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id });
        let before = oms.clone();
        oms.on_event(&ack(id));
        assert_eq!(oms, before);
        assert_eq!(state(&oms, id), OrderState::PendingCancel);
    }

    #[test]
    fn fill_completing_order_marks_done_filled() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&ack(id));
        oms.on_event(&fill(id, Side::Bid, 100, 7));
        assert_eq!(state(&oms, id), OrderState::Live);
        oms.on_event(&fill(id, Side::Bid, 100, 3));
        assert_eq!(state(&oms, id), OrderState::Done(Terminal::Filled));
        assert!(oms.violations().is_empty());
    }

    #[test]
    fn terminal_duplicates_are_noops() {
        // Reject is a no-op on Done(Rejected).
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&reject(id, RejectReason::Other));
        let before = oms.clone();
        oms.on_event(&reject(id, RejectReason::Other));
        assert_eq!(oms, before);

        // CancelAck is a no-op on Done(Cancelled).
        let id2 = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id: id2 });
        oms.on_event(&cancel_ack(id2));
        let before = oms.clone();
        oms.on_event(&cancel_ack(id2));
        assert_eq!(oms, before);
    }

    #[test]
    fn duplicate_cancel_ack_leaves_oms_unchanged() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id });
        oms.on_event(&cancel_ack(id));
        let before = oms.clone();
        oms.on_event(&cancel_ack(id));
        assert_eq!(oms, before);
    }

    #[test]
    fn duplicate_reject_leaves_oms_unchanged() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&reject(id, RejectReason::Other));
        let before = oms.clone();
        oms.on_event(&reject(id, RejectReason::Other));
        assert_eq!(oms, before);
    }

    #[test]
    fn unknown_order_ack_and_cancel_are_noops() {
        let mut oms = Oms::new();
        let before = oms.clone();
        oms.on_event(&ack(OrderId(999)));
        oms.on_event(&cancel_ack(OrderId(999)));
        oms.on_event(&reject(OrderId(999), RejectReason::Other));
        oms.on_sent(&Command::Cancel { id: OrderId(999) });
        assert_eq!(oms, before);
    }

    #[test]
    fn overfill_is_applied_and_flagged() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&ack(id));
        oms.on_event(&fill(id, Side::Bid, 100, 4));
        // 4 + 7 = 11 > 10: apply the whole fill, flag an overfill.
        let own = oms.on_event(&fill(id, Side::Bid, 100, 7)).expect("fill");
        assert_eq!(own.qty, q(7));
        assert_eq!(oms.position(), Position(11));
        assert_eq!(oms.cash(), Cash(-1100));
        assert_eq!(state(&oms, id), OrderState::Done(Terminal::Filled));
        assert_eq!(oms.violations(), &[Violation::Overfill { id }]);
    }

    #[test]
    fn fill_after_filled_is_an_overfill() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&fill(id, Side::Bid, 100, 10));
        let before_pos = oms.position();
        oms.on_event(&fill(id, Side::Bid, 100, 1));
        assert_eq!(oms.position(), Position(before_pos.0 + 1));
        assert_eq!(oms.violations(), &[Violation::Overfill { id }]);
    }

    #[test]
    fn fill_after_cancel_is_applied_and_flagged() {
        let mut oms = Oms::new();
        let id = place(&mut oms, Side::Ask, 100, 10);
        oms.on_sent(&Command::Cancel { id });
        oms.on_event(&cancel_ack(id));
        assert_eq!(state(&oms, id), OrderState::Done(Terminal::Cancelled));
        let own = oms.on_event(&fill(id, Side::Ask, 100, 2)).expect("fill");
        assert_eq!(own.qty, q(2));
        assert_eq!(oms.position(), Position(-2));
        assert_eq!(oms.cash(), Cash(200));
        assert_eq!(state(&oms, id), OrderState::Done(Terminal::Cancelled));
        assert_eq!(oms.violations(), &[Violation::FillAfterTerminal { id }]);
    }

    #[test]
    fn unknown_order_fill_moves_position() {
        let mut oms = Oms::new();
        let id = OrderId(999);
        let own = oms.on_event(&fill(id, Side::Bid, 42, 3)).expect("fill");
        assert_eq!(
            own,
            OwnFill {
                side: Side::Bid,
                px: Px(42),
                qty: q(3)
            }
        );
        assert_eq!(oms.position(), Position(3));
        assert_eq!(oms.cash(), Cash(-126));
        assert_eq!(oms.violations(), &[Violation::UnknownOrderFill { id }]);
    }

    #[test]
    fn exposure_math() {
        let mut oms = Oms::new();
        // Bid: 10 ordered, 3 filled, 7 open.
        let bid = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&ack(bid));
        oms.on_event(&fill(bid, Side::Bid, 100, 3));
        // Ask: 5 ordered, cancelled, 1 filled while pending cancel, 4 open.
        let ask = place(&mut oms, Side::Ask, 101, 5);
        oms.on_sent(&Command::Cancel { id: ask });
        oms.on_event(&fill(ask, Side::Ask, 101, 1));
        // A filled and a cancelled order must not count.
        let done = place(&mut oms, Side::Bid, 99, 2);
        oms.on_event(&fill(done, Side::Bid, 99, 2));
        let cancelled = place(&mut oms, Side::Ask, 102, 4);
        oms.on_sent(&Command::Cancel { id: cancelled });
        oms.on_event(&cancel_ack(cancelled));

        let e = oms.exposure();
        assert_eq!(
            e,
            Exposure {
                // Bid fills of 3 and 2, minus the ask fill of 1.
                position: 4,
                open_buy: 7,
                open_sell: 4,
                worst_long: 11,
                worst_short: 0,
                open_orders: 2,
            }
        );
    }

    #[test]
    fn reconcile_keeps_matching_order() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&ack(bid));
        oms.on_event(&fill(bid, Side::Bid, 100, 2));
        let mut out = Vec::new();
        oms.reconcile(
            &TargetTicks {
                bid: Some((Px(100), q(8))),
                ask: None,
            },
            &mut out,
        );
        assert!(out.is_empty());
        // No mutation until the gate approves a cancel.
        assert_eq!(state(&oms, bid), OrderState::Live);
    }

    #[test]
    fn reconcile_replaces_mismatched_order() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 100, 10);
        oms.on_event(&ack(bid));
        let mut out = Vec::new();
        oms.reconcile(
            &TargetTicks {
                bid: Some((Px(101), q(10))),
                ask: None,
            },
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                Command::Cancel { id: bid },
                Command::Place {
                    id: OrderId(2),
                    side: Side::Bid,
                    px: Px(101),
                    qty: q(10),
                    post_only: true,
                },
            ]
        );
        // State is untouched by reconcile.
        assert_eq!(state(&oms, bid), OrderState::Live);
    }

    #[test]
    fn reconcile_cancels_when_target_is_none() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 100, 10);
        let ask = place(&mut oms, Side::Ask, 101, 10);
        let mut out = Vec::new();
        oms.reconcile(&TargetTicks::default(), &mut out);
        assert_eq!(
            out,
            vec![Command::Cancel { id: bid }, Command::Cancel { id: ask }]
        );
    }

    #[test]
    fn reconcile_ignores_pending_cancel_orders() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 100, 10);
        oms.on_sent(&Command::Cancel { id: bid });
        assert_eq!(state(&oms, bid), OrderState::PendingCancel);
        let mut out = Vec::new();
        oms.reconcile(&TargetTicks::default(), &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn reconcile_orders_cancels_before_places() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 100, 10);
        let ask = place(&mut oms, Side::Ask, 101, 10);
        let mut out = Vec::new();
        oms.reconcile(
            &TargetTicks {
                bid: Some((Px(99), q(10))),
                ask: Some((Px(102), q(10))),
            },
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                Command::Cancel { id: bid },
                Command::Cancel { id: ask },
                Command::Place {
                    id: OrderId(3),
                    side: Side::Bid,
                    px: Px(99),
                    qty: q(10),
                    post_only: true,
                },
                Command::Place {
                    id: OrderId(4),
                    side: Side::Ask,
                    px: Px(102),
                    qty: q(10),
                    post_only: true,
                },
            ]
        );
    }

    #[test]
    fn reconcile_hysteresis_keeps_a_quote_one_tick_behind_target() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 100, 10);
        let ask = place(&mut oms, Side::Ask, 101, 10);
        oms.on_event(&ack(bid));
        oms.on_event(&ack(ask));

        // The bid target rose to 101 and the ask target fell to 100, so each
        // resting quote is one tick behind (less aggressive than) its target.
        let mut out = Vec::new();
        oms.reconcile_with(
            &TargetTicks {
                bid: Some((Px(101), q(10))),
                ask: Some((Px(100), q(10))),
            },
            1,
            &mut out,
        );
        assert!(out.is_empty(), "expected both quotes kept, got {out:?}");
    }

    #[test]
    fn reconcile_hysteresis_replaces_a_quote_more_aggressive_than_target() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 101, 10);
        let ask = place(&mut oms, Side::Ask, 99, 10);

        // Targets moved away from the market: the resting bid is above its
        // target and the resting ask below its target. Both are now tighter
        // than intended, so both must be cancelled and replaced at once.
        let mut out = Vec::new();
        oms.reconcile_with(
            &TargetTicks {
                bid: Some((Px(100), q(10))),
                ask: Some((Px(100), q(10))),
            },
            1,
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                Command::Cancel { id: bid },
                Command::Cancel { id: ask },
                Command::Place {
                    id: OrderId(3),
                    side: Side::Bid,
                    px: Px(100),
                    qty: q(10),
                    post_only: true,
                },
                Command::Place {
                    id: OrderId(4),
                    side: Side::Ask,
                    px: Px(100),
                    qty: q(10),
                    post_only: true,
                },
            ]
        );
    }

    #[test]
    fn reconcile_hysteresis_keeps_a_partially_filled_order() {
        let mut oms = Oms::new();
        let bid = place(&mut oms, Side::Bid, 100, 10);
        // Four lots fill, leaving six. The target is still ten.
        oms.on_event(&fill(bid, Side::Bid, 100, 4));

        let target = TargetTicks {
            bid: Some((Px(100), q(10))),
            ask: None,
        };

        // With hysteresis the partial fill stays; it is not cancelled and
        // replaced by a fresh full-size order.
        let mut keep = Vec::new();
        oms.reconcile_with(&target, 1, &mut keep);
        assert!(keep.is_empty(), "partial fill was replaced: {keep:?}");
        assert_eq!(oms.order(bid).expect("order").filled, 4);

        // Without hysteresis (the neutral config) it is replaced, preserving
        // the pre-knob behaviour.
        let mut strict = Vec::new();
        oms.reconcile_with(&target, 0, &mut strict);
        assert_eq!(
            strict,
            vec![
                Command::Cancel { id: bid },
                Command::Place {
                    id: OrderId(2),
                    side: Side::Bid,
                    px: Px(100),
                    qty: q(10),
                    post_only: true,
                },
            ]
        );
    }

    #[test]
    fn cancel_all_skips_pending_cancel_and_done() {
        let mut oms = Oms::new();
        let live = place(&mut oms, Side::Bid, 100, 10);
        let pending = place(&mut oms, Side::Bid, 99, 10);
        oms.on_sent(&Command::Cancel { id: pending });
        let done = place(&mut oms, Side::Bid, 98, 10);
        oms.on_event(&fill(done, Side::Bid, 98, 10));
        let mut out = Vec::new();
        oms.cancel_all(&mut out);
        assert_eq!(out, vec![Command::Cancel { id: live }]);
    }

    #[test]
    fn own_live_px_is_best_price_per_side() {
        let mut oms = Oms::new();
        place(&mut oms, Side::Bid, 99, 10);
        place(&mut oms, Side::Bid, 100, 10);
        place(&mut oms, Side::Ask, 102, 10);
        place(&mut oms, Side::Ask, 103, 10);
        // A cancelled order is terminal and must not affect the best price.
        let gone = place(&mut oms, Side::Ask, 90, 10);
        oms.on_event(&cancel_ack(gone));

        assert_eq!(oms.own_live_px(Side::Bid), Some(Px(100)));
        assert_eq!(oms.own_live_px(Side::Ask), Some(Px(102)));
    }
}
