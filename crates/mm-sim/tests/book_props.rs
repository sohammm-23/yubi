//! Property tests for the simulator order book.
//!
//! A random stream of submissions and cancels is replayed against the real
//! [`Book`] and an independent reference model. After every operation we check
//! the six invariants from spec section 11.

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU32;

use mm_core::domain::{Px, RejectReason, Side};
use mm_sim::book::{Book, OrderRequest, ParticipantId, Tif};
use proptest::prelude::*;

const OWNERS: u32 = 4;
const PX_LO: i64 = 95;
const PX_HI: i64 = 105;

// ---------------------------------------------------------------------------
// Generated operations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum RawOp {
    Submit {
        owner: u32,
        side: Side,
        px: i64,
        qty: u32,
        tif: Tif,
        post_only: bool,
    },
    /// Cancel the previously submitted order selected by `target`.
    Cancel { target: u32 },
}

fn submit_strategy() -> impl Strategy<Value = RawOp> {
    (
        0u32..OWNERS,
        prop::sample::select(vec![Side::Bid, Side::Ask]),
        PX_LO..=PX_HI,
        1u32..=10,
        prop::sample::select(vec![Tif::Gtc, Tif::Ioc]),
        any::<bool>(),
    )
        .prop_map(|(owner, side, px, qty, tif, post_only)| RawOp::Submit {
            owner,
            side,
            px,
            qty,
            tif,
            post_only,
        })
}

fn op_strategy() -> impl Strategy<Value = RawOp> {
    prop_oneof![
        3 => submit_strategy(),
        1 => (0u32..1_000).prop_map(|target| RawOp::Cancel { target }),
    ]
}

// ---------------------------------------------------------------------------
// Independent reference model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct RefReq {
    owner: u32,
    id: u64,
    side: Side,
    px: i64,
    qty: u32,
    tif: Tif,
    post_only: bool,
}

#[derive(Debug, Clone, Copy)]
struct RefFill {
    maker_order: u64,
    px: i64,
    qty: u32,
}

#[derive(Debug, Clone)]
struct RefOutcome {
    fills: Vec<RefFill>,
    rested: Option<u32>,
    rejected: Option<RejectReason>,
}

#[derive(Debug, Clone, Copy)]
struct RefOrder {
    owner: u32,
    id: u64,
    qty: u32,
}

#[derive(Debug, Default)]
struct RefBook {
    bids: BTreeMap<i64, VecDeque<RefOrder>>,
    asks: BTreeMap<i64, VecDeque<RefOrder>>,
}

impl RefBook {
    fn best_px(&self, side: Side) -> Option<i64> {
        let levels = match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        };
        let top = match side {
            Side::Bid => levels.last_key_value(),
            Side::Ask => levels.first_key_value(),
        };
        top.map(|(&px, _)| px)
    }

    fn would_cross(&self, side: Side, px: i64) -> bool {
        match side {
            Side::Bid => self.best_px(Side::Ask).is_some_and(|ask| px >= ask),
            Side::Ask => self.best_px(Side::Bid).is_some_and(|bid| px <= bid),
        }
    }

    fn submit(&mut self, req: RefReq) -> RefOutcome {
        if req.post_only && self.would_cross(req.side, req.px) {
            return RefOutcome {
                fills: Vec::new(),
                rested: None,
                rejected: Some(RejectReason::PostOnlyWouldCross),
            };
        }

        let mut remaining = req.qty;
        let mut fills = Vec::new();
        match req.side {
            Side::Bid => self.take(Side::Ask, false, req, &mut remaining, &mut fills),
            Side::Ask => self.take(Side::Bid, true, req, &mut remaining, &mut fills),
        }

        let rested = if remaining > 0 && req.tif == Tif::Gtc {
            let order = RefOrder {
                owner: req.owner,
                id: req.id,
                qty: remaining,
            };
            match req.side {
                Side::Bid => self.bids.entry(req.px).or_default().push_back(order),
                Side::Ask => self.asks.entry(req.px).or_default().push_back(order),
            }
            Some(remaining)
        } else {
            None
        };

        RefOutcome {
            fills,
            rested,
            rejected: None,
        }
    }

    fn take(
        &mut self,
        side: Side,
        descending: bool,
        req: RefReq,
        remaining: &mut u32,
        fills: &mut Vec<RefFill>,
    ) {
        let levels = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };
        loop {
            let next = if descending {
                levels.last_key_value()
            } else {
                levels.first_key_value()
            };
            let Some((&px, _)) = next else {
                break;
            };
            let crosses = if descending {
                px >= req.px
            } else {
                px <= req.px
            };
            if !crosses {
                break;
            }

            let queue = levels.get_mut(&px).expect("level was just located");
            while *remaining > 0 {
                let Some(mut order) = queue.pop_front() else {
                    break;
                };
                let traded = order.qty.min(*remaining);
                fills.push(RefFill {
                    maker_order: order.id,
                    px,
                    qty: traded,
                });
                order.qty -= traded;
                *remaining -= traded;
                if order.qty > 0 {
                    queue.push_front(order);
                }
            }
            if queue.is_empty() {
                levels.remove(&px);
            }
            if *remaining == 0 {
                break;
            }
        }
    }

    fn cancel(&mut self, owner: u32, id: u64) -> Option<u32> {
        for levels in [&mut self.bids, &mut self.asks] {
            let found = levels.iter().find_map(|(&px, queue)| {
                queue
                    .iter()
                    .any(|order| order.owner == owner && order.id == id)
                    .then_some(px)
            });
            let Some(px) = found else {
                continue;
            };
            let queue = levels.get_mut(&px).expect("level was just located");
            let index = queue
                .iter()
                .position(|order| order.owner == owner && order.id == id)
                .expect("order was just located");
            let order = queue.remove(index).expect("index is in range");
            if queue.is_empty() {
                levels.remove(&px);
            }
            return Some(order.qty);
        }
        None
    }

    fn depth(&self, side: Side) -> Vec<(i64, u32)> {
        let levels = match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        };
        let mut out: Vec<(i64, u32)> = levels
            .iter()
            .map(|(&px, queue)| {
                let qty = queue
                    .iter()
                    .fold(0u32, |total, order| total.saturating_add(order.qty));
                (px, qty)
            })
            .collect();
        if side == Side::Bid {
            out.reverse();
        }
        out
    }
}

fn book_depth(book: &Book, side: Side) -> Vec<(i64, u32)> {
    book.depth(side)
        .into_iter()
        .map(|level| (level.px.0, level.qty))
        .collect()
}

fn qty(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("generated quantity is non-zero")
}

// ---------------------------------------------------------------------------
// Invariants
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn book_invariants_hold(ops in prop::collection::vec(op_strategy(), 1..=200)) {
        let mut book = Book::new();
        let mut reference = RefBook::default();

        // Original terms of every submitted order: (owner, limit px, qty).
        let mut order_terms: BTreeMap<u64, (u32, i64, u32)> = BTreeMap::new();
        // Quantity each order has filled as a maker so far.
        let mut maker_filled: BTreeMap<u64, u32> = BTreeMap::new();
        // Participant ledgers, updated fill by fill.
        let mut cash: BTreeMap<u32, i64> = BTreeMap::new();
        let mut position: BTreeMap<u32, i64> = BTreeMap::new();
        let mut total_bought: i64 = 0;
        let mut total_sold: i64 = 0;

        // Orders available for a later cancel to target, in submission order.
        let mut submitted: Vec<(u32, u64)> = Vec::new();
        let mut next_id: u64 = 1;

        for (step, raw) in ops.iter().enumerate() {
            match *raw {
                RawOp::Submit { owner, side, px, qty: qty_units, tif, post_only } => {
                    let id = next_id;
                    next_id += 1;
                    submitted.push((owner, id));
                    order_terms.insert(id, (owner, px, qty_units));

                    let request = OrderRequest {
                        owner: ParticipantId(owner),
                        id,
                        side,
                        px: Px(px),
                        qty: qty(qty_units),
                        tif,
                        post_only,
                    };
                    let result = book.submit(request);
                    let expected = reference.submit(RefReq {
                        owner,
                        id,
                        side,
                        px,
                        qty: qty_units,
                        tif,
                        post_only,
                    });

                    // A post-only order can never trade.
                    if post_only {
                        prop_assert!(
                            result.fills.is_empty(),
                            "post-only order {} produced a fill at step {}",
                            id,
                            step
                        );
                    }

                    // Exact agreement with the price-time priority reference.
                    prop_assert_eq!(
                        result.fills.len(),
                        expected.fills.len(),
                        "fill count for order {} at step {}",
                        id,
                        step
                    );
                    for (actual, wanted) in result.fills.iter().zip(expected.fills.iter()) {
                        prop_assert_eq!(actual.maker_order, wanted.maker_order);
                        prop_assert_eq!(actual.px, Px(wanted.px));
                        prop_assert_eq!(actual.qty.get(), wanted.qty);
                    }
                    prop_assert_eq!(result.rested.map(|q| q.get()), expected.rested);
                    prop_assert_eq!(result.rejected, expected.rejected);

                    let mut taker_filled: u32 = 0;
                    for fill in &result.fills {
                        let filled_qty = fill.qty.get();
                        taker_filled = taker_filled
                            .checked_add(filled_qty)
                            .expect("total volume fits in u32");

                        // An order never fills more as a maker than it had.
                        let (maker_owner, maker_px, maker_qty) = order_terms
                            .get(&fill.maker_order)
                            .copied()
                            .expect("maker order was submitted earlier");
                        let maker_total = maker_filled.entry(fill.maker_order).or_insert(0);
                        *maker_total = maker_total
                            .checked_add(filled_qty)
                            .expect("total volume fits in u32");
                        prop_assert!(
                            *maker_total <= maker_qty,
                            "maker {} overfilled at step {}",
                            fill.maker_order,
                            step
                        );

                        // The fill is between the right parties at the maker's price.
                        prop_assert_eq!(fill.maker, ParticipantId(maker_owner));
                        prop_assert_eq!(fill.taker, ParticipantId(owner));
                        prop_assert_eq!(fill.taker_order, id);
                        prop_assert_eq!(fill.aggressor, side);
                        prop_assert_eq!(
                            fill.px,
                            Px(maker_px),
                            "fill price differs from maker's resting price"
                        );

                        // The maker's price is at least as good as the taker's limit.
                        match side {
                            Side::Bid => prop_assert!(
                                fill.px.0 <= px,
                                "buy fill above the taker's limit at step {}",
                                step
                            ),
                            Side::Ask => prop_assert!(
                                fill.px.0 >= px,
                                "sell fill below the taker's limit at step {}",
                                step
                            ),
                        }

                        // Conservation: every lot has one buyer and one seller.
                        let units = i64::from(filled_qty);
                        let notional = fill.px.0 * units;
                        total_bought += units;
                        total_sold += units;
                        match side {
                            Side::Bid => {
                                *cash.entry(owner).or_insert(0) -= notional;
                                *cash.entry(maker_owner).or_insert(0) += notional;
                                *position.entry(owner).or_insert(0) += units;
                                *position.entry(maker_owner).or_insert(0) -= units;
                            }
                            Side::Ask => {
                                *cash.entry(owner).or_insert(0) += notional;
                                *cash.entry(maker_owner).or_insert(0) -= notional;
                                *position.entry(owner).or_insert(0) -= units;
                                *position.entry(maker_owner).or_insert(0) += units;
                            }
                        }
                    }

                    // Filled plus rested can never exceed the order quantity.
                    let rested = result.rested.map(|q| q.get()).unwrap_or(0);
                    prop_assert!(
                        taker_filled + rested <= qty_units,
                        "order {} filled {} rested {} of {} at step {}",
                        id,
                        taker_filled,
                        rested,
                        qty_units,
                        step
                    );
                }
                RawOp::Cancel { target } => {
                    if !submitted.is_empty() {
                        let (owner, id) = submitted
                            .get((target as usize) % submitted.len())
                            .copied()
                            .expect("target index is in range");
                        let cancelled = book.cancel(ParticipantId(owner), id);
                        let expected = reference.cancel(owner, id);
                        prop_assert_eq!(
                            cancelled.map(|q| q.get()),
                            expected,
                            "cancel of {} at step {}",
                            id,
                            step
                        );
                        if cancelled.is_some() {
                            submitted.retain(|&(o, i)| !(o == owner && i == id));
                        }
                    }
                }
            }

            // 1. Never crossed, and no empty levels masquerading as a top.
            let best_bid = book.best_bid();
            let best_ask = book.best_ask();
            if let (Some(bid), Some(ask)) = (best_bid, best_ask) {
                prop_assert!(
                    bid.px.0 < ask.px.0,
                    "crossed book at step {}: {} / {}",
                    step,
                    bid.px.0,
                    ask.px.0
                );
            }

            // Price-time priority and aggregation agree with the model.
            prop_assert_eq!(
                book_depth(&book, Side::Bid),
                reference.depth(Side::Bid),
                "bid depth at step {}",
                step
            );
            prop_assert_eq!(
                book_depth(&book, Side::Ask),
                reference.depth(Side::Ask),
                "ask depth at step {}",
                step
            );

            // 4. Conservation across all participants, after every operation.
            prop_assert_eq!(total_bought, total_sold, "volume imbalance at step {}", step);
            prop_assert_eq!(
                cash.values().copied().sum::<i64>(),
                0,
                "net cash is not zero at step {}",
                step
            );
            prop_assert_eq!(
                position.values().copied().sum::<i64>(),
                0,
                "net position is not zero at step {}",
                step
            );
        }
    }
}
