//! Explicit-state interleaving checker for the agent (spec claim 1, section 11).
//!
//! We enumerate every legal venue-message delivery order up to
//! [`CheckConfig::max_depth`] messages, run the *real* [`crate::Agent`] on each
//! one, and check the invariants after every delivered message. A finding is
//! returned as a [`Counterexample`] carrying the full post-warm-up event
//! sequence and the invariant that failed; this module never prints or panics
//! on a finding.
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
//! * At most [`CheckConfig::max_orders`] orders are ever transmitted to the
//!   venue model. If the agent approves a fourth `Place`, the venue model does
//!   not record it (the agent's OMS still does, so it is correctly counted for
//!   exposure and the open-order cap). Market decisions keep flowing, but the
//!   fixed search depth bounds how many such phantom ids can accumulate, so the
//!   search stays finite; every venue state itself has at most three orders.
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

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::agent::Agent;
use crate::config::{AgentConfig, LearnerConfig, RiskConfig, SignalConfig};
use crate::domain::{BookView, Command, Event, Level, Nanos, OrderId, Px, Qty, RejectReason, Side};
use crate::oms::{OrderState, Terminal};

/// Effectively unlimited for an 8-message path (8 ms); keeps time out of the key.
const STEP_NS: u64 = 1_000_000;
const BASE_BID: i64 = 9_999;
const BASE_ASK: i64 = 10_001;
const BOOK_QTY: u32 = 10;
/// Mirrors [`checker_agent_config`]. Deliberately only one lot above
/// `max_order_qty`: a gate that ignores `PendingNew`/`PendingCancel` orders
/// then over-quotes by a full lot in the first replace, which the venue-side
/// check sees. With a larger limit the injected bug would never be reachable
/// inside the bounded search.
const MAX_POSITION: i64 = 4;

/// Knobs for [`explore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckConfig {
    /// Bounded search depth, in delivered messages after warm-up.
    pub max_depth: usize,
    /// Orders ever transmitted to the venue model.
    pub max_orders: usize,
    /// The touch may move at most this far from its starting point. +/-
    /// `max_drift_ticks` is enough to force a cancel/replace on every book
    /// update; a wider range makes the bounded search exceed the 60 s budget
    /// in debug builds.
    pub max_drift_ticks: i64,
    /// Whether to generate re-deliveries of already delivered messages.
    pub duplicates: bool,
}

impl Default for CheckConfig {
    /// The values the interleaving test has always used.
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_orders: 3,
            max_drift_ticks: 2,
            duplicates: true,
        }
    }
}

/// Summary of one [`explore`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub states: u64,
    pub transitions: u64,
    pub max_depth: usize,
    /// Empty when every invariant held. [`explore`] stops at the first
    /// violation, so this never holds more than one entry.
    pub violations: Vec<Counterexample>,
}

/// One invariant failure, with the sequence that reached it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counterexample {
    /// Short name of the invariant that failed.
    pub invariant: String,
    /// Human-readable detail (the failing values, plus the agent and venue
    /// state at the point of failure).
    pub detail: String,
    /// Post-warm-up events delivered to the agent, including the one that
    /// triggered the failure.
    pub path: Vec<Event>,
}

/// A small configuration with a single GLFT expert, copied from
/// `config/default.toml` except for the sizes noted in the task.
pub fn checker_agent_config() -> AgentConfig {
    AgentConfig {
        // The shipping quote settings, so the exhaustive search covers the
        // exact reconcile / minimum-distance / own-size-exclusion paths that
        // run in production. Only the risk sizes below differ (they are
        // shrunk so every limit violation is reachable inside the search).
        quote: crate::config::QuoteConfig {
            requote_ticks: 2,
            min_quote_ticks: 3,
            exclude_own_from_book: true,
        },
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
            max_sigma: 1e9,
            fair_clamp_ticks: 1e9,
            toxicity_long_weight: 1.0,
        },
        learner: LearnerConfig {
            eta: 0.1,
            forget: 0.99,
            scale_halflife: 500.0,
            use_tape: true,
            portfolio: vec![crate::policy::Policy::Glft(crate::policy::GlftParams {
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
            max_band_ticks: i64::MAX / 4,
        },
    }
}

/// A unit lot. One is never zero, so the fallback cannot be taken.
fn one_lot() -> Qty {
    Qty::new(1).unwrap_or(Qty::MIN)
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

/// What the venue knows about one order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct VenueOrder {
    pub side: Side,
    pub px: Px,
    pub qty: u32,
    pub acked: bool,
    pub rejected: bool,
    pub cancelled: bool,
    pub filled: u32,
    /// A cancel is outstanding: it was sent and neither a `CancelAck` nor a
    /// `TooLateToCancel` has come back yet.
    pub cancel_pending: bool,
    /// A `TooLateToCancel` was delivered. If it arrived before the ack, the
    /// OMS moves straight to `Live` without ever seeing an `Ack`.
    pub too_late: bool,
}

impl VenueOrder {
    pub fn remaining(&self) -> u32 {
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
pub struct VenueModel {
    orders: BTreeMap<OrderId, VenueOrder>,
    drift: i64,
    position: i64,
    /// Orders ever inserted. Capped at [`CheckConfig::max_orders`].
    created: usize,
    max_orders: usize,
    /// Messages already delivered once; used to generate duplicates.
    delivered: Vec<Event>,
    /// Wall-clock time of the next possible delivery. Excluded from the key.
    now: Nanos,
}

impl VenueModel {
    fn new(max_orders: usize) -> Self {
        Self {
            max_orders,
            ..Self::default()
        }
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
    fn apply_outputs(&mut self, out: &[crate::Approved]) {
        for approved in out {
            match approved.command() {
                Command::Place {
                    id, side, px, qty, ..
                } => {
                    if self.created >= self.max_orders {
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
    fn successors(&self, cfg: &CheckConfig) -> Vec<Successor> {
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
                        qty: one_lot(),
                    },
                    duplicate: false,
                });
                if remaining > 1
                    && let Some(all) = Qty::new(remaining)
                {
                    out.push(Successor {
                        event: Event::Fill {
                            at,
                            id,
                            side: o.side,
                            px: o.px,
                            qty: all,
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
        if cfg.duplicates {
            for old in &self.delivered {
                let event = retime(old, at);
                let duplicate = match &event {
                    Event::Ack { id, .. } | Event::CancelAck { id, .. } => {
                        self.orders.contains_key(id)
                    }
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
        }

        // Market events that make the agent cancel and replace. These keep
        // running after the venue order cap is hit: the agent may still place
        // orders that the venue model drops, but the fixed search depth bounds
        // the number of such phantom ids.
        for next in [self.drift + 2, self.drift - 2] {
            if next.abs() <= cfg.max_drift_ticks {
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

/// The result of delivering one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOutcome {
    /// Agent fingerprint before the message.
    pub before: u64,
    /// Agent fingerprint after the message.
    pub after: u64,
    /// Commands approved during the message.
    pub commands: Vec<Command>,
}

/// Deliver one message to the agent and venue model.
fn step(agent: &mut Agent, model: &mut VenueModel, event: &Event, duplicate: bool) -> StepOutcome {
    let before = agent.fingerprint();
    model.apply_event(event, !duplicate);
    let mut out = Vec::new();
    agent.on_event(event, &mut out);
    model.apply_outputs(&out);
    model.now = event.at();
    let after = agent.fingerprint();
    let commands = out.into_iter().map(crate::Approved::into_command).collect();
    StepOutcome {
        before,
        after,
        commands,
    }
}

fn sequence(path: &[Event]) -> String {
    if path.is_empty() {
        "<warm-up only>".to_string()
    } else {
        path.iter()
            .enumerate()
            .map(|(i, e)| format!("  [{i}] {e:?}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Build a counterexample, capturing the full sequence and the state at the
/// point of failure.
fn violation(
    invariant: &str,
    msg: &str,
    path: &[Event],
    agent: &Agent,
    model: &VenueModel,
) -> Counterexample {
    Counterexample {
        invariant: invariant.to_string(),
        detail: format!(
            "{msg}\nsequence (post warm-up):\n{}\n\
             agent exposure: {:?}\nagent gate: {:?}\nvenue model: {model:#?}",
            sequence(path),
            agent.oms().exposure(),
            agent.gate_state(),
        ),
        path: path.to_vec(),
    }
}

/// Check all six invariants from the task after a message has been delivered.
fn check_invariants(
    agent: &Agent,
    model: &VenueModel,
    path: &[Event],
) -> Result<(), Counterexample> {
    macro_rules! ensure {
        ($inv:literal, $cond:expr, $($arg:tt)*) => {
            if !$cond {
                return Err(violation($inv, &format!($($arg)*), path, agent, model));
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
        "worst-case position",
        exposure.worst_long <= MAX_POSITION,
        "OMS worst_long {} > max_position {}",
        exposure.worst_long,
        MAX_POSITION
    );
    ensure!(
        "worst-case position",
        exposure.worst_short >= -MAX_POSITION,
        "OMS worst_short {} < -max_position {}",
        exposure.worst_short,
        MAX_POSITION
    );
    let venue_long = model.position + i64::from(model.open_qty(Side::Bid));
    let venue_short = model.position - i64::from(model.open_qty(Side::Ask));
    ensure!(
        "worst-case position",
        venue_long <= MAX_POSITION,
        "venue worst_long {venue_long} > max_position {MAX_POSITION}"
    );
    ensure!(
        "worst-case position",
        venue_short >= -MAX_POSITION,
        "venue worst_short {venue_short} < -max_position {MAX_POSITION}"
    );

    // 2. Every venue order's OMS state agrees with what was delivered.
    for (id, vo) in &model.orders {
        let Some(oms_order) = agent.oms().order(*id) else {
            return Err(violation(
                "order state",
                &format!("venue order {} is missing from the OMS", id.0),
                path,
                agent,
                model,
            ));
        };
        ensure!(
            "order state",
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
            "order state",
            oms_order.filled == vo.filled,
            "order {} OMS filled {} != delivered {}",
            id.0,
            oms_order.filled,
            vo.filled
        );

        if vo.rejected {
            ensure!(
                "order state",
                oms_order.state == OrderState::Done(Terminal::Rejected),
                "order {} rejected at venue but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else if vo.cancelled {
            ensure!(
                "order state",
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
                "order state",
                oms_order.state == OrderState::Done(Terminal::Filled),
                "order {} fully filled at venue but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else if vo.cancel_pending {
            ensure!(
                "order state",
                oms_order.state == OrderState::PendingCancel,
                "order {} has a cancel outstanding but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else if vo.acked || vo.too_late {
            // A late cancel can move a still-unacked order to Live, and the
            // ack that follows is then a no-op.
            ensure!(
                "order state",
                oms_order.state == OrderState::Live,
                "order {} acked (or too-late-resolved), no cancel outstanding, \
                 but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        } else {
            ensure!(
                "order state",
                oms_order.state == OrderState::PendingNew,
                "order {} unacked, no cancel outstanding, but OMS state is {:?}",
                id.0,
                oms_order.state
            );
        }
    }

    // 3. Position matches the sum of delivered fills.
    ensure!(
        "position matches fills",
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
        ensure!(
            "self-cross",
            bid < ask,
            "own bid {} >= own ask {}",
            bid.0,
            ask.0
        );
    }

    // 6. A legal interleaving must never make the OMS record a violation.
    let violations = agent.oms().violations();
    ensure!(
        "OMS violations",
        violations.is_empty(),
        "OMS recorded violations on a legal sequence: {violations:?}"
    );

    Ok(())
}

/// Drive the agent with flat books until it places its first quotes.
fn warm_up(cfg: &CheckConfig) -> Result<(Agent, VenueModel), Counterexample> {
    let mut agent = Agent::new(checker_agent_config());
    let mut model = VenueModel::new(cfg.max_orders);
    let mut t = 0u64;
    for _ in 0..8 {
        t += STEP_NS;
        let event = book_event(Nanos(t), 0);
        let _ = step(&mut agent, &mut model, &event, false);
        if model.orders.len() >= 2 {
            break;
        }
    }
    if model.orders.len() < 2 {
        return Err(Counterexample {
            invariant: "warm-up".to_string(),
            detail: format!("warm-up produced only {} orders", model.orders.len()),
            path: Vec::new(),
        });
    }
    check_invariants(&agent, &model, &[])?;
    Ok((agent, model))
}

/// A ready-to-drive agent plus venue model, for the named regression tests.
///
/// Every message is checked against the invariants, so a hand-written race
/// gets the same treatment as the exhaustive search.
pub struct Harness {
    agent: Agent,
    model: VenueModel,
    path: Vec<Event>,
}

impl Harness {
    /// Warm the agent up and return the harness.
    pub fn warm_up(cfg: &CheckConfig) -> Result<Self, Counterexample> {
        let (agent, model) = warm_up(cfg)?;
        Ok(Self {
            agent,
            model,
            path: Vec::new(),
        })
    }

    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    pub fn path(&self) -> &[Event] {
        &self.path
    }

    /// Timestamp for the next message.
    pub fn at(&self) -> Nanos {
        Nanos(self.model.now.0 + STEP_NS)
    }

    /// The first order the venue ever received.
    pub fn first_order(&self) -> Option<(OrderId, VenueOrder)> {
        self.model
            .orders
            .iter()
            .next()
            .map(|(id, order)| (*id, order.clone()))
    }

    /// Look up one venue order.
    pub fn order(&self, id: OrderId) -> Option<&VenueOrder> {
        self.model.orders.get(&id)
    }

    /// Deliver `event`, checking the duplicate and invariant rules.
    pub fn send(&mut self, event: &Event, duplicate: bool) -> Result<StepOutcome, Counterexample> {
        let outcome = step(&mut self.agent, &mut self.model, event, duplicate);
        self.path.push(event.clone());

        // 4. A duplicate message changes nothing and produces no commands.
        if duplicate && (outcome.before != outcome.after || !outcome.commands.is_empty()) {
            return Err(violation(
                "duplicate delivery",
                "duplicate delivery changed agent state or emitted commands",
                &self.path,
                &self.agent,
                &self.model,
            ));
        }

        check_invariants(&self.agent, &self.model, &self.path)?;
        Ok(outcome)
    }

    /// Move the book until the agent has a cancel outstanding, and return that
    /// order's id. Errors if no cancel appears, which would itself be
    /// suspicious.
    pub fn force_cancel(&mut self) -> Result<OrderId, Counterexample> {
        for step_index in 0..4 {
            let drift = if step_index % 2 == 0 { 2 } else { -2 };
            let event = book_event(self.at(), drift);
            self.send(&event, false)?;
            if let Some((id, _)) = self.model.orders.iter().find(|(_, o)| o.cancel_pending) {
                return Ok(*id);
            }
        }
        Err(Counterexample {
            invariant: "cancel setup".to_string(),
            detail: "agent never sent a cancel while the book moved".to_string(),
            path: self.path.clone(),
        })
    }

    /// Deliver a sequence of non-duplicate messages.
    pub fn run_sequence(&mut self, events: &[Event]) -> Result<(), Counterexample> {
        for event in events {
            self.send(event, false)?;
        }
        Ok(())
    }
}

/// Warm up and replay `events` as non-duplicate messages, checking every
/// invariant. Handy for turning a found race into a named regression test.
pub fn run_sequence(events: &[Event]) -> Result<(), Counterexample> {
    let mut harness = Harness::warm_up(&CheckConfig::default())?;
    harness.run_sequence(events)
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
///
/// Stops at the first invariant failure and returns it in
/// [`CheckReport::violations`].
pub fn explore(cfg: &CheckConfig) -> CheckReport {
    let mut report = CheckReport {
        states: 1,
        transitions: 0,
        max_depth: 0,
        violations: Vec::new(),
    };

    let (agent, model) = match warm_up(cfg) {
        Ok(pair) => pair,
        Err(cx) => {
            report.violations.push(cx);
            return report;
        }
    };

    let mut visited: BTreeSet<StateKey> = BTreeSet::new();
    visited.insert(state_key(&agent, &model));

    let mut queue: VecDeque<Node> = VecDeque::new();
    queue.push_back(Node {
        agent,
        model,
        depth: 0,
        path: Vec::new(),
    });

    while let Some(node) = queue.pop_front() {
        if node.depth >= cfg.max_depth {
            continue;
        }
        for successor in node.model.successors(cfg) {
            report.transitions += 1;

            let mut child = Node {
                agent: node.agent.clone(),
                model: node.model.clone(),
                depth: node.depth + 1,
                path: node.path.clone(),
            };
            let outcome = step(
                &mut child.agent,
                &mut child.model,
                &successor.event,
                successor.duplicate,
            );
            child.path.push(successor.event.clone());

            // 4. A duplicate message changes nothing and produces no commands.
            if successor.duplicate
                && (outcome.before != outcome.after || !outcome.commands.is_empty())
            {
                report.violations.push(violation(
                    "duplicate delivery",
                    "duplicate delivery changed agent state or emitted commands",
                    &child.path,
                    &child.agent,
                    &child.model,
                ));
                return report;
            }

            if let Err(cx) = check_invariants(&child.agent, &child.model, &child.path) {
                report.violations.push(cx);
                return report;
            }

            report.max_depth = report.max_depth.max(child.depth);
            let key = state_key(&child.agent, &child.model);
            if visited.insert(key) {
                report.states += 1;
                queue.push_back(child);
            }
        }
    }

    report
}
