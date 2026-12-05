//! Adversarial flow generators. Only adversaries receive an oracle.
//!
//! Every configured [`Adversary`] is wrapped in an [`AdversaryState`], which
//! owns that participant's private `ChaCha8Rng` stream and any memory it needs
//! between steps (a live spoof, a flow-manipulation campaign). All randomness a
//! generator consumes comes from its own stream, so adding, removing, or
//! reordering another participant never shifts these draws.
//!
//! Adversaries act once per step against a snapshot of the book and, for the
//! informed flow, an [`Oracle`] over the future true value. They submit
//! aggressive orders at the touch or rest passive ladders; the market loop owns
//! latency, id assignment, and matching.

use std::num::NonZeroU32;

use mm_core::domain::{BookView, Px, Qty, Side};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::book::Tif;
use crate::dist::{bernoulli, exponential, poisson};
use crate::value::Oracle;

/// An action chosen by an adversary for this step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvAction {
    Submit {
        side: Side,
        px: Px,
        qty: Qty,
        tif: Tif,
        post_only: bool,
    },
    /// Cancel every order this participant still has resting.
    CancelAll,
}

/// Rests a ladder around the true value with a lag and a wide spread.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundParams {
    pub levels: u32,
    pub size: u32,
    pub spread_ticks: i64,
    pub lag_steps: u32,
    pub refresh_steps: u32,
}

/// Poisson arrivals taking at the value plus an exponential distance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoiseParams {
    pub rate: f64,
    pub size: u32,
    pub distance_ticks: f64,
}

/// Sees the value `horizon` steps ahead and takes when the future value is
/// beyond our quote.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InformedParams {
    pub rate: f64,
    pub horizon: u32,
    pub size: u32,
    pub min_edge_ticks: i64,
}

/// Takes any quote whose price the true value has already moved through.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatencyArbParams {
    pub latency_us: u32,
    pub size: u32,
}

/// Takes several levels at once.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweeperParams {
    pub rate: f64,
    pub size: u32,
    pub levels: u32,
}

/// Rests large size near the touch to move the microprice, then cancels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpooferParams {
    pub rate: f64,
    pub size: u32,
    pub distance_ticks: i64,
    pub cancel_after_steps: u32,
}

/// Pushes one way for `push_len` steps to bend the flow signal, then trades
/// the other way.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowManipulatorParams {
    pub rate: f64,
    pub size: u32,
    pub push_len: u32,
    pub push_ticks: i64,
}

/// One configured adversary.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Adversary {
    Background(BackgroundParams),
    Noise(NoiseParams),
    Informed(InformedParams),
    LatencyArb(LatencyArbParams),
    Sweeper(SweeperParams),
    Spoofer(SpooferParams),
    FlowManipulator(FlowManipulatorParams),
}

impl Adversary {
    /// One-way delivery latency for this adversary's orders, in nanoseconds.
    ///
    /// Only the latency arbitrageur is slow; everything else reacts inside the
    /// step it wakes in.
    pub fn latency_ns(&self) -> u64 {
        match self {
            Adversary::LatencyArb(p) => u64::from(p.latency_us).saturating_mul(1_000),
            _ => 0,
        }
    }

    /// Overwrite the informed participation rate. The market applies the
    /// scenario's regime schedule through this; every other kind ignores it.
    pub fn set_informed_rate(&mut self, rate: f64) {
        if let Adversary::Informed(p) = self {
            p.rate = rate;
        }
    }
}

/// Where the flow manipulator is in its campaign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Campaign {
    #[default]
    Idle,
    /// Taking `remaining` more times on `side`, one batch per step.
    Push { side: Side, remaining: u32 },
    /// One reversal trade on the side opposite the push.
    Reverse { pushed: Side },
}

/// An [`Adversary`] plus its private RNG and inter-step memory.
#[derive(Debug, Clone)]
pub struct AdversaryState {
    params: Adversary,
    rng: ChaCha8Rng,
    /// The step at which a live spoof is cancelled, if one is resting.
    spoof_until: Option<u32>,
    campaign: Campaign,
}

impl AdversaryState {
    /// Build a state with its own deterministic RNG stream.
    pub fn new(params: Adversary, rng: ChaCha8Rng) -> Self {
        Self {
            params,
            rng,
            spoof_until: None,
            campaign: Campaign::Idle,
        }
    }

    pub fn params(&self) -> &Adversary {
        &self.params
    }

    /// One-way delivery latency for this adversary's orders, in nanoseconds.
    pub fn latency_ns(&self) -> u64 {
        self.params.latency_ns()
    }

    pub fn set_informed_rate(&mut self, rate: f64) {
        self.params.set_informed_rate(rate);
    }

    /// Choose this step's actions, drawing only from this state's RNG.
    pub fn act(
        &mut self,
        step: u32,
        oracle: &Oracle<'_>,
        book: &BookView,
        out: &mut Vec<AdvAction>,
    ) {
        let Self {
            params,
            rng,
            spoof_until,
            campaign,
        } = self;
        match params {
            Adversary::Background(p) => background(step, p, oracle, out),
            Adversary::Noise(p) => noise(step, p, oracle, rng, out),
            Adversary::Informed(p) => informed(step, p, oracle, book, rng, out),
            Adversary::LatencyArb(p) => latency_arb(step, p, oracle, book, out),
            Adversary::Sweeper(p) => sweeper(p, book, rng, out),
            Adversary::Spoofer(p) => spoofer(step, p, book, rng, spoof_until, out),
            Adversary::FlowManipulator(p) => manipulator(p, book, rng, campaign, out),
        }
    }
}

/// A non-zero lot count, or `None` when the configured size is zero.
fn lots(n: u32) -> Option<Qty> {
    NonZeroU32::new(n)
}

/// A fair coin for the side of an order.
fn random_side(rng: &mut ChaCha8Rng) -> Side {
    if bernoulli(rng, 0.5) {
        Side::Bid
    } else {
        Side::Ask
    }
}

/// The price that trades immediately on `side`, moved `beyond` ticks past the
/// touch. `None` when the opposite side of the book is empty.
fn aggressive_px(side: Side, book: &BookView, beyond: i64) -> Option<Px> {
    match side {
        Side::Bid => book.ask.map(|level| Px(level.px.0.saturating_add(beyond))),
        Side::Ask => book.bid.map(|level| Px(level.px.0.saturating_sub(beyond))),
    }
}

fn background(step: u32, p: &BackgroundParams, oracle: &Oracle<'_>, out: &mut Vec<AdvAction>) {
    let refresh = p.refresh_steps.max(1);
    if !step.is_multiple_of(refresh) {
        return;
    }
    let Some(qty) = lots(p.size) else {
        return;
    };
    // Pull the whole stale ladder before resting the new one, so a refresh can
    // never leave the book looking crossed.
    out.push(AdvAction::CancelAll);
    let lagged = oracle.value(step.saturating_sub(p.lag_steps));
    let center = lagged.round();
    if !center.is_finite() {
        return;
    }
    let center = center as i64;
    for level in 0..p.levels {
        let offset = p.spread_ticks.saturating_add(i64::from(level));
        out.push(AdvAction::Submit {
            side: Side::Bid,
            px: Px(center.saturating_sub(offset)),
            qty,
            tif: Tif::Gtc,
            post_only: false,
        });
        out.push(AdvAction::Submit {
            side: Side::Ask,
            px: Px(center.saturating_add(offset)),
            qty,
            tif: Tif::Gtc,
            post_only: false,
        });
    }
}

fn noise(
    step: u32,
    p: &NoiseParams,
    oracle: &Oracle<'_>,
    rng: &mut ChaCha8Rng,
    out: &mut Vec<AdvAction>,
) {
    let Some(qty) = lots(p.size) else {
        return;
    };
    let value = oracle.value(step);
    for _ in 0..poisson(rng, p.rate) {
        let side = random_side(rng);
        let distance = exponential(rng, p.distance_ticks);
        let limit = match side {
            Side::Bid => (value + distance).ceil(),
            Side::Ask => (value - distance).floor(),
        };
        if !limit.is_finite() {
            continue;
        }
        out.push(AdvAction::Submit {
            side,
            px: Px(limit as i64),
            qty,
            tif: Tif::Ioc,
            post_only: false,
        });
    }
}

fn informed(
    step: u32,
    p: &InformedParams,
    oracle: &Oracle<'_>,
    book: &BookView,
    rng: &mut ChaCha8Rng,
    out: &mut Vec<AdvAction>,
) {
    if !bernoulli(rng, p.rate) {
        return;
    }
    let Some(qty) = lots(p.size) else {
        return;
    };
    let min_edge = p.min_edge_ticks as f64;
    let future = oracle.ahead(step, p.horizon);
    if let Some(ask) = book.ask
        && future - ask.px.0 as f64 >= min_edge
    {
        out.push(AdvAction::Submit {
            side: Side::Bid,
            px: ask.px,
            qty,
            tif: Tif::Ioc,
            post_only: false,
        });
    } else if let Some(bid) = book.bid
        && bid.px.0 as f64 - future >= min_edge
    {
        out.push(AdvAction::Submit {
            side: Side::Ask,
            px: bid.px,
            qty,
            tif: Tif::Ioc,
            post_only: false,
        });
    }
}

fn latency_arb(
    step: u32,
    p: &LatencyArbParams,
    oracle: &Oracle<'_>,
    book: &BookView,
    out: &mut Vec<AdvAction>,
) {
    let Some(qty) = lots(p.size) else {
        return;
    };
    let value = oracle.value(step);
    if let Some(ask) = book.ask
        && value >= ask.px.0 as f64 + 1.0
    {
        out.push(AdvAction::Submit {
            side: Side::Bid,
            px: ask.px,
            qty,
            tif: Tif::Ioc,
            post_only: false,
        });
    }
    if let Some(bid) = book.bid
        && value <= bid.px.0 as f64 - 1.0
    {
        out.push(AdvAction::Submit {
            side: Side::Ask,
            px: bid.px,
            qty,
            tif: Tif::Ioc,
            post_only: false,
        });
    }
}

fn sweeper(p: &SweeperParams, book: &BookView, rng: &mut ChaCha8Rng, out: &mut Vec<AdvAction>) {
    if !bernoulli(rng, p.rate) {
        return;
    }
    let Some(qty) = lots(p.size) else {
        return;
    };
    let side = random_side(rng);
    let beyond = i64::from(p.levels.saturating_sub(1));
    if let Some(px) = aggressive_px(side, book, beyond) {
        out.push(AdvAction::Submit {
            side,
            px,
            qty,
            tif: Tif::Ioc,
            post_only: false,
        });
    }
}

fn spoofer(
    step: u32,
    p: &SpooferParams,
    book: &BookView,
    rng: &mut ChaCha8Rng,
    spoof_until: &mut Option<u32>,
    out: &mut Vec<AdvAction>,
) {
    if let Some(until) = *spoof_until
        && step >= until
    {
        out.push(AdvAction::CancelAll);
        *spoof_until = None;
    }
    if spoof_until.is_some() || !bernoulli(rng, p.rate) {
        return;
    }
    let Some(qty) = lots(p.size) else {
        return;
    };
    let side = random_side(rng);
    let px = match side {
        Side::Bid => book
            .bid
            .map(|level| Px(level.px.0.saturating_sub(p.distance_ticks))),
        Side::Ask => book
            .ask
            .map(|level| Px(level.px.0.saturating_add(p.distance_ticks))),
    };
    let Some(px) = px else {
        return;
    };
    out.push(AdvAction::Submit {
        side,
        px,
        qty,
        tif: Tif::Gtc,
        post_only: true,
    });
    *spoof_until = Some(step.saturating_add(p.cancel_after_steps));
}

fn manipulator(
    p: &FlowManipulatorParams,
    book: &BookView,
    rng: &mut ChaCha8Rng,
    campaign: &mut Campaign,
    out: &mut Vec<AdvAction>,
) {
    let Some(qty) = lots(p.size) else {
        return;
    };
    match campaign {
        Campaign::Idle => {
            if bernoulli(rng, p.rate) {
                *campaign = Campaign::Push {
                    side: random_side(rng),
                    remaining: p.push_len.max(1),
                };
            }
        }
        Campaign::Reverse { pushed } => {
            let side = pushed.opposite();
            let total = NonZeroU32::new(p.size.saturating_mul(p.push_len.max(1)));
            if let Some(total) = total
                && let Some(px) = aggressive_px(side, book, p.push_ticks)
            {
                out.push(AdvAction::Submit {
                    side,
                    px,
                    qty: total,
                    tif: Tif::Ioc,
                    post_only: false,
                });
            }
            *campaign = Campaign::Idle;
        }
        Campaign::Push { .. } => {}
    }

    if let Campaign::Push { side, remaining } = campaign
        && *remaining > 0
    {
        if let Some(px) = aggressive_px(*side, book, 0) {
            out.push(AdvAction::Submit {
                side: *side,
                px,
                qty,
                tif: Tif::Ioc,
                post_only: false,
            });
        }
        *remaining = remaining.saturating_sub(1);
        if *remaining == 0 {
            *campaign = Campaign::Reverse { pushed: *side };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    use crate::value::ValuePath;

    fn oracle_path(values: Vec<f64>) -> ValuePath {
        ValuePath { values }
    }

    fn level(px: i64, qty: u32) -> Option<mm_core::domain::Level> {
        Some(mm_core::domain::Level { px: Px(px), qty })
    }

    fn book(bid: Option<i64>, ask: Option<i64>) -> BookView {
        BookView {
            bid: bid.and_then(|px| level(px, 10)),
            ask: ask.and_then(|px| level(px, 10)),
        }
    }

    fn rng() -> ChaCha8Rng {
        ChaCha8Rng::seed_from_u64(7)
    }

    #[test]
    fn background_refreshes_a_two_sided_ladder() {
        let path = oracle_path(vec![100.0; 100]);
        let oracle = Oracle::new(&path);
        let params = Adversary::Background(BackgroundParams {
            levels: 3,
            size: 5,
            spread_ticks: 4,
            lag_steps: 0,
            refresh_steps: 10,
        });
        let mut state = AdversaryState::new(params, rng());
        let mut out = Vec::new();
        state.act(0, &oracle, &book(None, None), &mut out);
        assert_eq!(out[0], AdvAction::CancelAll);
        let submits: Vec<&AdvAction> = out
            .iter()
            .filter(|a| matches!(a, AdvAction::Submit { .. }))
            .collect();
        assert_eq!(submits.len(), 6);
        // Bids step away below the value, asks above it.
        assert!(out.iter().any(|a| matches!(
            a,
            AdvAction::Submit {
                side: Side::Bid,
                px: Px(96),
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            AdvAction::Submit {
                side: Side::Ask,
                px: Px(104),
                ..
            }
        )));
        // Nothing happens between refreshes.
        let mut nothing = Vec::new();
        state.act(1, &oracle, &book(None, None), &mut nothing);
        assert!(nothing.is_empty());
    }

    #[test]
    fn flow_manipulator_pushes_then_reverses() {
        let path = oracle_path(vec![100.0; 100]);
        let oracle = Oracle::new(&path);
        let params = Adversary::FlowManipulator(FlowManipulatorParams {
            rate: 1.0,
            size: 2,
            push_len: 2,
            push_ticks: 3,
        });
        let mut state = AdversaryState::new(params, rng());
        let view = book(Some(99), Some(101));
        let mut step0 = Vec::new();
        state.act(0, &oracle, &view, &mut step0);
        assert_eq!(step0.len(), 1);
        let AdvAction::Submit {
            side: Side::Bid,
            px: Px(101),
            ..
        } = step0[0]
        else {
            panic!("the first push buys at the ask");
        };

        let mut step1 = Vec::new();
        state.act(1, &oracle, &view, &mut step1);
        assert_eq!(step1.len(), 1);

        let mut step2 = Vec::new();
        state.act(2, &oracle, &view, &mut step2);
        let AdvAction::Submit {
            side: Side::Ask,
            px: Px(96),
            qty,
            ..
        } = step2[0]
        else {
            panic!("the reversal sells through the bid");
        };
        assert_eq!(qty.get(), 4);
    }

    #[test]
    fn spoofer_cancels_after_the_configured_delay() {
        let path = oracle_path(vec![100.0; 100]);
        let oracle = Oracle::new(&path);
        let params = Adversary::Spoofer(SpooferParams {
            rate: 1.0,
            size: 7,
            distance_ticks: 1,
            cancel_after_steps: 3,
        });
        let mut state = AdversaryState::new(params, rng());
        let view = book(Some(99), Some(101));
        let mut placed = Vec::new();
        state.act(0, &oracle, &view, &mut placed);
        assert!(matches!(
            placed[0],
            AdvAction::Submit {
                post_only: true,
                ..
            }
        ));
        let mut cancelled = false;
        for step in 1..=3 {
            let mut out = Vec::new();
            state.act(step, &oracle, &view, &mut out);
            cancelled |= out.contains(&AdvAction::CancelAll);
        }
        assert!(cancelled);
    }
}
