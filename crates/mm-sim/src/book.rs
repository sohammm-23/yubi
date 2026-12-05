//! Price-time priority limit order book on integer ticks.

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU32;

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
        Self {
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
        }
    }

    /// Match an incoming order, then rest the remainder unless it is IOC.
    pub fn submit(&mut self, req: OrderRequest) -> SubmitResult {
        if req.post_only && self.would_cross(req.side, req.px) {
            return SubmitResult {
                fills: Vec::new(),
                rested: None,
                rejected: Some(RejectReason::PostOnlyWouldCross),
            };
        }

        let mut remaining = req.qty.get();
        let mut fills = Vec::new();
        match req.side {
            // A bid takes from the ask side, cheapest first.
            Side::Bid => match_against(&mut self.asks, false, req, &mut remaining, &mut fills),
            // An ask takes from the bid side, most expensive first.
            Side::Ask => match_against(&mut self.bids, true, req, &mut remaining, &mut fills),
        }

        let rested = if remaining == 0 {
            None
        } else {
            match req.tif {
                Tif::Ioc => None,
                Tif::Gtc => {
                    let qty = NonZeroU32::new(remaining).expect("remainder is positive");
                    let order = Resting {
                        owner: req.owner,
                        id: req.id,
                        qty,
                    };
                    let side = match req.side {
                        Side::Bid => &mut self.bids,
                        Side::Ask => &mut self.asks,
                    };
                    side.entry(req.px).or_default().push_back(order);
                    Some(qty)
                }
            }
        };

        SubmitResult {
            fills,
            rested,
            rejected: None,
        }
    }

    /// Cancel one order, returning its unfilled quantity when found.
    pub fn cancel(&mut self, owner: ParticipantId, id: u64) -> Option<Qty> {
        Self::remove_order(&mut self.bids, owner, id)
            .or_else(|| Self::remove_order(&mut self.asks, owner, id))
    }

    pub fn best_bid(&self) -> Option<Level> {
        self.bids.last_key_value().map(|(&px, queue)| Level {
            px,
            qty: total_qty(queue),
        })
    }

    pub fn best_ask(&self) -> Option<Level> {
        self.asks.first_key_value().map(|(&px, queue)| Level {
            px,
            qty: total_qty(queue),
        })
    }

    pub fn view(&self) -> BookView {
        BookView {
            bid: self.best_bid(),
            ask: self.best_ask(),
        }
    }

    /// All levels on one side, best first.
    pub fn depth(&self, side: Side) -> Vec<Level> {
        let queue = match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        };
        let mut levels: Vec<Level> = queue
            .iter()
            .map(|(&px, queue)| Level {
                px,
                qty: total_qty(queue),
            })
            .collect();
        if side == Side::Bid {
            levels.reverse();
        }
        levels
    }

    /// Whether a new order on `side` at `px` would trade against the book.
    fn would_cross(&self, side: Side, px: Px) -> bool {
        match side {
            Side::Bid => self.best_ask().is_some_and(|ask| px >= ask.px),
            Side::Ask => self.best_bid().is_some_and(|bid| px <= bid.px),
        }
    }

    /// Remove the order matching both owner and id from one side.
    fn remove_order(
        side: &mut BTreeMap<Px, VecDeque<Resting>>,
        owner: ParticipantId,
        id: u64,
    ) -> Option<Qty> {
        let px = side.iter().find_map(|(&px, queue)| {
            queue
                .iter()
                .any(|order| order.owner == owner && order.id == id)
                .then_some(px)
        })?;
        let queue = side.get_mut(&px).expect("level was just located");
        let index = queue
            .iter()
            .position(|order| order.owner == owner && order.id == id)
            .expect("order was just located");
        let order = queue.remove(index).expect("index is in range");
        if queue.is_empty() {
            side.remove(&px);
        }
        Some(order.qty)
    }
}

/// Match a taker against one side of the book, best price first.
///
/// `descending` selects price order: bids are consumed highest-first, asks
/// lowest-first. Each match trades at the resting order's price. Fully
/// consumed levels are removed so the best price is always a real level.
fn match_against(
    side: &mut BTreeMap<Px, VecDeque<Resting>>,
    descending: bool,
    taker: OrderRequest,
    remaining: &mut u32,
    fills: &mut Vec<MatchFill>,
) {
    loop {
        let next = if descending {
            side.last_key_value()
        } else {
            side.first_key_value()
        };
        let Some((&px, _)) = next else {
            break;
        };
        let crosses = if descending {
            px >= taker.px
        } else {
            px <= taker.px
        };
        if !crosses {
            break;
        }

        let queue = side.get_mut(&px).expect("level was just located");
        while *remaining > 0 {
            let Some(mut maker) = queue.pop_front() else {
                break;
            };
            let maker_qty = maker.qty.get();
            let traded = maker_qty.min(*remaining);
            let qty = NonZeroU32::new(traded).expect("traded quantity is positive");
            fills.push(MatchFill {
                maker: maker.owner,
                maker_order: maker.id,
                taker: taker.owner,
                taker_order: taker.id,
                px,
                qty,
                aggressor: taker.side,
            });
            *remaining -= traded;
            if let Some(left) = NonZeroU32::new(maker_qty - traded) {
                maker.qty = left;
                queue.push_front(maker);
            }
        }
        if queue.is_empty() {
            side.remove(&px);
        }
        if *remaining == 0 {
            break;
        }
    }
}

/// Aggregate resting quantity at one price level.
fn total_qty(queue: &VecDeque<Resting>) -> u32 {
    queue
        .iter()
        .fold(0u32, |total, order| total.saturating_add(order.qty.get()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qty(n: u32) -> Qty {
        NonZeroU32::new(n).expect("test quantity is non-zero")
    }

    fn req(owner: u32, id: u64, side: Side, px: i64, q: u32) -> OrderRequest {
        OrderRequest {
            owner: ParticipantId(owner),
            id,
            side,
            px: Px(px),
            qty: qty(q),
            tif: Tif::Gtc,
            post_only: false,
        }
    }

    fn fill(owner: u32, id: u64, side: Side) -> OrderRequest {
        let mut request = req(owner, id, side, 0, 1);
        request.tif = Tif::Ioc;
        request
    }

    #[test]
    fn rest_then_match() {
        let mut book = Book::new();

        let placed = book.submit(req(1, 10, Side::Bid, 100, 5));
        assert!(placed.fills.is_empty());
        assert_eq!(placed.rested.map(NonZeroU32::get), Some(5));
        assert_eq!(placed.rejected, None);
        assert_eq!(
            book.best_bid(),
            Some(Level {
                px: Px(100),
                qty: 5
            })
        );
        assert_eq!(book.best_ask(), None);

        let taken = book.submit(req(2, 11, Side::Ask, 100, 5));
        assert_eq!(
            taken.fills,
            vec![MatchFill {
                maker: ParticipantId(1),
                maker_order: 10,
                taker: ParticipantId(2),
                taker_order: 11,
                px: Px(100),
                qty: qty(5),
                aggressor: Side::Ask,
            }]
        );
        assert_eq!(taken.rested, None);
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);
    }

    #[test]
    fn partial_fill_leaves_remainder() {
        let mut book = Book::new();
        book.submit(req(1, 10, Side::Bid, 100, 5));

        let taken = book.submit(req(2, 11, Side::Ask, 100, 3));
        assert_eq!(taken.fills.len(), 1);
        assert_eq!(taken.fills[0].qty, qty(3));
        assert_eq!(taken.rested, None);
        assert_eq!(
            book.best_bid(),
            Some(Level {
                px: Px(100),
                qty: 2
            })
        );
        assert_eq!(book.best_ask(), None);
    }

    #[test]
    fn walk_two_levels_at_resting_prices() {
        let mut book = Book::new();
        book.submit(req(1, 10, Side::Bid, 100, 2));
        book.submit(req(2, 11, Side::Bid, 99, 3));

        let mut taker = req(3, 12, Side::Ask, 99, 4);
        taker.tif = Tif::Ioc;
        let taken = book.submit(taker);

        assert_eq!(taken.fills.len(), 2);
        assert_eq!(taken.fills[0].px, Px(100));
        assert_eq!(taken.fills[0].qty, qty(2));
        assert_eq!(taken.fills[0].maker_order, 10);
        assert_eq!(taken.fills[1].px, Px(99));
        assert_eq!(taken.fills[1].qty, qty(2));
        assert_eq!(taken.fills[1].maker_order, 11);

        assert_eq!(book.best_bid(), Some(Level { px: Px(99), qty: 1 }));
        assert_eq!(book.depth(Side::Bid), vec![Level { px: Px(99), qty: 1 }]);
    }

    #[test]
    fn fifo_within_a_level() {
        let mut book = Book::new();
        book.submit(req(1, 10, Side::Bid, 100, 2));
        book.submit(req(2, 11, Side::Bid, 100, 2));

        let taken = book.submit(req(3, 12, Side::Ask, 100, 3));
        assert_eq!(taken.fills.len(), 2);
        assert_eq!(taken.fills[0].maker_order, 10);
        assert_eq!(taken.fills[0].qty, qty(2));
        assert_eq!(taken.fills[1].maker_order, 11);
        assert_eq!(taken.fills[1].qty, qty(1));

        assert_eq!(
            book.best_bid(),
            Some(Level {
                px: Px(100),
                qty: 1
            })
        );
    }

    #[test]
    fn ioc_remainder_is_dropped() {
        let mut book = Book::new();
        book.submit(req(1, 10, Side::Bid, 100, 2));

        let mut taker = fill(2, 11, Side::Ask);
        taker.px = Px(100);
        taker.qty = qty(5);
        let taken = book.submit(taker);

        assert_eq!(taken.fills.len(), 1);
        assert_eq!(taken.fills[0].qty, qty(2));
        assert_eq!(taken.rested, None);
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);
        assert_eq!(book.depth(Side::Ask), Vec::new());
    }

    #[test]
    fn post_only_rejected_when_crossing() {
        let mut book = Book::new();
        book.submit(req(1, 10, Side::Ask, 101, 1));

        let mut crossing = req(2, 11, Side::Bid, 101, 3);
        crossing.post_only = true;
        let rejected = book.submit(crossing);

        assert_eq!(rejected.fills, Vec::new());
        assert_eq!(rejected.rested, None);
        assert_eq!(rejected.rejected, Some(RejectReason::PostOnlyWouldCross));
        assert_eq!(book.best_bid(), None);
        assert_eq!(
            book.best_ask(),
            Some(Level {
                px: Px(101),
                qty: 1
            })
        );

        let mut passive = req(3, 12, Side::Bid, 100, 3);
        passive.post_only = true;
        let rested = book.submit(passive);
        assert!(rested.fills.is_empty());
        assert_eq!(rested.rested.map(NonZeroU32::get), Some(3));
        assert_eq!(
            book.best_bid(),
            Some(Level {
                px: Px(100),
                qty: 3
            })
        );
    }

    #[test]
    fn cancel_returns_qty_and_removes_empty_level() {
        let mut book = Book::new();
        book.submit(req(1, 10, Side::Bid, 100, 5));

        assert_eq!(book.cancel(ParticipantId(1), 10), Some(qty(5)));
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.depth(Side::Bid), Vec::new());
        assert_eq!(book.cancel(ParticipantId(1), 10), None);
    }

    #[test]
    fn cancel_with_wrong_owner_returns_none() {
        let mut book = Book::new();
        book.submit(req(1, 10, Side::Bid, 100, 4));

        assert_eq!(book.cancel(ParticipantId(2), 10), None);
        assert_eq!(book.cancel(ParticipantId(1), 99), None);
        assert_eq!(
            book.best_bid(),
            Some(Level {
                px: Px(100),
                qty: 4
            })
        );
    }
}
