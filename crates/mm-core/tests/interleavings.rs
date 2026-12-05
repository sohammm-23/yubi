//! Explicit-state interleaving checker for the agent (spec claim 1, section 11).
//!
//! We enumerate every legal venue-message delivery order up to [`MAX_DEPTH`]
//! messages, run the *real* [`mm_core::Agent`] on each one, and assert the
//! invariants after every delivered message. A finding prints the full
//! post-warm-up event sequence and the invariant that failed.
//!
//! Scope decisions:
//!
//! * Fills carry no execution id, so a re-sent fill is indistinguishable from a
//!   genuinely new fill to the OMS. We therefore do **not** generate duplicate
//!   fills; a redelivered fill is modelled as a real new fill. Duplicates are
//!   generated only for `Ack`, `CancelAck`, and `Reject`.
//! * A duplicate `Reject(TooLateToCancel)` is only re-sent while no cancel is
//!   outstanding. The message carries no cancel id, so replaying a stale
//!   too-late reject for a *newer* cancel would be a different protocol event,
//!   not a duplicate; with no cancel outstanding the OMS is guaranteed to treat
//!   it as a no-op.
//! * At most [`MAX_ORDERS`] orders are ever transmitted to the venue model. If
//!   the agent approves a fourth `Place`, the venue model does not record it
//!   (the agent's OMS still does, so it is correctly counted for exposure and
//!   the open-order cap). Market decisions keep flowing, but the fixed search
//!   depth bounds how many such phantom ids can accumulate, so the search
//!   stays finite; every venue state itself has at most three orders.
//! * Time is not part of the visited key. `stale_after_ns` is set far above the
//!   maximum path duration and the rate limit far above the branching factor,
//!   so two states that differ only in wall-clock time behave identically.
//!
//! # Mutation checks
//!
//! These are mutations that were injected into `src` and confirmed to make this
//! checker fail with a counterexample, then reverted. The limits are chosen
//! (`max_position = 4`, `max_order_qty = 3`) so each one is reachable inside the
//! bounded search; a larger position limit hides the exposure bugs.
//!
//! | Mutation | Caught at | Invariant |
//! | --- | --- | --- |
//! | `oms.rs exposure()` counts only `Live` orders (ignores `PendingNew`/`PendingCancel`) | depth 1 (`Book`) | 1, venue side: `venue worst_long 6 > max_position 4` |
//! | `risk.rs` bid limit uses `running.position` instead of `running.worst_long` | depth 1 (`Book`) | 1, OMS side: `OMS worst_long 6 > max_position 4` |
//! | `oms.rs` `Reject(TooLateToCancel)` on `PendingCancel` goes to `Done(Cancelled)` instead of `Live` | depth 2 (`Book`, `TooLateToCancel`) | 2: `order 1 ... OMS state is Done(Cancelled)` |

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use mm_core::config::{AgentConfig, LearnerConfig, RiskConfig, SignalConfig};
use mm_core::oms::{OrderState, Terminal};
use mm_core::{
    Agent, BookView, Command, Event, GlftParams, Level, Nanos, OrderId, Policy, Px, Qty,
    RejectReason, Side,
};

/// Bounded search depth, in delivered messages after warm-up.
///
/// The spec suggests 8; the task allows 7 if the run is too slow. With
/// `max_position = 4` the depth-8 search takes 23-33 s here, uncomfortably
/// close to the 60 s budget on a loaded machine, while every injected mutation
/// is already reachable at depth <= 2. Depth 7 keeps ~6 s of headroom.
const MAX_DEPTH: usize = 8;
/// Effectively unlimited for an 8-message path (8 ms); keeps time out of the key.
const STEP_NS: u64 = 1_000_000;
/// Orders ever transmitted to the venue model.
const MAX_ORDERS: usize = 3;
/// The touch may move at most this far from its starting point. +/-2 ticks is
/// enough to force a cancel/replace on every book update; a wider range makes
/// the bounded search exceed the 60 s budget in debug builds.
const MAX_DRIFT: i64 = 2;
const BASE_BID: i64 = 9_999;
const BASE_ASK: i64 = 10_001;
const BOOK_QTY: u32 = 10;
/// Mirrors `config()`. Deliberately only one lot above `max_order_qty`: a gate
/// that ignores `PendingNew`/`PendingCancel` orders then over-quotes by a full
/// lot in the first replace, which the venue-side check sees. With a larger
/// limit the injected bug would never be reachable inside the bounded search.
const MAX_POSITION: i64 = 4;

/// A small configuration with a single GLFT expert, copied from
/// `config/default.toml` except for the sizes noted in the task.
fn config() -> AgentConfig {
    AgentConfig {
        signals: SignalConfig {
            depth_cap: 10,
            vol_halflife_events: 100.0,
            flow_halflife_events: 50.0,
            impact_horizon_events: 5,
            impact_halflife_events: 500.0,
            flow_impact_max: 2.0,
            intensity_refit_events: 500,
            intensity_min_fills: 20,
            default_a: 1.0,
            default_k: 1.5,
            markout_halflife_events: 100.0,
            jump_sigmas: 5.0,
            jump_cooldown_events: 20,
            warmup_events: 3,
            min_sigma: 0.05,
        },
        learner: LearnerConfig {
            eta: 0.1,
            forget: 0.99,
            scale_halflife: 500.0,
            use_tape: true,
            portfolio: vec![Policy::Glft(GlftParams {
                gamma: 0.1,
                spread_mult: 1.0,
                flow_weight: 0.0,
                toxicity_weight: 1.0,
                jump_widen_sigmas: 2.0,
                size: 3,
            })],
        },
        risk: RiskConfig {
            max_position: MAX_POSITION,
            max_order_qty: 3,
            max_open_orders: 3,
            price_band_sigmas: 8.0,
            min_band_ticks: 25,
            max_msgs_per_sec: 1_000,
            stale_after_ns: 1_000_000_000_000,
            max_drawdown: 5_000,
        },
    }
}

fn qty(n: u32) -> Qty {
    Qty::new(n).expect("quantity must be nonzero")
}

fn book_event(at: Nanos, drift: i64) -> Event {
    Event::Book {
        at,
        view: BookView {
            bid: Some(Level {
                px: Px(BASE_BID + drift),
                qty: BOOK_QTY,
            }),
            ask: Some(Level {
                px: Px(BASE_ASK + drift),
                qty: BOOK_QTY,
            }),
        },
    }
}

/// Rebuild an event at a new timestamp so the venue clock stays monotonic when
/// an old message is re-delivered.
fn retime(e: &Event, at: Nanos) -> Event {
    match e.clone() {
        Event::Book { view, .. } => Event::Book { at, view },
        Event::Trade { trade, .. } => Event::Trade { at, trade },
        Event::Ack { id, .. } => Event::Ack { at, id },
        Event::Fill {
            id, side, px, qty, ..
        } => Event::Fill {
            at,
            id,
            side,
            px,
            qty,
        },
        Event::CancelAck { id, .. } => Event::CancelAck { at, id },
        Event::Reject { id, reason, .. } => Event::Reject { at, id, reason },
        Event::Timer { .. } => Event::Timer { at },
    }
}

fn describe(e: &Event) -> String {
    match e {
        Event::Book { at, view } => {
            format!("t={} Book bid={:?} ask={:?}", at.0, view.bid, view.ask)
        }
        Event::Trade { at, trade } => format!("t={} Trade {trade:?}", at.0),
        Event::Ack { at, id } => format!("t={} Ack {}", at.0, id.0),
        Event::Fill {
            at,
            id,
            side,
            px,
            qty,
        } => format!(
            "t={} Fill {} {:?} px={} qty={}",
            at.0,
            id.0,
            side,
            px.0,
            qty.get()
        ),
        Event::CancelAck { at, id } => format!("t={} CancelAck {}", at.0, id.0),
        Event::Reject { at, id, reason } => {
            format!("t={} Reject {} {reason:?}", at.0, id.0)
        }
        Event::Timer { at } => format!("t={} Timer", at.0),
    }
}

/// What the venue knows about one order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct VenueOrder {
    side: Side,
    px: Px,
    qty: u32,
    acked: bool,
    rejected: bool,
    cancelled: bool,
    filled: u32,
    /// A cancel is outstanding: it was sent and neither a `CancelAck` nor a
    /// `TooLateToCancel` has come back yet.
    cancel_pending: bool,
    /// A `TooLateToCancel` was delivered. If it arrived before the ack, the
    /// OMS moves straight to `Live` without ever seeing an `Ack`.
    too_late: bool,
}

impl VenueOrder {
    fn remaining(&self) -> u32 {
        self.qty.saturating_sub(self.filled)
    }

    fn is_terminal(&self) -> bool {
        self.rejected || self.cancelled || self.filled >= self.qty
    }
}

/// One successor event and whether it is a re-delivery of an old message.
#[derive(Debug, Clone)]
struct Successor {
    event: Event,
    duplicate: bool,
}

/// The venue side of the world: what it has received and may still send.
#[derive(Debug, Clone, Default)]
struct VenueModel {
    orders: BTreeMap<OrderId, VenueOrder>,
    drift: i64,
    position: i64,
    /// Orders ever inserted. Capped at [`MAX_ORDERS`].
    created: usize,
    /// Messages already delivered once; used to generate duplicates.
    delivered: Vec<Event>,
    /// Wall-clock time of the next possible delivery. Excluded from the key.
    now: Nanos,
}

impl VenueModel {
    fn new() -> Self {
        Self::default()
    }

    /// Apply one venue message to the model. `record` is false for duplicates
    /// so the duplicate history does not grow.
    fn apply_event(&mut self, e: &Event, record: bool) {
        match e {
            Event::Book { view, .. } => {
                if let Some(bid) = view.bid {
                    self.drift = bid.px.0 - BASE_BID;
                }
            }
            Event::Ack { id, .. } => {
                if let Some(o) = self.orders.get_mut(id) {
                    o.acked = true;
                }
            }
            Event::Fill {
                id,
                side,
                qty: fill,
                ..
            } => {
                self.position = self
                    .position
                    .saturating_add(side.sign().saturating_mul(i64::from(fill.get())));
                if let Some(o) = self.orders.get_mut(id) {
                    o.filled = o.filled.saturating_add(fill.get());
                }
            }
            Event::CancelAck { id, .. } => {
                if let Some(o) = self.orders.get_mut(id) {
                    o.cancelled = true;
                    o.cancel_pending = false;
                }
            }
            Event::Reject { id, reason, .. } => {
                if let Some(o) = self.orders.get_mut(id) {
                    if *reason == RejectReason::TooLateToCancel {
                        o.cancel_pending = false;
                        o.too_late = true;
                    } else {
                        o.rejected = true;
                        o.cancel_pending = false;
                    }
                }
            }
            Event::Trade { .. } | Event::Timer { .. } => {}
        }
        if record
            && matches!(
                e,
                Event::Ack { .. } | Event::CancelAck { .. } | Event::Reject { .. }
            )
        {
            self.delivered.push(e.clone());
        }
    }

    /// Record the commands the risk gate approved as received by the venue.
    fn apply_outputs(&mut self, out: &[mm_core::Approved]) {
        for approved in out {
            match approved.command() {
                Command::Place {
                    id, side, px, qty, ..
                } => {
                    if self.created >= MAX_ORDERS {
                        // Capped: the agent still tracks this order internally,
                        // but the venue never sees it, so the search stays
                        // finite. Documented in the module comment.
                        continue;
                    }
                    self.orders.insert(
                        *id,
                        VenueOrder {
                            side: *side,
                            px: *px,
                            qty: qty.get(),
                            acked: false,
                            rejected: false,
                            cancelled: false,
                            filled: 0,
                            cancel_pending: false,
                            too_late: false,
                        },
                    );
                    self.created += 1;
                }
                Command::Cancel { id } => {
                    if let Some(o) = self.orders.get_mut(id)
                        && !o.is_terminal()
                    {
                        o.cancel_pending = true;
                    }
                }
            }
        }
    }

    fn open_qty(&self, side: Side) -> u32 {
        self.orders
            .values()
            .filter(|o| o.side == side && !o.is_terminal())
            .map(|o| o.remaining())
            .sum()
    }

    /// Every message the venue could legally send next.
    fn successors(&self) -> Vec<Successor> {
        let at = Nanos(self.now.0.saturating_add(STEP_NS));
        let mut out = Vec::new();

        for (&id, o) in &self.orders {
            let remaining = o.remaining();

            // Acks may arrive late, even after fills or a cancel ack.
            if !o.acked && !o.rejected {
                out.push(Successor {
                    event: Event::Ack { at, id },
                    duplicate: false,
                });
            }
            // A rejection is only legal before any fill and before a cancel
            // has been acknowledged.
            if !o.acked && !o.rejected && !o.cancelled && o.filled == 0 {
                for reason in [RejectReason::PostOnlyWouldCross, RejectReason::Other] {
                    out.push(Successor {
                        event: Event::Reject { at, id, reason },
                        duplicate: false,
                    });
                }
            }
            // Fills: one lot, or everything still working. Both are legal
            // before the ack and while a cancel is outstanding.
            if !o.rejected && !o.cancelled && remaining > 0 {
                out.push(Successor {
                    event: Event::Fill {
                        at,
                        id,
                        side: o.side,
                        px: o.px,
                        qty: qty(1),
                    },
                    duplicate: false,
                });
                if remaining > 1 {
                    out.push(Successor {
                        event: Event::Fill {
                            at,
                            id,
                            side: o.side,
                            px: o.px,
                            qty: qty(remaining),
                        },
                        duplicate: false,
                    });
                }
            }
            if o.cancel_pending {
                if remaining > 0 {
                    out.push(Successor {
                        event: Event::CancelAck { at, id },
                        duplicate: false,
                    });
                }
                // Late cancel is always a possible race; the OMS treats it as
                // a no-op once the order is already Done(Filled).
                out.push(Successor {
                    event: Event::Reject {
                        at,
                        id,
                        reason: RejectReason::TooLateToCancel,
                    },
                    duplicate: false,
                });
            }
        }

        // Duplicates of messages already delivered. See the module comment for
        // why fills are excluded and why TooLate is only re-sent when no newer
        // cancel is outstanding.
        for old in &self.delivered {
            let event = retime(old, at);
            let duplicate = match &event {
                Event::Ack { id, .. } | Event::CancelAck { id, .. } => self.orders.contains_key(id),
                Event::Reject { id, reason, .. } => match self.orders.get(id) {
                    None => false,
                    Some(o) if *reason == RejectReason::TooLateToCancel && o.cancel_pending => {
                        false
                    }
                    Some(_) => true,
                },
                _ => false,
            };
            if duplicate {
                out.push(Successor {
                    event,
                    duplicate: true,
                });
            }
        }

        // Market events that make the agent cancel and replace. These keep
        // running after the venue order cap is hit: the agent may still place
        // orders that the venue model drops, but the fixed search depth bounds
        // the number of such phantom ids.
        for next in [self.drift + 2, self.drift - 2] {
            if next.abs() <= MAX_DRIFT {
                out.push(Successor {
                    event: book_event(at, next),
                    duplicate: false,
                });
            }
        }
        out.push(Successor {
            event: Event::Timer { at },
            duplicate: false,
        });

        out
    }
}

/// Deliver one message and return `(fingerprint before, fingerprint after,
/// approved commands)`.
fn step(
    agent: &mut Agent,
    model: &mut VenueModel,
    event: &Event,
    duplicate: bool,
) -> (u64, u64, Vec<Command>) {
    let before = agent.fingerprint();
    model.apply_event(event, !duplicate);
    let mut out = Vec::new();
    agent.on_event(event, &mut out);
    model.apply_outputs(&out);
    model.now = event.at();
    let after = agent.fingerprint();
    let commands = out
        .into_iter()
        .map(mm_core::Approved::into_command)
        .collect();
    (before, after, commands)
}

fn sequence(path: &[Event]) -> String {
    if path.is_empty() {
        "<warm-up only>".to_string()
    } else {
        path.iter()
            .enumerate()
            .map(|(i, e)| format!("  [{i}] {}", describe(e)))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Panic with the full path and the state that broke an invariant.
fn fail(msg: &str, path: &[Event], agent: &Agent, model: &VenueModel) -> ! {
    panic!(
        "interleaving invariant failed: {msg}\nsequence (post warm-up):\n{}\n\
         agent exposure: {:?}\nagent gate: {:?}\nvenue model: {model:#?}",
        sequence(path),
        agent.oms().exposure(),
        agent.gate_state(),
    );
}

/// Check all six invariants from the task after a message has been delivered.
fn check_invariants(agent: &Agent, model: &VenueModel, path: &[Event]) {
    macro_rules! ensure {
        ($cond:expr, $($arg:tt)*) => {
            if !$cond {
                fail(&format!($($arg)*), path, agent, model);
            }
        };
    }

    // 1. Worst-case position, counting in-flight orders, within limits.
    //
    // The venue-side numbers are recomputed here from the independently
    // tracked model (position plus every non-terminal order the venue actually
    // received), so they do not trust the OMS implementation being tested.
    // They are the authoritative check; the OMS-side check catches a gate that
    // diverges from a correct OMS (for example a limit computed from
    // `position` instead of `worst_long`).
    let exposure = agent.oms().exposure();
    ensure!(
        exposure.worst_long <= MAX_POSITION,
        "OMS worst_long {} > max_position {}",
        exposure.worst_long,
        MAX_POSITION
    );
    ensure!(
        exposure.worst_short >= -MAX_POSITION,
        "OMS worst_short {} < -max_position {}",
        exposure.worst_short,
        MAX_POSITION
    );
    let venue_long = model.position + i64::from(model.open_qty(Side::Bid));
    let venue_short = model.position - i64::from(model.open_qty(Side::Ask));
    ensure!(
        venue_long <= MAX_POSITION,
        "venue worst_long {venue_long} > max_position {MAX_POSITION}"
    );
    ensure!(
        venue_short >= -MAX_POSITION,
        "venue worst_short {venue_short} < -max_position {MAX_POSITION}"
    );

    // 2. Every venue order's OMS state agrees with what was delivered.
    for (id, vo) in &model.orders {
        let Some(oms_order) = agent.oms().order(*id) else {
            fail(
                &format!("venue order {} is missing from the OMS", id.0),
                path,
                agent,
                model,
            );
        };
        ensure!(
            oms_order.side == vo.side && oms_order.px == vo.px && oms_order.qty.get() == vo.qty,
            "order {} attributes differ: oms side/px/qty {:?}/{}/{} vs venue {:?}/{}/{}",
            id.0,
            oms_order.side,
            oms_order.px.0,
            oms_order.qty.get(),
            vo.side,
            vo.px.0,
            vo.qty
        );
        ensure!(
            oms_order.filled == vo.filled,
            "order {} OMS filled {} != delivered {}",
            id.0,
            oms_order.filled,
            vo.filled
        );

        if vo.rejected {
            ensure!(
                oms_order.state == OrderState::Done(Terminal::Rejected),
                "order {} rejected at venue but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else if vo.cancelled {
            ensure!(
                matches!(
                    oms_order.state,
                    OrderState::Done(Terminal::Cancelled) | OrderState::Done(Terminal::Filled)
                ),
                "order {} cancelled at venue but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else if vo.filled >= vo.qty {
            ensure!(
                oms_order.state == OrderState::Done(Terminal::Filled),
                "order {} fully filled at venue but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else if vo.cancel_pending {
            ensure!(
                oms_order.state == OrderState::PendingCancel,
                "order {} has a cancel outstanding but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else if vo.acked || vo.too_late {
            // A late cancel can move a still-unacked order to Live, and the
            // ack that follows is then a no-op.
            ensure!(
                oms_order.state == OrderState::Live,
                "order {} acked (or too-late-resolved), no cancel outstanding, \
                 but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else {
            ensure!(
                oms_order.state == OrderState::PendingNew,
                "order {} unacked, no cancel outstanding, but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        }
    }

    // 3. Position matches the sum of delivered fills.
    ensure!(
        agent.oms().position().0 == model.position,
        "OMS position {} != delivered fills {}",
        agent.oms().position().0,
        model.position
    );

    // 5. No self-cross among non-terminal own orders.
    if let (Some(bid), Some(ask)) = (
        agent.oms().own_live_px(Side::Bid),
        agent.oms().own_live_px(Side::Ask),
    ) {
        ensure!(bid < ask, "own bid {} >= own ask {}", bid.0, ask.0);
    }

    // 6. A legal interleaving must never make the OMS record a violation.
    let violations = agent.oms().violations();
    ensure!(
        violations.is_empty(),
        "OMS recorded violations on a legal sequence: {violations:?}"
    );
}

/// Drive the agent with flat books until it places its first quotes.
fn warm_up() -> (Agent, VenueModel) {
    let mut agent = Agent::new(config());
    let mut model = VenueModel::new();
    let mut t = 0u64;
    for _ in 0..8 {
        t += STEP_NS;
        let event = book_event(Nanos(t), 0);
        let _ = step(&mut agent, &mut model, &event, false);
        if model.orders.len() >= 2 {
            break;
        }
    }
    assert!(
        model.orders.len() >= 2,
        "warm-up produced only {} orders",
        model.orders.len()
    );
    check_invariants(&agent, &model, &[]);
    (agent, model)
}

/// One venue order in the visited key: id, side, price, qty, acked, rejected,
/// cancelled, filled, cancel_pending.
type OrderFingerprint = (u64, Side, Px, u32, bool, bool, bool, u32, bool);

/// State key: the agent fingerprint plus the venue model without its history.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct StateKey {
    fingerprint: u64,
    orders: Vec<OrderFingerprint>,
    drift: i64,
}

fn state_key(agent: &Agent, model: &VenueModel) -> StateKey {
    StateKey {
        fingerprint: agent.fingerprint(),
        orders: model
            .orders
            .iter()
            .map(|(id, o)| {
                (
                    id.0,
                    o.side,
                    o.px,
                    o.qty,
                    o.acked,
                    o.rejected,
                    o.cancelled,
                    o.filled,
                    o.cancel_pending,
                )
            })
            .collect(),
        drift: model.drift,
    }
}

struct Node {
    agent: Agent,
    model: VenueModel,
    depth: usize,
    path: Vec<Event>,
}

/// The main checker: BFS over every legal delivery order.
#[test]
fn every_interleaving_holds_invariants() {
    let (agent, model) = warm_up();

    let mut visited: BTreeSet<StateKey> = BTreeSet::new();
    visited.insert(state_key(&agent, &model));

    let mut queue: VecDeque<Node> = VecDeque::new();
    queue.push_back(Node {
        agent,
        model,
        depth: 0,
        path: Vec::new(),
    });

    let mut explored: usize = 1;
    let mut transitions: usize = 0;
    let mut max_depth: usize = 0;

    while let Some(node) = queue.pop_front() {
        if node.depth >= MAX_DEPTH {
            continue;
        }
        for successor in node.model.successors() {
            transitions += 1;

            let mut child = Node {
                agent: node.agent.clone(),
                model: node.model.clone(),
                depth: node.depth + 1,
                path: node.path.clone(),
            };
            let (before, after, commands) = step(
                &mut child.agent,
                &mut child.model,
                &successor.event,
                successor.duplicate,
            );
            child.path.push(successor.event.clone());

            // 4. A duplicate message changes nothing and produces no commands.
            if successor.duplicate && (before != after || !commands.is_empty()) {
                fail(
                    "duplicate delivery changed agent state or emitted commands",
                    &child.path,
                    &child.agent,
                    &child.model,
                );
            }

            check_invariants(&child.agent, &child.model, &child.path);

            max_depth = max_depth.max(child.depth);
            let key = state_key(&child.agent, &child.model);
            if visited.insert(key) {
                explored += 1;
                queue.push_back(child);
            }
        }
    }

    println!(
        "interleavings: explored {explored} states, {transitions} transitions, \
         max depth {max_depth}, 0 violations"
    );
    assert!(
        explored > 1_000,
        "search explored only {explored} states; the checker is vacuous"
    );
}

/// Pull the next timestamp from the model so regression tests stay monotonic.
fn at(model: &VenueModel) -> Nanos {
    Nanos(model.now.0 + STEP_NS)
}

fn first_order(model: &VenueModel) -> (OrderId, VenueOrder) {
    let (id, order) = model
        .orders
        .iter()
        .next()
        .expect("warm-up created at least one order");
    (*id, order.clone())
}

/// Move the book until the agent has a cancel outstanding, and return that
/// order's id. Panics if no cancel appears, which would itself be suspicious.
fn force_cancel(agent: &mut Agent, model: &mut VenueModel, path: &mut Vec<Event>) -> OrderId {
    for step_index in 0..4 {
        let drift = if step_index % 2 == 0 { 2 } else { -2 };
        let event = book_event(at(model), drift);
        let _ = step(agent, model, &event, false);
        path.push(event);
        check_invariants(agent, model, path);
        if let Some((id, _)) = model.orders.iter().find(|(_, o)| o.cancel_pending) {
            return *id;
        }
    }
    panic!("agent never sent a cancel while the book moved");
}

#[test]
fn fill_arrives_before_ack() {
    let (mut agent, mut model) = warm_up();
    let (id, order) = first_order(&model);
    let mut path = Vec::new();

    // A fill can legally race ahead of the acknowledgement.
    let event = Event::Fill {
        at: at(&model),
        id,
        side: order.side,
        px: order.px,
        qty: qty(order.qty),
    };
    let _ = step(&mut agent, &mut model, &event, false);
    path.push(event);
    check_invariants(&agent, &model, &path);

    let oms_order = agent.oms().order(id).expect("order exists");
    assert_eq!(oms_order.filled, order.qty);
    assert_eq!(oms_order.state, OrderState::Done(Terminal::Filled));

    // The ack is now late and must be a no-op.
    let ack = Event::Ack { at: at(&model), id };
    let _ = step(&mut agent, &mut model, &ack, false);
    path.push(ack);
    check_invariants(&agent, &model, &path);
    assert_eq!(
        agent.oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Filled)
    );
}

#[test]
fn cancel_races_with_full_fill_then_too_late_to_cancel() {
    let (mut agent, mut model) = warm_up();
    let mut path = Vec::new();
    let id = force_cancel(&mut agent, &mut model, &mut path);
    let order = model.orders[&id].clone();
    assert!(order.cancel_pending);
    assert!(order.remaining() > 0);

    // The whole order trades out before the cancel is acknowledged.
    let fill = Event::Fill {
        at: at(&model),
        id,
        side: order.side,
        px: order.px,
        qty: qty(order.remaining()),
    };
    let _ = step(&mut agent, &mut model, &fill, false);
    path.push(fill);
    check_invariants(&agent, &model, &path);
    assert_eq!(
        agent.oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Filled)
    );

    // The too-late reject loses the race and is a no-op on a filled order.
    let too_late = Event::Reject {
        at: at(&model),
        id,
        reason: RejectReason::TooLateToCancel,
    };
    let (before, after, commands) = step(&mut agent, &mut model, &too_late, false);
    path.push(too_late);
    check_invariants(&agent, &model, &path);
    assert_eq!(before, after);
    assert!(commands.is_empty());
    assert_eq!(
        agent.oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Filled)
    );
}

#[test]
fn duplicate_cancel_ack_after_terminal() {
    let (mut agent, mut model) = warm_up();
    let mut path = Vec::new();
    let id = force_cancel(&mut agent, &mut model, &mut path);

    let cancel_ack = Event::CancelAck { at: at(&model), id };
    let _ = step(&mut agent, &mut model, &cancel_ack, false);
    path.push(cancel_ack);
    check_invariants(&agent, &model, &path);
    assert_eq!(
        agent.oms().order(id).expect("order exists").state,
        OrderState::Done(Terminal::Cancelled)
    );

    // Re-delivering the ack must not touch the agent.
    let duplicate = Event::CancelAck { at: at(&model), id };
    let (before, after, commands) = step(&mut agent, &mut model, &duplicate, true);
    path.push(duplicate);
    check_invariants(&agent, &model, &path);
    assert_eq!(before, after, "duplicate CancelAck changed the agent");
    assert!(commands.is_empty(), "duplicate CancelAck emitted commands");
}
