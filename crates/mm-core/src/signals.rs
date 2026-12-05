//! Signal estimators. Every update is O(1) and allocation-free after
//! [`SignalState::new`]; all buffers are preallocated with a fixed capacity.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::config::SignalConfig;
use crate::domain::{BookView, Px, Qty, Side, TapeTrade};

/// Number of fill-intensity distance buckets (0..=5 ticks).
const INTENSITY_BUCKETS: usize = 6;
/// Maximum number of own fills awaiting a markout.
const PENDING_MARKOUT_CAP: usize = 256;
/// Capacity reserved for completed markouts between drains.
const MARKOUT_CAP: usize = 256;
/// Below this variance the flow-impact regression is treated as degenerate.
const VAR_EPS: f64 = 1e-12;

/// Admissible fill-intensity parameters. `A` enters Guéant's `omega` as
/// `1 / sqrt(A)`, so a tiny fitted `A` would otherwise blow the quote distance
/// up by orders of magnitude. These bounds are shared with
/// [`crate::policy::glft_deltas`], which clamps its arguments the same way.
pub(crate) const MIN_A: f64 = 1e-6;
pub(crate) const MAX_A: f64 = 1e6;
pub(crate) const MIN_K: f64 = 0.1;
pub(crate) const MAX_K: f64 = 10.0;

/// The snapshot the policies see at each decision.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Signals {
    pub fair: f64,
    pub microprice: f64,
    pub sigma: f64,
    pub flow: f64,
    pub flow_impact: f64,
    pub a: f64,
    pub k: f64,
    pub adverse_bid: f64,
    pub adverse_ask: f64,
    pub jump_guard: bool,
    pub best_bid: Option<Px>,
    pub best_ask: Option<Px>,
}

/// A realised markout observation for one own fill.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Markout {
    pub side: Side,
    pub px: Px,
    pub fair_at_fill: f64,
    pub h1: f64,
    pub h5: f64,
    pub h20: f64,
}

#[derive(Debug, Clone, Copy)]
struct PendingMarkout {
    side: Side,
    px: Px,
    fair_at_fill: f64,
    filled_at_event: u32,
    h1: Option<f64>,
    h5: Option<f64>,
    h20: Option<f64>,
}

/// Incremental market-state estimates.
#[derive(Debug, Clone)]
pub struct SignalState {
    cfg: SignalConfig,
    /// EWMA weight for the volatility estimator.
    a_vol: f64,
    /// Per-trade flow decay.
    d_flow: f64,
    /// EWMA weight for the flow-impact regression.
    a_impact: f64,
    /// EWMA weight for the markout estimator.
    a_markout: f64,
    /// Upper clamp on `sigma`, in ticks per event, and its square.
    max_sigma: f64,
    max_sigma2: f64,
    /// Fair-value clamp half-width in ticks, and the last raw top-of-book mid.
    fair_clamp_ticks: f64,
    raw_mid: Option<f64>,
    /// Weight of the +20 markout in the toxicity EWMA (0 = the +5 estimator).
    tox_long_weight: f64,
    last_bid: Option<Px>,
    last_ask: Option<Px>,
    have_book: bool,
    microprice: f64,
    fair: f64,
    sigma2: f64,
    sigma: f64,
    flow: f64,
    flow_impact: f64,
    /// Fill-intensity parameters, starting from the configured defaults.
    a: f64,
    k: f64,
    adverse_bid: f64,
    adverse_ask: f64,
    jump_guard_until: u32,
    event_index: u32,
    quoting_bid_delta: Option<f64>,
    quoting_ask_delta: Option<f64>,
    /// Ring of `(flow, microprice)` at each book event, capacity
    /// `impact_horizon_events`.
    impact_ring: Vec<(f64, f64)>,
    impact_head: usize,
    impact_cov: f64,
    impact_var: f64,
    intensity_fills: [f64; INTENSITY_BUCKETS],
    intensity_time: [f64; INTENSITY_BUCKETS],
    pending_markouts: VecDeque<PendingMarkout>,
    markouts: Vec<Markout>,
}

impl SignalState {
    /// Create an estimator with the supplied configuration.
    ///
    /// All buffers are allocated here and reused afterwards.
    pub fn new(cfg: &SignalConfig) -> Self {
        let horizon = cfg.impact_horizon_events as usize;
        // A missing, non-finite, or inverted cap falls back to a finite value
        // whose square is still representable, so `sigma2` can never overflow.
        let max_sigma = if cfg.max_sigma.is_finite() && cfg.max_sigma > 0.0 {
            cfg.max_sigma.max(cfg.min_sigma)
        } else {
            1e150
        };
        Self {
            cfg: cfg.clone(),
            a_vol: alpha_from_halflife(cfg.vol_halflife_events),
            d_flow: decay_from_halflife(cfg.flow_halflife_events),
            a_impact: alpha_from_halflife(cfg.impact_halflife_events),
            a_markout: alpha_from_halflife(cfg.markout_halflife_events),
            max_sigma,
            max_sigma2: max_sigma * max_sigma,
            fair_clamp_ticks: cfg.fair_clamp_ticks,
            raw_mid: None,
            tox_long_weight: cfg.toxicity_long_weight.clamp(0.0, 1.0),
            last_bid: None,
            last_ask: None,
            have_book: false,
            microprice: 0.0,
            fair: 0.0,
            sigma2: 0.0,
            sigma: 0.0,
            flow: 0.0,
            flow_impact: 0.0,
            a: cfg.default_a,
            k: cfg.default_k,
            adverse_bid: 0.0,
            adverse_ask: 0.0,
            jump_guard_until: 0,
            event_index: 0,
            quoting_bid_delta: None,
            quoting_ask_delta: None,
            impact_ring: Vec::with_capacity(horizon),
            impact_head: 0,
            impact_cov: 0.0,
            impact_var: 0.0,
            intensity_fills: [0.0; INTENSITY_BUCKETS],
            intensity_time: [0.0; INTENSITY_BUCKETS],
            pending_markouts: VecDeque::with_capacity(PENDING_MARKOUT_CAP),
            markouts: Vec::with_capacity(MARKOUT_CAP),
        }
    }

    /// Process a new top-of-book view.
    pub fn on_book(&mut self, view: &BookView) {
        self.event_index = self.event_index.saturating_add(1);

        if let Some(level) = view.bid {
            self.last_bid = Some(level.px);
        }
        if let Some(level) = view.ask {
            self.last_ask = Some(level.px);
        }
        if let (Some(bid), Some(ask)) = (view.bid, view.ask) {
            self.raw_mid = Some((bid.px.0 as f64 + ask.px.0 as f64) * 0.5);
        }

        self.update_microprice_and_vol(view);
        self.update_flow_impact();

        // Fair value combines the microprice with the flow signal.
        self.fair = self.clamp_fair(self.microprice + self.flow_impact * self.flow);

        // Quoting time contributes to the fill-intensity buckets.
        if let Some(delta) = self.quoting_bid_delta
            && let Some(bucket) = bucket_of(delta)
        {
            self.intensity_time[bucket] += 1.0;
        }
        if let Some(delta) = self.quoting_ask_delta
            && let Some(bucket) = bucket_of(delta)
        {
            self.intensity_time[bucket] += 1.0;
        }

        self.update_markouts();
        self.maybe_refit_intensity();
    }

    /// Process a public tape print.
    pub fn on_trade(&mut self, t: &TapeTrade) {
        let signed = f64::from(t.qty.get())
            * match t.aggressor {
                Side::Bid => 1.0,
                Side::Ask => -1.0,
            };
        self.flow = self.flow * self.d_flow + signed;
        // Keep the fair value consistent when a trade arrives between books.
        self.fair = self.clamp_fair(self.microprice + self.flow_impact * self.flow);
        // Trades do not advance `event_index`; only `on_book` does.
    }

    /// Bound the fair value to `raw_mid ± fair_clamp_ticks`.
    ///
    /// The raw mid is the midpoint of the last observed top of book, so the
    /// clamp is relative to the market rather than to an absolute level. A
    /// non-positive or non-finite width disables the clamp.
    fn clamp_fair(&self, fair: f64) -> f64 {
        let width = self.fair_clamp_ticks;
        if !width.is_finite() || width <= 0.0 {
            return fair;
        }
        match self.raw_mid {
            Some(mid) => fair.clamp(mid - width, mid + width),
            None => fair,
        }
    }

    /// Record one of our own fills.
    pub fn on_own_fill(&mut self, side: Side, px: Px, _qty: Qty) {
        let delta = (px.0 as f64 - self.fair).abs();
        if let Some(bucket) = bucket_of(delta) {
            self.intensity_fills[bucket] += 1.0;
        }

        if self.pending_markouts.len() >= PENDING_MARKOUT_CAP {
            self.pending_markouts.pop_front();
        }
        self.pending_markouts.push_back(PendingMarkout {
            side,
            px,
            fair_at_fill: self.fair,
            filled_at_event: self.event_index,
            h1: None,
            h5: None,
            h20: None,
        });
    }

    /// Record the distances at which we were quoting since the last call.
    pub fn on_quoting(&mut self, bid_delta: Option<f64>, ask_delta: Option<f64>) {
        self.quoting_bid_delta = bid_delta;
        self.quoting_ask_delta = ask_delta;
    }

    /// A snapshot, or `None` while the estimators are warming up.
    pub fn snapshot(&self) -> Option<Signals> {
        if !self.have_book || self.event_index < self.cfg.warmup_events {
            return None;
        }
        Some(Signals {
            fair: self.fair,
            microprice: self.microprice,
            sigma: self.sigma,
            flow: self.flow,
            flow_impact: self.flow_impact,
            a: self.a,
            k: self.k,
            adverse_bid: self.adverse_bid,
            adverse_ask: self.adverse_ask,
            jump_guard: self.event_index < self.jump_guard_until,
            best_bid: self.last_bid,
            best_ask: self.last_ask,
        })
    }

    /// Drain completed markouts into `out`.
    pub fn take_markouts(&mut self, out: &mut Vec<Markout>) {
        out.append(&mut self.markouts);
    }

    /// Update the microprice and the volatility EWMA from a book view.
    fn update_microprice_and_vol(&mut self, view: &BookView) {
        let (Some(bid), Some(ask)) = (view.bid, view.ask) else {
            return;
        };
        let cap = self.cfg.depth_cap;
        let bid_qty = f64::from(bid.qty.min(cap));
        let ask_qty = f64::from(ask.qty.min(cap));
        let denom = bid_qty + ask_qty;
        if denom <= 0.0 {
            return;
        }

        let microprice = (bid.px.0 as f64 * ask_qty + ask.px.0 as f64 * bid_qty) / denom;
        if !self.have_book {
            self.microprice = microprice;
            self.sigma2 = self.cfg.min_sigma * self.cfg.min_sigma;
            self.sigma = self
                .sigma2
                .sqrt()
                .max(self.cfg.min_sigma)
                .min(self.max_sigma);
            self.have_book = true;
            return;
        }

        let r = microprice - self.microprice;
        // The jump guard is checked against the current (pre-update) sigma.
        if r.abs() > self.cfg.jump_sigmas * self.sigma {
            self.jump_guard_until = self
                .event_index
                .saturating_add(self.cfg.jump_cooldown_events);
        }
        // Cap the variance *and* sigma. Without this cap, quoting near the
        // book creates a positive feedback loop: our quote (distance ~ sigma)
        // becomes the top of book, the microprice jumps to it, the jump feeds
        // sigma, sigma widens the quote further. The loop's gain is
        // `spread_mult * omega / sigma`, so with the default GLFT parameters
        // any `spread_mult` above ~2.35 is supercritical.
        self.sigma2 = ((1.0 - self.a_vol) * self.sigma2 + self.a_vol * r * r).min(self.max_sigma2);
        self.sigma = self
            .sigma2
            .sqrt()
            .max(self.cfg.min_sigma)
            .min(self.max_sigma);
        self.microprice = microprice;
    }

    /// Update the flow-impact regression from the ring entry `H` events back.
    fn update_flow_impact(&mut self) {
        let horizon = self.cfg.impact_horizon_events as usize;
        if horizon == 0 || !self.have_book {
            return;
        }
        if self.impact_ring.len() < horizon {
            self.impact_ring.push((self.flow, self.microprice));
            return;
        }

        if let Some(&(x, old_microprice)) = self.impact_ring.get(self.impact_head) {
            let y = self.microprice - old_microprice;
            self.impact_cov = (1.0 - self.a_impact) * self.impact_cov + self.a_impact * x * y;
            self.impact_var = (1.0 - self.a_impact) * self.impact_var + self.a_impact * x * x;
            if self.impact_var > VAR_EPS {
                let ratio = self.impact_cov / self.impact_var;
                self.flow_impact = if ratio.is_finite() {
                    // Regressing the microprice change (not the fair change)
                    // avoids feeding `flow_impact` back into its own target.
                    ratio.clamp(0.0, self.cfg.flow_impact_max)
                } else {
                    0.0
                };
            } else {
                self.flow_impact = 0.0;
            }
            self.impact_ring[self.impact_head] = (self.flow, self.microprice);
            self.impact_head += 1;
            if self.impact_head == horizon {
                self.impact_head = 0;
            }
        }
    }

    /// Advance pending markouts against the current fair value.
    fn update_markouts(&mut self) {
        let now = self.event_index;
        for i in 0..self.pending_markouts.len() {
            let Some(mut pending) = self.pending_markouts.get(i).copied() else {
                break;
            };
            let elapsed = now.saturating_sub(pending.filled_at_event);

            if pending.h1.is_none() && elapsed >= 1 {
                pending.h1 = Some(adverse(pending.side, pending.px, self.fair));
            }
            if pending.h5.is_none() && elapsed >= 5 {
                let adv = adverse(pending.side, pending.px, self.fair);
                pending.h5 = Some(adv);
                // With `tox_long_weight == 0` the toxicity input is exactly the
                // +5 markout, updated here: the original estimator, bit for bit.
                if self.tox_long_weight == 0.0 {
                    self.update_adverse(pending.side, adv);
                }
            }
            if pending.h20.is_none() && elapsed >= 20 {
                let adv = adverse(pending.side, pending.px, self.fair);
                pending.h20 = Some(adv);
                let w = self.tox_long_weight;
                if w > 0.0 {
                    // The informed horizon: blend the +5 and +20 markouts, so
                    // the toxicity widening reflects the loss the fill goes on
                    // to suffer, not only its first few events. Both components
                    // are already `max(0, ·)` via `adverse`, so a favourable
                    // move cannot shrink the widening below zero.
                    let h5 = pending.h5.unwrap_or(0.0);
                    let mixed = (1.0 - w) * h5 + w * adv;
                    self.update_adverse(pending.side, mixed);
                }
            }

            if let Some(slot) = self.pending_markouts.get_mut(i) {
                *slot = pending;
            }
        }

        // Fills are appended in event order, so completed ones sit at the front.
        loop {
            let ready = matches!(self.pending_markouts.front(), Some(p) if p.h20.is_some());
            if !ready {
                break;
            }
            let Some(p) = self.pending_markouts.pop_front() else {
                break;
            };
            self.markouts.push(Markout {
                side: p.side,
                px: p.px,
                fair_at_fill: p.fair_at_fill,
                h1: p.h1.unwrap_or(0.0),
                h5: p.h5.unwrap_or(0.0),
                h20: p.h20.unwrap_or(0.0),
            });
        }
    }

    /// Feed one markout observation into the per-side toxicity EWMA.
    fn update_adverse(&mut self, side: Side, adverse_ticks: f64) {
        let a = self.a_markout;
        match side {
            Side::Bid => {
                self.adverse_bid = (1.0 - a) * self.adverse_bid + a * adverse_ticks;
            }
            Side::Ask => {
                self.adverse_ask = (1.0 - a) * self.adverse_ask + a * adverse_ticks;
            }
        }
    }

    /// Refit the fill-intensity curve every `intensity_refit_events` events,
    /// then halve every bucket (forgetting).
    ///
    /// This deliberately relaxes the spec's "until each bucket has 20 fills" to
    /// "at least two buckets with `intensity_min_fills` fills": far buckets
    /// rarely fill, so waiting for all six would leave the defaults in place
    /// forever. A weighted least-squares fit over the buckets that do have
    /// data is enough to recover `A` and `k`.
    fn maybe_refit_intensity(&mut self) {
        let refit = self.cfg.intensity_refit_events;
        if refit == 0 || !self.event_index.is_multiple_of(refit) {
            return;
        }
        if let Some((a, k)) = fit_intensity(
            &self.intensity_fills,
            &self.intensity_time,
            self.cfg.intensity_min_fills,
        ) {
            self.a = a;
            self.k = k;
        }
        for bucket in 0..INTENSITY_BUCKETS {
            self.intensity_fills[bucket] *= 0.5;
            self.intensity_time[bucket] *= 0.5;
        }
    }
}

/// EWMA weight for a half-life measured in events.
fn alpha_from_halflife(halflife: f64) -> f64 {
    if halflife <= 0.0 {
        1.0
    } else if !halflife.is_finite() {
        0.0
    } else {
        1.0 - 0.5_f64.powf(1.0 / halflife)
    }
}

/// Per-event decay factor for a half-life measured in events.
fn decay_from_halflife(halflife: f64) -> f64 {
    if halflife <= 0.0 {
        0.0
    } else if !halflife.is_finite() {
        1.0
    } else {
        0.5_f64.powf(1.0 / halflife)
    }
}

/// Map a quote distance in ticks to a 0..=5 bucket, ignoring values above 5.5.
fn bucket_of(delta: f64) -> Option<usize> {
    if !delta.is_finite() {
        return None;
    }
    let bucket = delta.round();
    if (0.0..=5.0).contains(&bucket) {
        Some(bucket as usize)
    } else {
        None
    }
}

/// Adverse markout for one fill, given the fair value at the horizon.
fn adverse(side: Side, px: Px, fair: f64) -> f64 {
    let px = px.0 as f64;
    match side {
        Side::Bid => (px - fair).max(0.0),
        Side::Ask => (fair - px).max(0.0),
    }
}

/// Weighted least-squares fit of `ln lambda = ln A - k delta` over the buckets
/// with enough fills and positive quoting time. Returns `(A, k)`, clamped to
/// the admissible ranges, or `None` when fewer than two buckets qualify.
fn fit_intensity(
    fills: &[f64; INTENSITY_BUCKETS],
    time: &[f64; INTENSITY_BUCKETS],
    min_fills: u32,
) -> Option<(f64, f64)> {
    let min_fills = f64::from(min_fills);
    let mut sw = 0.0;
    let mut sx = 0.0;
    let mut sy = 0.0;
    let mut sxx = 0.0;
    let mut sxy = 0.0;
    let mut used = 0usize;

    for (bucket, (&f, &t)) in fills.iter().zip(time.iter()).enumerate() {
        if t > 0.0 && f > 0.0 && f >= min_fills {
            let delta = bucket as f64;
            let w = f;
            let y = (f / t).ln();
            sw += w;
            sx += w * delta;
            sy += w * y;
            sxx += w * delta * delta;
            sxy += w * delta * y;
            used += 1;
        }
    }

    if used < 2 || sw <= 0.0 {
        return None;
    }
    let denom = sw * sxx - sx * sx;
    if denom <= 0.0 {
        return None;
    }
    let slope = (sw * sxy - sx * sy) / denom;
    let intercept = (sy - slope * sx) / sw;
    let k = (-slope).clamp(MIN_K, MAX_K);
    let a = intercept.exp();
    if a.is_finite() && k.is_finite() {
        Some((a.clamp(MIN_A, MAX_A), k))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Level;

    fn cfg() -> SignalConfig {
        SignalConfig {
            depth_cap: 10,
            vol_halflife_events: 10.0,
            flow_halflife_events: 50.0,
            impact_horizon_events: 5,
            impact_halflife_events: 5.0,
            flow_impact_max: 2.0,
            intensity_refit_events: 500,
            intensity_min_fills: 20,
            default_a: 1.0,
            default_k: 1.5,
            markout_halflife_events: 5.0,
            jump_sigmas: 1e9,
            jump_cooldown_events: 20,
            warmup_events: 0,
            min_sigma: 0.05,
            max_sigma: 1e9,
            fair_clamp_ticks: 1e9,
            toxicity_long_weight: 0.0,
        }
    }

    fn approx(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    fn qty(n: u32) -> Qty {
        match Qty::new(n) {
            Some(q) => q,
            None => panic!("quantity must be positive"),
        }
    }

    fn book(bid_px: i64, bid_qty: u32, ask_px: i64, ask_qty: u32) -> BookView {
        BookView {
            bid: Some(Level {
                px: Px(bid_px),
                qty: bid_qty,
            }),
            ask: Some(Level {
                px: Px(ask_px),
                qty: ask_qty,
            }),
        }
    }

    /// A symmetric book whose microprice at equal quantities is `mid`.
    fn mid_book(mid: i64) -> BookView {
        book(mid - 1, 5, mid + 1, 5)
    }

    fn trade(side: Side, n: u32) -> TapeTrade {
        TapeTrade {
            px: Px(100),
            qty: qty(n),
            aggressor: side,
        }
    }

    fn snapshot(st: &SignalState) -> Signals {
        match st.snapshot() {
            Some(s) => s,
            None => panic!("snapshot was None"),
        }
    }

    #[test]
    fn microprice_respects_depth_cap() {
        let mut st = SignalState::new(&cfg());

        st.on_book(&book(100, 4, 102, 4));
        assert!(approx(snapshot(&st).microprice, 101.0, 1e-9));

        // Bid size is capped at 10, so it cannot drag the price further.
        st.on_book(&book(100, 1000, 102, 4));
        let expected = (100.0 * 4.0 + 102.0 * 10.0) / 14.0;
        assert!(approx(snapshot(&st).microprice, expected, 1e-9));
    }

    #[test]
    fn volatility_converges_to_alternating_variance() {
        let mut c = cfg();
        c.vol_halflife_events = 5.0;
        c.jump_sigmas = 1e9;
        let mut st = SignalState::new(&c);

        for i in 0..400 {
            let mid = if i % 2 == 0 { 100 } else { 101 };
            st.on_book(&mid_book(mid));
        }

        // Microprice changes alternate +1 / -1, so the variance is 1.
        assert!(approx(snapshot(&st).sigma, 1.0, 1e-9));
    }

    #[test]
    fn flow_halves_after_one_halflife() {
        let mut c = cfg();
        c.flow_halflife_events = 50.0;
        let mut st = SignalState::new(&c);

        st.on_book(&mid_book(100));
        let big = 10_000.0;
        st.on_trade(&trade(Side::Bid, 10_000));
        for _ in 0..50 {
            st.on_trade(&trade(Side::Bid, 1));
        }

        let d = 0.5_f64.powf(1.0 / 50.0);
        let expected = big * d.powi(50) + (1.0 - d.powi(50)) / (1.0 - d);
        assert!(
            approx(snapshot(&st).flow, expected, 1e-6),
            "flow {} != {}",
            snapshot(&st).flow,
            expected
        );
    }

    #[test]
    fn flow_impact_clamps_at_zero_when_reversed() {
        let mut c = cfg();
        c.impact_horizon_events = 2;
        c.impact_halflife_events = 1.0;
        let mut st = SignalState::new(&c);

        // Prime the ring with zero flow at a flat price.
        st.on_book(&mid_book(100));
        st.on_book(&mid_book(100));
        // Positive flow, then the microprice falls: the regression sees the
        // opposite of the flow signal, so the ratio must clamp at zero.
        st.on_trade(&trade(Side::Bid, 100));
        st.on_book(&mid_book(100));
        st.on_book(&mid_book(100));
        for i in 0..10 {
            st.on_book(&mid_book(99 - i));
        }

        let s = snapshot(&st);
        assert!(
            approx(s.flow_impact, 0.0, 1e-12),
            "impact {}",
            s.flow_impact
        );
        assert!(approx(s.fair, s.microprice, 1e-9));
    }

    #[test]
    fn jump_guard_activates_and_expires() {
        let mut c = cfg();
        c.jump_sigmas = 3.0;
        c.jump_cooldown_events = 2;
        c.vol_halflife_events = 100.0;
        let mut st = SignalState::new(&c);

        st.on_book(&mid_book(100));
        assert!(!snapshot(&st).jump_guard);

        // A ten-tick move against a 0.05 sigma trips the guard; it stays on
        // for event_index 2 and 3 and turns off at 4 (= 2 + cooldown).
        st.on_book(&mid_book(110));
        assert!(snapshot(&st).jump_guard);

        st.on_book(&mid_book(111));
        assert!(snapshot(&st).jump_guard);

        st.on_book(&mid_book(112));
        assert!(!snapshot(&st).jump_guard);
    }

    #[test]
    fn markouts_bid_adverse_horizons() {
        let mut st = SignalState::new(&cfg());

        st.on_book(&mid_book(100));
        st.on_own_fill(Side::Bid, Px(99), qty(1));

        st.on_book(&mid_book(98)); // +1: fair 98, adverse 1
        st.on_book(&mid_book(98)); // +2
        st.on_book(&mid_book(98)); // +3
        st.on_book(&mid_book(98)); // +4
        st.on_book(&mid_book(97)); // +5: fair 97, adverse 2
        for _ in 7..=20 {
            st.on_book(&mid_book(97));
        }
        st.on_book(&mid_book(96)); // +20: fair 96, adverse 3

        let mut out = Vec::new();
        st.take_markouts(&mut out);
        assert_eq!(out.len(), 1);
        let m = out[0];
        assert_eq!(m.side, Side::Bid);
        assert!(approx(m.fair_at_fill, 100.0, 1e-9));
        assert!(approx(m.h1, 1.0, 1e-9));
        assert!(approx(m.h5, 2.0, 1e-9));
        assert!(approx(m.h20, 3.0, 1e-9));
    }

    #[test]
    fn markouts_ask_adverse_horizons() {
        let mut st = SignalState::new(&cfg());

        st.on_book(&mid_book(100));
        st.on_own_fill(Side::Ask, Px(101), qty(1));

        st.on_book(&mid_book(102)); // +1: adverse 1
        st.on_book(&mid_book(102));
        st.on_book(&mid_book(102));
        st.on_book(&mid_book(102));
        st.on_book(&mid_book(103)); // +5: adverse 2
        for _ in 7..=20 {
            st.on_book(&mid_book(103));
        }
        st.on_book(&mid_book(104)); // +20: adverse 3

        let mut out = Vec::new();
        st.take_markouts(&mut out);
        assert_eq!(out.len(), 1);
        let m = out[0];
        assert_eq!(m.side, Side::Ask);
        assert!(approx(m.h1, 1.0, 1e-9));
        assert!(approx(m.h5, 2.0, 1e-9));
        assert!(approx(m.h20, 3.0, 1e-9));
    }

    #[test]
    fn snapshot_waits_for_warmup() {
        let mut c = cfg();
        c.warmup_events = 5;
        let mut st = SignalState::new(&c);

        assert!(st.snapshot().is_none());
        for _ in 0..4 {
            st.on_book(&mid_book(100));
        }
        assert!(st.snapshot().is_none());
        st.on_book(&mid_book(100));
        assert!(st.snapshot().is_some());
    }

    #[test]
    fn intensity_fit_recovers_parameters() {
        let a_true = 2.0;
        let k_true = 0.8;
        let time = [10_000.0; INTENSITY_BUCKETS];
        let mut fills = [0.0; INTENSITY_BUCKETS];
        for (bucket, fill) in fills.iter_mut().enumerate() {
            *fill = a_true * (-k_true * bucket as f64).exp() * time[bucket];
        }

        let (a, k) = match fit_intensity(&fills, &time, 20) {
            Some(v) => v,
            None => panic!("fit returned None"),
        };
        assert!(approx(a, a_true, 1e-9), "A {} != {}", a, a_true);
        assert!(approx(k, k_true, 1e-9), "k {} != {}", k, k_true);
    }

    #[test]
    fn intensity_fit_needs_two_buckets() {
        let time = [1_000.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let fills = [100.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        assert!(fit_intensity(&fills, &time, 20).is_none());
    }

    #[test]
    fn intensity_fit_clamps_a_into_the_admissible_range() {
        // A huge intercept must not produce an enormous A: omega scales as
        // 1/sqrt(A), and a tiny A is what widens the quotes without bound.
        let time = [1_000.0; INTENSITY_BUCKETS];
        let fills = [1e30; INTENSITY_BUCKETS];
        let (a, _k) = match fit_intensity(&fills, &time, 20) {
            Some(v) => v,
            None => panic!("fit returned None"),
        };
        assert!(approx(a, MAX_A, 1e-6), "A {a} not clamped to {MAX_A}");
    }

    #[test]
    fn sigma_is_clamped() {
        let mut c = cfg();
        c.max_sigma = 2.0;
        c.jump_sigmas = 1e9;
        let mut st = SignalState::new(&c);
        for i in 0..500 {
            let mid = if i % 2 == 0 { 100 } else { 140 };
            st.on_book(&mid_book(mid));
        }
        // Alternating 40-tick jumps give a raw sigma of 40; the cap wins.
        assert!(approx(snapshot(&st).sigma, 2.0, 1e-12));
    }

    #[test]
    fn fair_is_clamped_to_the_observed_mid() {
        let mut c = cfg();
        c.fair_clamp_ticks = 5.0;
        let mut st = SignalState::new(&c);
        st.on_book(&mid_book(1_000));
        // Force a large flow-impact product, then let a trade recompute fair.
        st.flow_impact = 2.0;
        st.flow = 10_000.0;
        st.on_trade(&trade(Side::Bid, 1));
        assert!(approx(snapshot(&st).fair, 1_005.0, 1e-9));

        st.flow = -10_000.0;
        st.on_trade(&trade(Side::Ask, 1));
        assert!(approx(snapshot(&st).fair, 995.0, 1e-9));
    }

    /// Regression for the divergence that overflowed i64 PnL with a single
    /// GLFT expert at `spread_mult = 3.0`.
    ///
    /// The book pattern: a fixed background bid, and on every tenth event the
    /// background ask (our resting quote was cancelled), otherwise our own ask
    /// from the previous decision. Each quote's distance is exactly what
    /// `Policy::Glft` would place at the current sigma (plus the jump-guard
    /// widening), which is what made the loop supercritical: the quote widens
    /// with sigma, the microprice jumps to it, and the jump feeds sigma.
    /// Without the `max_sigma` clamp sigma grows without bound (the test drives
    /// it above 1e5); with the clamp the same loop stays bounded.
    #[test]
    fn sigma_clamp_stops_the_own_quote_feedback_loop() {
        for (cap, expect_overflow) in [(1e9, true), (4.0, false)] {
            let mut c = cfg();
            c.max_sigma = cap;
            c.jump_sigmas = 5.0;
            c.jump_cooldown_events = 20;
            let mut st = SignalState::new(&c);
            st.on_book(&mid_book(10_000));

            let mut ask = 10_001i64;
            for step in 0..800 {
                let observed_ask = if step % 10 == 0 { 10_001 } else { ask };
                st.on_book(&book(9_999, 5, observed_ask, 5));
                let s = snapshot(&st);
                let (_, delta_ask) = crate::policy::glft_deltas(0.1, s.sigma, s.a, s.k, 0.0);
                let jump = if s.jump_guard { 2.0 * s.sigma } else { 0.0 };
                let px = s.microprice + 3.0 * (delta_ask + jump);
                ask = px.round() as i64;
                assert!(px.is_finite(), "quote must stay finite");
            }

            let sigma = snapshot(&st).sigma;
            if expect_overflow {
                assert!(sigma > 1e5, "unclamped loop must diverge, sigma = {sigma}");
            } else {
                assert!(sigma <= cap + 1e-12, "sigma {sigma} exceeded cap {cap}");
                // At sigma = 4 the GLFT distance (plus the guard) is ~11 ticks,
                // so the ask stays within ~35 ticks of the mid.
                assert!(ask < 10_100, "quote {ask} is not bounded");
            }
        }
    }

    #[test]
    fn toxicity_w_zero_reproduces_the_plus_five_markout_bit_for_bit() {
        let c = cfg();
        let mut st = SignalState::new(&c);

        st.on_book(&mid_book(100));
        st.on_own_fill(Side::Bid, Px(99), qty(1));
        for _ in 0..4 {
            st.on_book(&mid_book(98));
        }
        st.on_book(&mid_book(97)); // +5: adverse 2

        let a = alpha_from_halflife(c.markout_halflife_events);
        let expected = (1.0 - a) * 0.0 + a * 2.0;
        assert_eq!(st.adverse_bid.to_bits(), expected.to_bits());
        // The +20 observation must not touch the EWMA when w = 0.
        for _ in 6..=20 {
            st.on_book(&mid_book(96));
        }
        assert_eq!(st.adverse_bid.to_bits(), expected.to_bits());
    }

    #[test]
    fn toxicity_long_weight_blends_the_five_and_twenty_event_markouts() {
        let mut c = cfg();
        c.toxicity_long_weight = 0.5;
        let mut st = SignalState::new(&c);
        let a = alpha_from_halflife(c.markout_halflife_events);

        st.on_book(&mid_book(100));
        st.on_own_fill(Side::Bid, Px(99), qty(1));
        for _ in 0..4 {
            st.on_book(&mid_book(98));
        }
        st.on_book(&mid_book(97)); // +5: adverse 2, no update until +20
        assert_eq!(st.adverse_bid.to_bits(), 0.0f64.to_bits());

        for _ in 6..=19 {
            st.on_book(&mid_book(96));
        }
        st.on_book(&mid_book(95)); // +20: adverse 4
        let expected = a * ((1.0 - 0.5) * 2.0 + 0.5 * 4.0);
        assert_eq!(st.adverse_bid.to_bits(), expected.to_bits());

        // The other side is untouched by a bid fill.
        assert_eq!(st.adverse_ask.to_bits(), 0.0f64.to_bits());
    }

    #[test]
    fn toxicity_long_weight_one_uses_the_twenty_event_markout_only() {
        let mut c = cfg();
        c.toxicity_long_weight = 1.0;
        let mut st = SignalState::new(&c);
        let a = alpha_from_halflife(c.markout_halflife_events);

        st.on_book(&mid_book(100));
        st.on_own_fill(Side::Ask, Px(101), qty(1));
        for _ in 0..19 {
            st.on_book(&mid_book(102));
        }
        // +5 adverse is 1; the +20 completion uses adverse 2 only.
        st.on_book(&mid_book(103));
        let expected = a * 2.0;
        assert_eq!(st.adverse_ask.to_bits(), expected.to_bits());
    }
}
