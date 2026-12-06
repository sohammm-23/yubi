//! Deterministic event loop and run log.
//!
//! ## Participants
//!
//! Participant ids are stable so adding one never changes another's RNG
//! stream: maker `i` is id `i` (id 0 is ours), adversary `j` is id
//! `1000 + j`, and the value path draws from id `999`. Each participant owns
//! one `ChaCha8Rng` from [`participant_rng`]. The [`ValuePath`] is generated
//! once from its own stream before anything else, so the adversary list can
//! never perturb it. Only adversaries receive an [`Oracle`]; makers never see
//! the true value.
//!
//! ## Time
//!
//! One step is `step_ns` and step `s` happens at `t = s * step_ns`. All
//! pending deliveries live in a min-heap keyed by `(deliver_at, sequence)`,
//! where `sequence` is a global counter bumped on every push, so ties break
//! deterministically. A delivery is either a message to a maker or an action
//! for the book.
//!
//! Each step:
//!
//! 1. Apply scheduled informed-rate changes whose step is `s` to every
//!    [`Adversary::Informed`].
//! 2. Every adversary acts in index order against the current top of book and
//!    the oracle. Its orders enter the heap at `t + its latency` (only
//!    [`Adversary::LatencyArb`] is slow; everything else arrives at `t`).
//! 3. A `Timer` reaches every maker at `t`, with no latency.
//! 4. Pop and process every delivery with `deliver_at < t + step_ns`, in heap
//!    order. Processing can push new deliveries; those are processed in the
//!    same loop when they fall inside the step.
//! 5. Record maker 0's mark-to-market equity:
//!    `cash + position * round(true value) - fees`.
//!
//! ## Maker I/O
//!
//! A delivery to a maker calls [`Agent::on_event`]. Every approved command it
//! emits becomes a book action at `now + that maker's latency` (`our_latency_ns`
//! for maker 0, `rival_latency_ns` otherwise). The book's responses to a maker
//! (ack/reject/fill/cancel-ack) each travel back with that same one-way latency.
//! A maker's `Place` always rests as GTC; a post-only order that would cross is
//! rejected. Every match sends the resting maker a `Fill`, broadcasts the
//! `Trade` tape to every maker, and broadcasts a `Book` event whenever the top
//! of book changed. Cancels that change the top of book are broadcast too.
//!
//! ## Accounting
//!
//! The simulator is the venue's source of truth and keeps its own integer cash,
//! position, and fee ledger for every participant, independent of any agent's
//! OMS. Every match moves cash and position on both sides, so cash and position
//! sum to zero across participants when fees are excluded. Maker fills pay
//! `maker_fee_ticks * qty` and maker taker fills pay `taker_fee_ticks * qty`
//! (negative is a rebate). Fill records carry the *true* value at the fill's
//! step and five steps later; the simulator attributes against the true value,
//! never the agent's estimate. A maker's PnL is
//! `cash + position * final_mark - fees`.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap};

use mm_core::agent::Agent;
use mm_core::config::AgentConfig;
use mm_core::domain::{
    Approved, BookView, Command, Event, Nanos, OrderId, Px, Qty, RejectReason, Side, TapeTrade,
};
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::adversary::{AdvAction, Adversary, AdversaryState};
use crate::book::{Book, MatchFill, OrderRequest, ParticipantId, Tif};
use crate::value::{Oracle, ValueParams, ValuePath};

/// Participant id that generates the value path. Outside the maker and
/// adversary ranges so it can never collide with a trader.
pub const VALUE_PARTICIPANT: u32 = 999;

/// First participant id handed to an adversary. Maker ids are `0..`.
pub const ADVERSARY_ID_BASE: u32 = 1_000;

/// The stable participant id of adversary `index` in the spec's list.
pub fn adversary_participant(index: usize) -> u32 {
    ADVERSARY_ID_BASE.saturating_add(index as u32)
}

/// Everything needed to reproduce one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketSpec {
    pub seed: u64,
    pub steps: u32,
    pub step_ns: u64,
    pub value: ValueParams,
    pub informed_schedule: Vec<(u32, f64)>,
    pub maker_fee_ticks: i64,
    pub taker_fee_ticks: i64,
    pub our_latency_ns: u64,
    pub rival_latency_ns: u64,
    pub adversaries: Vec<Adversary>,
    /// Index 0 is ours.
    pub makers: Vec<AgentConfig>,
}

/// One maker's final result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MakerOutcome {
    pub cash: i64,
    pub position: i64,
    pub final_mark: i64,
    pub fills: u32,
    pub fees: i64,
    pub violations: u32,
    pub pnl: i64,
}

/// One fill, for attribution and reporting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FillRecord {
    pub maker: u32,
    pub at: Nanos,
    pub side: Side,
    pub px: Px,
    pub qty: u32,
    pub fee: i64,
    /// True value at the fill's step.
    pub fair_at_fill: f64,
    /// True value five steps after the fill's step.
    pub fair_after5: f64,
}

/// The output of one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunLog {
    pub outcomes: Vec<MakerOutcome>,
    pub fills: Vec<FillRecord>,
    /// Maker 0 mark-to-market equity per step.
    pub equity: Vec<i64>,
    pub events_processed: u64,
}

/// One step of the maker-0 trace: everything the replay needs except fills.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceStep {
    /// The hidden true value at this step.
    pub true_value: f64,
    /// Public best bid at the end of the step, in ticks.
    pub best_bid: Option<i64>,
    /// Public best ask at the end of the step, in ticks.
    pub best_ask: Option<i64>,
    /// Maker 0's own best resting bid, in ticks.
    pub own_bid: Option<i64>,
    /// Maker 0's own best resting ask, in ticks.
    pub own_ask: Option<i64>,
    /// Top five bid levels, best first: `(price, quantity)`.
    pub bid_depth: Vec<(i64, u32)>,
    /// Top five ask levels, best first: `(price, quantity)`.
    pub ask_depth: Vec<(i64, u32)>,
    /// Prices where maker 0 has a resting bid (all of them, not just the top).
    pub own_bids: Vec<i64>,
    /// Prices where maker 0 has a resting ask.
    pub own_asks: Vec<i64>,
    /// Maker 0's position, in lots.
    pub position: i64,
    /// Maker 0's mark-to-market equity: `cash + position * round(true) - fees`.
    pub equity: i64,
}

/// Maker 0's side of one fill, for replay markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceFill {
    pub step: u32,
    pub side: Side,
    pub px: i64,
    pub qty: u32,
}

/// An optional, replay-oriented transcript of one run. Empty unless produced
/// by [`run_traced`]; it never changes the run itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    pub steps: Vec<TraceStep>,
    pub fills: Vec<TraceFill>,
    /// Steps at which expert weights were sampled.
    pub weight_steps: Vec<u32>,
    /// Expert weights in portfolio order, one row per `weight_steps` entry.
    pub weights: Vec<Vec<f64>>,
}

/// One match, recorded for the conservation audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditTrade {
    pub step: u32,
    pub maker: u32,
    pub taker: u32,
    pub px: Px,
    pub qty: u32,
    pub aggressor: Side,
}

/// A run plus the simulator's own ledger, for invariants and reporting.
#[derive(Debug, Clone, PartialEq)]
pub struct Audit {
    /// Net cash per participant. Sums to zero when fees are excluded (the
    /// ledger never books fees here; see [`Audit::fees`]).
    pub cash: BTreeMap<u32, i64>,
    /// Net position per participant, in lots. Sums to zero.
    pub position: BTreeMap<u32, i64>,
    /// Fees paid per participant, positive means paid.
    pub fees: BTreeMap<u32, i64>,
    /// Every match, both sides, in delivery order.
    pub trades: Vec<AuditTrade>,
    /// Top of book at the end of every step.
    pub tops: Vec<BookView>,
    /// The exact value path the run used.
    pub value: ValuePath,
}

impl Audit {
    /// Total cash over every participant. Zero when fees are excluded.
    pub fn cash_total(&self) -> i64 {
        self.cash.values().copied().sum()
    }

    /// Total position over every participant, in lots. Always zero.
    pub fn position_total(&self) -> i64 {
        self.position.values().copied().sum()
    }
}

/// A per-participant RNG stream, independent of every other participant.
pub fn participant_rng(seed: u64, participant: u32) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(seed ^ u64::from(participant).wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

/// A book action queued for delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BookAction {
    Submit {
        id: u64,
        side: Side,
        px: Px,
        qty: Qty,
        tif: Tif,
        post_only: bool,
    },
    Cancel {
        id: u64,
    },
    CancelAll,
}

/// A pending delivery.
#[derive(Debug, Clone)]
enum Delivery {
    ToMaker { maker: u32, event: Event },
    ToBook { owner: u32, action: BookAction },
}

/// A heap entry. Ordering uses `(deliver_at, sequence)` only; the delivery
/// itself is not part of the comparison.
#[derive(Debug, Clone)]
struct Pending {
    at: u64,
    sequence: u64,
    delivery: Delivery,
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at && self.sequence == other.sequence
    }
}

impl Eq for Pending {}

impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Pending {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.at, self.sequence).cmp(&(other.at, other.sequence))
    }
}

/// A maker and the simulator-independent fill counter.
struct MakerState {
    agent: Agent,
    fills: u32,
}

/// One resting order as the simulator tracks it, with the stock fields the
/// trace needs. `qty` is the remaining quantity in lots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveOrder {
    qty: u32,
    px: Px,
    side: Side,
}

/// Integer cash, position, and fees per participant.
#[derive(Debug, Clone, Default)]
struct Ledger {
    cash: BTreeMap<u32, i64>,
    position: BTreeMap<u32, i64>,
    fees: BTreeMap<u32, i64>,
}

impl Ledger {
    fn touch(&mut self, participant: u32) {
        self.cash.entry(participant).or_insert(0);
        self.position.entry(participant).or_insert(0);
        self.fees.entry(participant).or_insert(0);
    }

    fn add_cash(&mut self, participant: u32, amount: i64) {
        *self.cash.entry(participant).or_insert(0) += amount;
    }

    fn add_position(&mut self, participant: u32, lots: i64) {
        *self.position.entry(participant).or_insert(0) += lots;
    }

    fn add_fee(&mut self, participant: u32, fee: i64) {
        *self.fees.entry(participant).or_insert(0) += fee;
    }

    fn cash(&self, participant: u32) -> i64 {
        self.cash.get(&participant).copied().unwrap_or(0)
    }

    fn position(&self, participant: u32) -> i64 {
        self.position.get(&participant).copied().unwrap_or(0)
    }

    fn fees(&self, participant: u32) -> i64 {
        self.fees.get(&participant).copied().unwrap_or(0)
    }
}

/// One run's mutable state.
struct Sim<'a> {
    spec: &'a MarketSpec,
    book: Book,
    ledger: Ledger,
    /// Live orders keyed by `(owner, book id)`.
    live: BTreeMap<(u32, u64), LiveOrder>,
    makers: Vec<MakerState>,
    heap: BinaryHeap<Reverse<Pending>>,
    sequence: u64,
    next_adversary_id: u64,
    fills: Vec<FillRecord>,
    trades: Vec<AuditTrade>,
    tops: Vec<BookView>,
    equity: Vec<i64>,
    events_processed: u64,
}

impl<'a> Sim<'a> {
    fn new(spec: &'a MarketSpec) -> Self {
        let makers = spec
            .makers
            .iter()
            .map(|cfg: &AgentConfig| MakerState {
                agent: Agent::new(cfg.clone()),
                fills: 0,
            })
            .collect();
        Self {
            spec,
            book: Book::new(),
            ledger: Ledger::default(),
            live: BTreeMap::new(),
            makers,
            heap: BinaryHeap::new(),
            sequence: 0,
            next_adversary_id: 1,
            fills: Vec::new(),
            trades: Vec::new(),
            tops: Vec::new(),
            equity: Vec::new(),
            events_processed: 0,
        }
    }

    fn push(&mut self, at: u64, delivery: Delivery) {
        self.sequence = self.sequence.saturating_add(1);
        self.heap.push(Reverse(Pending {
            at,
            sequence: self.sequence,
            delivery,
        }));
    }

    fn maker_latency(&self, maker: u32) -> u64 {
        if maker == 0 {
            self.spec.our_latency_ns
        } else {
            self.spec.rival_latency_ns
        }
    }

    /// The maker index behind a participant id, if it is one of ours.
    fn maker_index(&self, participant: u32) -> Option<usize> {
        if participant >= ADVERSARY_ID_BASE {
            return None;
        }
        let index = participant as usize;
        (index < self.makers.len()).then_some(index)
    }

    /// A maker's one-way latency, or zero for a participant that never gets a
    /// response (an adversary).
    fn latency_for(&self, participant: u32) -> u64 {
        self.maker_index(participant)
            .map_or(0, |index| self.maker_latency(index as u32))
    }

    /// Deliver an event built from the actual delivery time to every maker.
    fn broadcast<F>(&mut self, now: u64, make: F)
    where
        F: Fn(u64) -> Event,
    {
        for maker in 0..self.makers.len() {
            let maker = maker as u32;
            let at = now.saturating_add(self.maker_latency(maker));
            self.push(
                at,
                Delivery::ToMaker {
                    maker,
                    event: make(at),
                },
            );
        }
    }

    /// Broadcast the current top of book when it differs from `before`.
    fn broadcast_book_if_changed(&mut self, now: u64, before: BookView) {
        let after = self.book.view();
        if after != before {
            self.broadcast(now, move |at| Event::Book {
                at: Nanos(at),
                view: after,
            });
        }
    }

    fn handle_to_maker(&mut self, now: u64, maker: u32, event: Event) {
        self.events_processed = self.events_processed.saturating_add(1);
        let latency = self.maker_latency(maker);
        let mut approved: Vec<Approved> = Vec::new();
        self.makers[maker as usize]
            .agent
            .on_event(&event, &mut approved);
        for command in approved {
            let action = match command.into_command() {
                Command::Place {
                    id,
                    side,
                    px,
                    qty,
                    post_only,
                } => BookAction::Submit {
                    id: id.0,
                    side,
                    px,
                    qty,
                    tif: Tif::Gtc,
                    post_only,
                },
                Command::Cancel { id } => BookAction::Cancel { id: id.0 },
            };
            self.push(
                now.saturating_add(latency),
                Delivery::ToBook {
                    owner: maker,
                    action,
                },
            );
        }
    }

    fn handle_to_book(
        &mut self,
        now: u64,
        owner: u32,
        action: BookAction,
        step: u32,
        oracle: &Oracle<'_>,
    ) {
        match action {
            BookAction::Submit {
                id,
                side,
                px,
                qty,
                tif,
                post_only,
            } => self.submit(
                now,
                step,
                OrderRequest {
                    owner: ParticipantId(owner),
                    id,
                    side,
                    px,
                    qty,
                    tif,
                    post_only,
                },
                oracle,
            ),
            BookAction::Cancel { id } => {
                let before = self.book.view();
                let cancelled = self.book.cancel(ParticipantId(owner), id);
                self.live.remove(&(owner, id));
                if self.maker_index(owner).is_some() {
                    let at = now.saturating_add(self.latency_for(owner));
                    let event = match cancelled {
                        Some(_) => Event::CancelAck {
                            at: Nanos(at),
                            id: OrderId(id),
                        },
                        None => Event::Reject {
                            at: Nanos(at),
                            id: OrderId(id),
                            reason: RejectReason::TooLateToCancel,
                        },
                    };
                    self.push(
                        at,
                        Delivery::ToMaker {
                            maker: owner,
                            event,
                        },
                    );
                }
                self.broadcast_book_if_changed(now, before);
            }
            BookAction::CancelAll => {
                let before = self.book.view();
                let ids: Vec<u64> = self
                    .live
                    .range((owner, 0)..=(owner, u64::MAX))
                    .map(|(&(_, id), _)| id)
                    .collect();
                for id in ids {
                    self.book.cancel(ParticipantId(owner), id);
                    self.live.remove(&(owner, id));
                }
                self.broadcast_book_if_changed(now, before);
            }
        }
    }

    fn submit(&mut self, now: u64, step: u32, request: OrderRequest, oracle: &Oracle<'_>) {
        let owner = request.owner.0;
        let id = request.id;
        let side = request.side;
        let px = request.px;
        let before = self.book.view();
        let result = self.book.submit(request);

        if self.maker_index(owner).is_some() {
            let at = now.saturating_add(self.latency_for(owner));
            if let Some(reason) = result.rejected {
                self.push(
                    at,
                    Delivery::ToMaker {
                        maker: owner,
                        event: Event::Reject {
                            at: Nanos(at),
                            id: OrderId(id),
                            reason,
                        },
                    },
                );
            } else {
                // Ack first, then the fills that made this maker the taker.
                self.push(
                    at,
                    Delivery::ToMaker {
                        maker: owner,
                        event: Event::Ack {
                            at: Nanos(at),
                            id: OrderId(id),
                        },
                    },
                );
                for fill in &result.fills {
                    if fill.taker == ParticipantId(owner) {
                        self.push(
                            at,
                            Delivery::ToMaker {
                                maker: owner,
                                event: Event::Fill {
                                    at: Nanos(at),
                                    id: OrderId(id),
                                    side,
                                    px: fill.px,
                                    qty: fill.qty,
                                },
                            },
                        );
                    }
                }
                if let Some(rested) = result.rested {
                    self.live.insert(
                        (owner, id),
                        LiveOrder {
                            qty: rested.get(),
                            px,
                            side,
                        },
                    );
                }
            }
        } else if let Some(rested) = result.rested {
            self.live.insert(
                (owner, id),
                LiveOrder {
                    qty: rested.get(),
                    px,
                    side,
                },
            );
        }

        for fill in &result.fills {
            self.apply_fill(now, step, *fill, oracle);
        }

        self.broadcast_book_if_changed(now, before);
    }

    fn apply_fill(&mut self, now: u64, step: u32, fill: MatchFill, oracle: &Oracle<'_>) {
        let lots = i64::from(fill.qty.get());
        let px = fill.px.0;
        let aggressor = fill.aggressor;
        let maker_side = aggressor.opposite();
        let maker_id = fill.maker.0;
        let taker_id = fill.taker.0;

        // Cash and position move in equal and opposite directions: a buyer
        // (sign +1) pays px * lots and gains lots; a seller the reverse. The
        // sign comes from each side, not from who is maker or taker.
        self.ledger
            .add_cash(maker_id, -(maker_side.sign() * px * lots));
        self.ledger.add_position(maker_id, maker_side.sign() * lots);
        self.ledger
            .add_cash(taker_id, -(aggressor.sign() * px * lots));
        self.ledger.add_position(taker_id, aggressor.sign() * lots);

        self.consume_live(maker_id, fill.maker_order, fill.qty.get());

        self.trades.push(AuditTrade {
            step,
            maker: maker_id,
            taker: taker_id,
            px: fill.px,
            qty: fill.qty.get(),
            aggressor,
        });

        let fair_at_fill = oracle.value(step);
        let fair_after5 = oracle.value(step.saturating_add(5));

        if self.maker_index(maker_id).is_some() {
            let fee = self.spec.maker_fee_ticks.saturating_mul(lots);
            self.ledger.add_fee(maker_id, fee);
            if let Some(index) = self.maker_index(maker_id) {
                self.makers[index].fills = self.makers[index].fills.saturating_add(1);
            }
            self.fills.push(FillRecord {
                maker: maker_id,
                at: Nanos(now),
                side: maker_side,
                px: fill.px,
                qty: fill.qty.get(),
                fee,
                fair_at_fill,
                fair_after5,
            });
            let at = now.saturating_add(self.maker_latency(maker_id));
            self.push(
                at,
                Delivery::ToMaker {
                    maker: maker_id,
                    event: Event::Fill {
                        at: Nanos(at),
                        id: OrderId(fill.maker_order),
                        side: maker_side,
                        px: fill.px,
                        qty: fill.qty,
                    },
                },
            );
        }

        if self.maker_index(taker_id).is_some() {
            let fee = self.spec.taker_fee_ticks.saturating_mul(lots);
            self.ledger.add_fee(taker_id, fee);
            if let Some(index) = self.maker_index(taker_id) {
                self.makers[index].fills = self.makers[index].fills.saturating_add(1);
            }
            self.fills.push(FillRecord {
                maker: taker_id,
                at: Nanos(now),
                side: aggressor,
                px: fill.px,
                qty: fill.qty.get(),
                fee,
                fair_at_fill,
                fair_after5,
            });
        }

        let trade = TapeTrade {
            px: fill.px,
            qty: fill.qty,
            aggressor,
        };
        self.broadcast(now, move |at| Event::Trade {
            at: Nanos(at),
            trade,
        });
    }

    fn consume_live(&mut self, owner: u32, id: u64, qty: u32) {
        let key = (owner, id);
        if let Some(order) = self.live.get_mut(&key) {
            order.qty = order.qty.saturating_sub(qty);
            if order.qty == 0 {
                self.live.remove(&key);
            }
        }
    }

    /// Maker 0's best resting bid and ask, in ticks.
    fn own_best(&self) -> (Option<i64>, Option<i64>) {
        let mut bid: Option<i64> = None;
        let mut ask: Option<i64> = None;
        for (&(owner, _), order) in &self.live {
            if owner != 0 || order.qty == 0 {
                continue;
            }
            match order.side {
                Side::Bid => {
                    bid = Some(bid.map_or(order.px.0, |current| current.max(order.px.0)));
                }
                Side::Ask => {
                    ask = Some(ask.map_or(order.px.0, |current| current.min(order.px.0)));
                }
            }
        }
        (bid, ask)
    }

    /// Prices where maker 0 has any resting order, per side.
    fn own_levels(&self) -> (Vec<i64>, Vec<i64>) {
        let mut bids: BTreeMap<i64, u32> = BTreeMap::new();
        let mut asks: BTreeMap<i64, u32> = BTreeMap::new();
        for (&(owner, _), order) in &self.live {
            if owner != 0 || order.qty == 0 {
                continue;
            }
            match order.side {
                Side::Bid => {
                    let entry = bids.entry(order.px.0).or_insert(0);
                    *entry = entry.saturating_add(order.qty);
                }
                Side::Ask => {
                    let entry = asks.entry(order.px.0).or_insert(0);
                    *entry = entry.saturating_add(order.qty);
                }
            }
        }
        (bids.into_keys().collect(), asks.into_keys().collect())
    }

    fn step_adversaries(
        &mut self,
        step: u32,
        t: u64,
        oracle: &Oracle<'_>,
        states: &mut [AdversaryState],
    ) {
        let view = self.book.view();
        for (index, state) in states.iter_mut().enumerate() {
            let owner = adversary_participant(index);
            let latency = state.latency_ns();
            let mut actions: Vec<AdvAction> = Vec::new();
            state.act(step, oracle, &view, &mut actions);
            for action in actions {
                let action = match action {
                    AdvAction::Submit {
                        side,
                        px,
                        qty,
                        tif,
                        post_only,
                    } => {
                        let id = self.next_adversary_id;
                        self.next_adversary_id = self.next_adversary_id.saturating_add(1);
                        BookAction::Submit {
                            id,
                            side,
                            px,
                            qty,
                            tif,
                            post_only,
                        }
                    }
                    AdvAction::CancelAll => BookAction::CancelAll,
                };
                self.push(
                    t.saturating_add(latency),
                    Delivery::ToBook { owner, action },
                );
            }
        }
    }
}

/// Run one market to completion.
pub fn run(spec: &MarketSpec) -> RunLog {
    run_inner(spec, None, None).0
}

/// Run one market and return its log together with the simulator's ledger.
pub fn run_with_audit(spec: &MarketSpec) -> (RunLog, Audit) {
    run_inner(spec, None, None)
}

/// Run one market and also return every event delivered to maker 0, in
/// delivery order. Behaviour and the returned log are identical to [`run`];
/// recording only clones the events on the maker-0 path.
pub fn run_recording(spec: &MarketSpec) -> (RunLog, Vec<Event>) {
    let mut recorded = Vec::new();
    let (log, _audit) = run_inner(spec, Some(&mut recorded), None);
    (log, recorded)
}

/// Every this many steps, sample the Hedge learner's weights for the trace.
const WEIGHT_SAMPLE_STRIDE: u32 = 10;

/// Run one market and return its log together with a replay [`Trace`] of
/// maker 0. The trace is observational: the returned log is identical to
/// [`run`]'s, because the extra bookkeeping never feeds back into the agent.
pub fn run_traced(spec: &MarketSpec) -> (RunLog, Trace) {
    let mut trace = Trace::default();
    let (log, _audit) = run_inner(spec, None, Some(&mut trace));
    let step_ns = spec.step_ns.max(1);
    trace.fills = log
        .fills
        .iter()
        .filter(|fill| fill.maker == 0)
        .map(|fill| TraceFill {
            step: u32::try_from(fill.at.0 / step_ns).unwrap_or(u32::MAX),
            side: fill.side,
            px: fill.px.0,
            qty: fill.qty,
        })
        .collect();
    (log, trace)
}

fn run_inner(
    spec: &MarketSpec,
    mut recorder: Option<&mut Vec<Event>>,
    mut tracer: Option<&mut Trace>,
) -> (RunLog, Audit) {
    let value = ValuePath::generate(
        &spec.value,
        &mut participant_rng(spec.seed, VALUE_PARTICIPANT),
    );
    let oracle = Oracle::new(&value);

    let mut states: Vec<AdversaryState> = spec
        .adversaries
        .iter()
        .enumerate()
        .map(|(index, params)| {
            AdversaryState::new(
                *params,
                participant_rng(spec.seed, adversary_participant(index)),
            )
        })
        .collect();

    let mut sim = Sim::new(spec);
    for maker in 0..sim.makers.len() {
        sim.ledger.touch(maker as u32);
    }
    for index in 0..states.len() {
        sim.ledger.touch(adversary_participant(index));
    }

    for step in 0..spec.steps {
        let t = u64::from(step).saturating_mul(spec.step_ns);

        // 1. Regime switches reach every informed adversary.
        for &(at_step, rate) in &spec.informed_schedule {
            if at_step == step {
                for state in &mut states {
                    state.set_informed_rate(rate);
                }
            }
        }

        // 2. Adversaries wake, in index order.
        sim.step_adversaries(step, t, &oracle, &mut states);

        // 3. Timers reach every maker at t, with no latency.
        for maker in 0..sim.makers.len() {
            sim.push(
                t,
                Delivery::ToMaker {
                    maker: maker as u32,
                    event: Event::Timer { at: Nanos(t) },
                },
            );
        }

        // 4. Process everything that lands strictly inside this step.
        let horizon = t.saturating_add(spec.step_ns);
        while let Some(Reverse(pending)) = sim.heap.pop() {
            if pending.at >= horizon {
                sim.heap.push(Reverse(pending));
                break;
            }
            let now = pending.at;
            match pending.delivery {
                Delivery::ToMaker { maker, event } => {
                    if maker == 0
                        && let Some(buffer) = recorder.as_mut()
                    {
                        buffer.push(event.clone());
                    }
                    sim.handle_to_maker(now, maker, event);
                }
                Delivery::ToBook { owner, action } => {
                    sim.handle_to_book(now, owner, action, step, &oracle);
                }
            }
        }

        // 5. Mark maker 0's equity to the true value.
        let mark = oracle.value(step).round() as i64;
        let equity = sim.ledger.cash(0) + sim.ledger.position(0) * mark - sim.ledger.fees(0);
        if !sim.makers.is_empty() {
            sim.equity.push(equity);
        }
        let view = sim.book.view();
        sim.tops.push(view);
        if let Some(trace) = tracer.as_mut() {
            let (own_bid, own_ask) = sim.own_best();
            let (own_bids, own_asks) = sim.own_levels();
            let bid_depth = sim
                .book
                .depth(Side::Bid)
                .into_iter()
                .take(5)
                .map(|level| (level.px.0, level.qty))
                .collect();
            let ask_depth = sim
                .book
                .depth(Side::Ask)
                .into_iter()
                .take(5)
                .map(|level| (level.px.0, level.qty))
                .collect();
            trace.steps.push(TraceStep {
                true_value: oracle.value(step),
                best_bid: view.bid.map(|level| level.px.0),
                best_ask: view.ask.map(|level| level.px.0),
                own_bid,
                own_ask,
                bid_depth,
                ask_depth,
                own_bids,
                own_asks,
                position: sim.ledger.position(0),
                equity,
            });
            if step % WEIGHT_SAMPLE_STRIDE == 0
                && let Some(maker) = sim.makers.first()
            {
                trace.weight_steps.push(step);
                trace.weights.push(maker.agent.learner().weights().to_vec());
            }
        }
    }

    let last_step = spec.steps.saturating_sub(1);
    let final_mark = oracle.value(last_step).round() as i64;

    let outcomes = (0..sim.makers.len())
        .map(|maker| {
            let maker = maker as u32;
            let cash = sim.ledger.cash(maker);
            let position = sim.ledger.position(maker);
            let fees = sim.ledger.fees(maker);
            MakerOutcome {
                cash,
                position,
                final_mark,
                fills: sim.makers[maker as usize].fills,
                fees,
                violations: sim.makers[maker as usize].agent.oms().violations().len() as u32,
                pnl: cash + position * final_mark - fees,
            }
        })
        .collect();

    let log = RunLog {
        outcomes,
        fills: sim.fills,
        equity: sim.equity,
        events_processed: sim.events_processed,
    };
    let audit = Audit {
        cash: sim.ledger.cash,
        position: sim.ledger.position,
        fees: sim.ledger.fees,
        trades: sim.trades,
        tops: sim.tops,
        value,
    };
    (log, audit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn participant_ids_do_not_overlap() {
        assert_eq!(adversary_participant(0), ADVERSARY_ID_BASE);
        assert_eq!(adversary_participant(3), ADVERSARY_ID_BASE + 3);
        assert!(adversary_participant(0) > VALUE_PARTICIPANT);
    }

    #[test]
    fn pending_orders_by_delivery_time_then_sequence() {
        let mut heap = BinaryHeap::new();
        for (at, sequence) in [(5_u64, 2_u64), (3, 9), (5, 1)] {
            heap.push(Reverse(Pending {
                at,
                sequence,
                delivery: Delivery::ToBook {
                    owner: 0,
                    action: BookAction::CancelAll,
                },
            }));
        }
        let mut order = Vec::new();
        while let Some(Reverse(pending)) = heap.pop() {
            order.push((pending.at, pending.sequence));
        }
        assert_eq!(order, vec![(3, 9), (5, 1), (5, 2)]);
    }
}
