//! Domain types shared by every crate.
//!
//! Prices are integer ticks, cash and PnL are integer ticks times lots, and
//! `Qty` is a `NonZeroU32` so zero-quantity orders cannot be represented.
//! Floats only appear in estimators and policies; a float price becomes a tick
//! only through [`to_tick`].

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

/// Price in ticks.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Px(pub i64);

/// Cash in ticks times lots.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Cash(pub i64);

/// Inventory in lots, positive = long.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Position(pub i64);

/// Simulated time in nanoseconds.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Nanos(pub u64);

/// Order id assigned by the OMS. Monotonic, never reused.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct OrderId(pub u64);

/// An order quantity. Zero-quantity orders cannot exist.
pub type Qty = NonZeroU32;

/// The side of a quote, order, or aggressor.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum Side {
    /// Buy side. `Bid` as an aggressor means buyer-initiated.
    #[default]
    Bid,
    /// Sell side. `Ask` as an aggressor means seller-initiated.
    Ask,
}

impl Side {
    /// The other side.
    pub fn opposite(self) -> Self {
        match self {
            Side::Bid => Side::Ask,
            Side::Ask => Side::Bid,
        }
    }

    /// +1 for a buy, -1 for a sell.
    pub fn sign(self) -> i64 {
        match self {
            Side::Bid => 1,
            Side::Ask => -1,
        }
    }
}

/// One price level. Only the top level is carried on a [`BookView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Level {
    pub px: Px,
    pub qty: u32,
}

/// Top of book only, so a `Book` event never allocates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BookView {
    pub bid: Option<Level>,
    pub ask: Option<Level>,
}

/// A public tape print. `aggressor == Side::Bid` means buyer-initiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapeTrade {
    pub px: Px,
    pub qty: Qty,
    pub aggressor: Side,
}

/// Why the venue rejected an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RejectReason {
    PostOnlyWouldCross,
    TooLateToCancel,
    UnknownOrder,
    Other,
}

/// Everything the agent can observe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Book {
        at: Nanos,
        view: BookView,
    },
    /// Public tape, every match.
    Trade {
        at: Nanos,
        trade: TapeTrade,
    },
    Ack {
        at: Nanos,
        id: OrderId,
    },
    /// `side` is our order's side, as venues report it, so a fill for an
    /// unknown order still moves position the right way.
    Fill {
        at: Nanos,
        id: OrderId,
        side: Side,
        px: Px,
        qty: Qty,
    },
    CancelAck {
        at: Nanos,
        id: OrderId,
    },
    Reject {
        at: Nanos,
        id: OrderId,
        reason: RejectReason,
    },
    Timer {
        at: Nanos,
    },
}

impl Event {
    /// When the event was delivered.
    pub fn at(&self) -> Nanos {
        match self {
            Event::Book { at, .. }
            | Event::Trade { at, .. }
            | Event::Ack { at, .. }
            | Event::Fill { at, .. }
            | Event::CancelAck { at, .. }
            | Event::Reject { at, .. }
            | Event::Timer { at } => *at,
        }
    }
}

/// What the agent wants to do. Only an [`Approved`] command may reach a venue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Place {
        id: OrderId,
        side: Side,
        px: Px,
        qty: Qty,
        post_only: bool,
    },
    Cancel {
        id: OrderId,
    },
}

/// A command that has passed the risk gate.
///
/// The inner command is private to `mm-core`, so only [`crate::risk::RiskGate`]
/// can build one. The simulator and venue adapter accept only `Approved`.
///
/// Forging one from another crate fails to compile:
///
/// ```compile_fail
/// let _forged = mm_core::domain::Approved(mm_core::domain::Command::Cancel {
///     id: mm_core::domain::OrderId(0),
/// });
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Approved(pub(crate) Command);

impl Approved {
    /// Borrow the approved command.
    pub fn command(&self) -> &Command {
        &self.0
    }

    /// Consume the approval and take the command.
    pub fn into_command(self) -> Command {
        self.0
    }
}

/// A float target price and size from a policy or the learner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QuoteSide {
    pub px: f64,
    pub qty: u32,
}

/// Float quote targets for both sides. `None` means quote nothing on that side.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Quotes {
    pub bid: Option<QuoteSide>,
    pub ask: Option<QuoteSide>,
}

/// Integer quote targets for both sides, after rounding to ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TargetTicks {
    pub bid: Option<(Px, Qty)>,
    pub ask: Option<(Px, Qty)>,
}

/// Convert a float price to a tick.
///
/// Bids round down and asks round up, so rounding can only widen a quote.
/// Returns `None` when the input is not finite.
pub fn to_tick(price: f64, side: Side) -> Option<Px> {
    if !price.is_finite() {
        return None;
    }
    let rounded = match side {
        Side::Bid => price.floor(),
        Side::Ask => price.ceil(),
    };
    Some(Px(rounded as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bid_rounds_down() {
        assert_eq!(to_tick(10.9, Side::Bid), Some(Px(10)));
        assert_eq!(to_tick(10.1, Side::Bid), Some(Px(10)));
    }

    #[test]
    fn ask_rounds_up() {
        assert_eq!(to_tick(10.1, Side::Ask), Some(Px(11)));
        assert_eq!(to_tick(10.9, Side::Ask), Some(Px(11)));
    }

    #[test]
    fn exact_integers_are_unchanged() {
        assert_eq!(to_tick(42.0, Side::Bid), Some(Px(42)));
        assert_eq!(to_tick(42.0, Side::Ask), Some(Px(42)));
    }

    #[test]
    fn negatives_round_away_from_zero() {
        assert_eq!(to_tick(-3.2, Side::Bid), Some(Px(-4)));
        assert_eq!(to_tick(-3.2, Side::Ask), Some(Px(-3)));
        assert_eq!(to_tick(-3.0, Side::Bid), Some(Px(-3)));
        assert_eq!(to_tick(-3.0, Side::Ask), Some(Px(-3)));
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(to_tick(f64::NAN, Side::Bid), None);
        assert_eq!(to_tick(f64::NAN, Side::Ask), None);
        assert_eq!(to_tick(f64::INFINITY, Side::Bid), None);
        assert_eq!(to_tick(f64::NEG_INFINITY, Side::Ask), None);
    }

    #[test]
    fn side_sign_and_opposite() {
        assert_eq!(Side::Bid.sign(), 1);
        assert_eq!(Side::Ask.sign(), -1);
        assert_eq!(Side::Bid.opposite(), Side::Ask);
        assert_eq!(Side::Ask.opposite(), Side::Bid);
    }

    #[test]
    fn event_at_is_uniform() {
        let at = Nanos(7);
        assert_eq!(Event::Timer { at }.at(), at);
        assert_eq!(Event::Ack { at, id: OrderId(1) }.at(), at);
    }
}
