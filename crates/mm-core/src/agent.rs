//! The agent entry point.

use crate::config::AgentConfig;
use crate::domain::{
    Approved, BookView, Command, Event, Level, Nanos, Px, Qty, QuoteSide, Side, TargetTicks,
    to_tick,
};
use crate::learner::Learner;
use crate::oms::{Oms, OrderState, Terminal};
use crate::risk::{GateState, RiskContext, RiskGate};
use crate::signals::SignalState;

/// FNV-1a, used only for deterministic state fingerprints. Never used to
/// produce output; `std::collections::hash_map::RandomState` is deliberately
/// avoided because its seed differs between runs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv1a {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub(crate) fn write_u64(&mut self, value: u64) {
        self.write(&value.to_le_bytes());
    }

    pub(crate) fn finish(self) -> u64 {
        self.0
    }
}

/// The complete agent.
#[derive(Debug, Clone)]
pub struct Agent {
    cfg: AgentConfig,
    oms: Oms,
    signals: SignalState,
    learner: Learner,
    risk: RiskGate,
    last_book_at: Option<Nanos>,
    /// The most recent top of book, kept so the risk context can name a best
    /// bid and ask even before the estimators produce a snapshot.
    last_book: BookView,
    /// Equity at the previous decision. Used instead of a computed value when
    /// the fair value is unavailable, so a missing mark cannot look like a
    /// drawdown.
    last_equity: i64,
    /// Reused between events so the hot path does not allocate.
    scratch: Vec<Command>,
}

impl Agent {
    pub fn new(cfg: AgentConfig) -> Self {
        let scratch_cap = usize::try_from(cfg.risk.max_open_orders)
            .unwrap_or(0)
            .saturating_add(4)
            .max(8);
        let signals = SignalState::new(&cfg.signals);
        let learner = Learner::new(&cfg.learner, cfg.risk.max_position);
        let risk = RiskGate::new(&cfg.risk);
        Self {
            cfg,
            oms: Oms::new(),
            signals,
            learner,
            risk,
            last_book_at: None,
            last_book: BookView::default(),
            last_equity: 0,
            scratch: Vec::with_capacity(scratch_cap),
        }
    }

    /// The only entry point. Appends approved commands to `out`.
    pub fn on_event(&mut self, e: &Event, out: &mut Vec<Approved>) {
        // Steps 1 and 2: keep the OMS and the estimators current.
        match e {
            Event::Ack { .. }
            | Event::Fill { .. }
            | Event::CancelAck { .. }
            | Event::Reject { .. } => {
                if let Some(fill) = self.oms.on_event(e) {
                    self.signals.on_own_fill(fill.side, fill.px, fill.qty);
                    if !self.cfg.learner.use_tape {
                        self.learner.on_own_fill(fill.side, fill.px, fill.qty);
                    }
                }
            }
            Event::Book { at, view } => {
                // The signal estimators may see a book with our own resting
                // size removed, so the microprice is not pulled toward the
                // side we are missing. The raw view is kept for the risk
                // gate's post-only checks.
                let signal_view = if self.cfg.quote.exclude_own_from_book {
                    self.book_without_own(view)
                } else {
                    *view
                };
                self.signals.on_book(&signal_view);
                self.last_book_at = Some(*at);
                self.last_book = *view;
            }
            Event::Trade { trade, .. } => {
                self.signals.on_trade(trade);
                self.learner.on_trade(trade);
            }
            Event::Timer { .. } => {}
        }

        // Step 3 starts only on book updates and timers.
        if !matches!(e, Event::Book { .. } | Event::Timer { .. }) {
            return;
        }

        let snapshot = self.signals.snapshot();
        let fair = snapshot.map_or(f64::NAN, |s| s.fair);
        let sigma = snapshot.map_or(f64::NAN, |s| s.sigma);
        // Post-only checks need the real book, so when the signals see a book
        // with our own size removed the gate must use the raw top of book
        // instead. With the neutral quote config the signal snapshot is the
        // raw book (and keeps the previous level across a one-sided update),
        // so keep using it to preserve the pre-knob behaviour exactly.
        let (best_bid, best_ask) = if self.cfg.quote.exclude_own_from_book {
            (
                self.last_book.bid.map(|level| level.px),
                self.last_book.ask.map(|level| level.px),
            )
        } else {
            match snapshot {
                Some(s) => (s.best_bid, s.best_ask),
                None => (
                    self.last_book.bid.map(|level| level.px),
                    self.last_book.ask.map(|level| level.px),
                ),
            }
        };
        let equity = self.equity(fair);
        self.last_equity = equity;
        let ctx = RiskContext {
            now: e.at(),
            exposure: self.oms.exposure(),
            fair,
            sigma,
            best_bid,
            best_ask,
            own_bid: self.oms.own_live_px(Side::Bid),
            own_ask: self.oms.own_live_px(Side::Ask),
            last_book_at: self.last_book_at,
            equity,
            has_violation: !self.oms.violations().is_empty(),
        };

        // Let the gate observe this context even when there is nothing to
        // quote, so drawdown and violations latch promptly. An empty command
        // slice cannot change any output or rate counter.
        self.risk.check(&[], &ctx, out);

        // No fresh book, or a dead gate: pull every resting order.
        if self.risk.state() == GateState::Killed || self.risk.is_stale(&ctx) {
            self.scratch.clear();
            self.oms.cancel_all(&mut self.scratch);
            self.settle(&ctx, out);
            return;
        }

        // Step 3 continues: still warming up, so quote nothing.
        let Some(snapshot) = snapshot else {
            return;
        };

        // Step 4: the learner's combined target in float ticks.
        let quotes = self.learner.decide(&snapshot, self.oms.position());

        // Step 5: round to ticks, widen to the minimum quote distance, then
        // reconcile.
        let mut target = TargetTicks {
            bid: round_quote(quotes.bid, Side::Bid),
            ask: round_quote(quotes.ask, Side::Ask),
        };
        widen_to_min_quote(&mut target, snapshot.fair, self.cfg.quote.min_quote_ticks);
        let bid_delta = target.bid.map(|(px, _)| snapshot.fair - px.0 as f64);
        let ask_delta = target.ask.map(|(px, _)| px.0 as f64 - snapshot.fair);
        self.signals.on_quoting(bid_delta, ask_delta);

        self.scratch.clear();
        let requote_ticks = self.cfg.quote.requote_ticks;
        self.oms
            .reconcile_with(&target, requote_ticks, &mut self.scratch);

        // Step 6: filter through the risk gate, then tell the OMS what it sent.
        self.settle(&ctx, out);
    }

    pub fn oms(&self) -> &Oms {
        &self.oms
    }

    pub fn signals(&self) -> &SignalState {
        &self.signals
    }

    pub fn learner(&self) -> &Learner {
        &self.learner
    }

    pub fn risk(&self) -> &RiskGate {
        &self.risk
    }

    /// Mark-to-market equity in ticks: `cash + position * mark`.
    ///
    /// A non-finite mark (there is no snapshot yet, or the estimators are
    /// broken) returns the last decision's equity rather than poisoning the
    /// drawdown latch.
    pub fn equity(&self, mark: f64) -> i64 {
        if !mark.is_finite() {
            return self.last_equity;
        }
        let cash = self.oms.cash().0 as f64;
        let position = self.oms.position().0 as f64;
        (cash + position * mark).round() as i64
    }

    /// Deterministic fingerprint of OMS and gate state, for the interleaving
    /// checker.
    pub fn fingerprint(&self) -> u64 {
        let mut hash = Fnv1a::new();
        for order in self.oms.orders() {
            hash.write_u64(order.id.0);
            hash.write_u64(match order.side {
                Side::Bid => 0,
                Side::Ask => 1,
            });
            hash.write(&order.px.0.to_le_bytes());
            hash.write_u64(u64::from(order.qty.get()));
            hash.write_u64(u64::from(order.filled));
            hash.write_u64(state_code(order.state));
        }
        hash.write(&self.oms.position().0.to_le_bytes());
        hash.write(&self.oms.cash().0.to_le_bytes());
        hash.write_u64(match self.risk.state() {
            GateState::Active => 0,
            GateState::Killed => 1,
        });
        // `as` is safe here: the violation log is bounded by the run length.
        hash.write_u64(self.oms.violations().len() as u64);
        hash.finish()
    }

    pub fn gate_state(&self) -> GateState {
        self.risk.state()
    }

    /// The top of book with our own resting size at the touch price removed.
    ///
    /// A side whose whole displayed quantity is ours becomes `None`, which the
    /// signal estimators read as "no level on this side" and skip the
    /// microprice update for. Allocation-free: `BookView` is `Copy`.
    fn book_without_own(&self, view: &BookView) -> BookView {
        BookView {
            bid: view.bid.and_then(|level| {
                let qty = level
                    .qty
                    .saturating_sub(self.oms.own_remaining_at(Side::Bid, level.px));
                if qty == 0 {
                    None
                } else {
                    Some(Level { px: level.px, qty })
                }
            }),
            ask: view.ask.and_then(|level| {
                let qty = level
                    .qty
                    .saturating_sub(self.oms.own_remaining_at(Side::Ask, level.px));
                if qty == 0 {
                    None
                } else {
                    Some(Level { px: level.px, qty })
                }
            }),
        }
    }

    /// Run the risk gate over `scratch`, record what passed, and clear the
    /// buffer.
    fn settle(&mut self, ctx: &RiskContext, out: &mut Vec<Approved>) {
        let start = out.len();
        self.risk.check(&self.scratch, ctx, out);
        let mut index = start;
        while index < out.len() {
            self.oms.on_sent(out[index].command());
            index += 1;
        }
        self.scratch.clear();
    }
}

/// Convert a float quote side to ticks and lots. Any invalid component drops
/// the whole side.
fn round_quote(quote: Option<QuoteSide>, side: Side) -> Option<(Px, Qty)> {
    let quote = quote?;
    let px = to_tick(quote.px, side)?;
    let qty = Qty::new(quote.qty)?;
    Some((px, qty))
}

/// Push each quote at least `min_quote_ticks` away from fair value, widening
/// only. A bid never sits above `floor(fair) - min_quote_ticks` and an ask
/// never below `ceil(fair) + min_quote_ticks`.
fn widen_to_min_quote(target: &mut TargetTicks, fair: f64, min_quote_ticks: i64) {
    if min_quote_ticks <= 0 || !fair.is_finite() {
        return;
    }
    let floor_fair = fair.floor();
    let ceil_fair = fair.ceil();
    if let Some((px, _)) = target.bid.as_mut() {
        // `floor_fair` is finite and in i64 range for any usable fair value.
        let limit = (floor_fair as i64).saturating_sub(min_quote_ticks);
        if px.0 > limit {
            px.0 = limit;
        }
    }
    if let Some((px, _)) = target.ask.as_mut() {
        let limit = (ceil_fair as i64).saturating_add(min_quote_ticks);
        if px.0 < limit {
            px.0 = limit;
        }
    }
}

/// Stable discriminant for the fingerprint, including the terminal kind.
fn state_code(state: OrderState) -> u64 {
    match state {
        OrderState::PendingNew => 0,
        OrderState::Live => 1,
        OrderState::PendingCancel => 2,
        OrderState::Done(Terminal::Filled) => 3,
        OrderState::Done(Terminal::Cancelled) => 4,
        OrderState::Done(Terminal::Rejected) => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LearnerConfig, RiskConfig, SignalConfig};
    use crate::domain::{Level, Position, Qty};
    use crate::policy::{DefensiveParams, Policy};

    const FAIR: i64 = 10_000;

    fn cfg(warmup_events: u32) -> AgentConfig {
        AgentConfig {
            quote: crate::config::QuoteConfig::NEUTRAL,
            signals: SignalConfig {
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
                warmup_events,
                min_sigma: 0.05,
                max_sigma: 1e9,
                fair_clamp_ticks: 1e9,
                toxicity_long_weight: 0.0,
            },
            learner: LearnerConfig {
                eta: 0.1,
                forget: 0.99,
                scale_halflife: 500.0,
                use_tape: true,
                portfolio: vec![Policy::Defensive(DefensiveParams {
                    half_spread_sigmas: 2.0,
                    size: 1,
                })],
            },
            risk: RiskConfig {
                max_position: 20,
                max_order_qty: 5,
                max_open_orders: 4,
                price_band_sigmas: 8.0,
                min_band_ticks: 25,
                max_msgs_per_sec: 200,
                stale_after_ns: 200_000_000,
                max_drawdown: 5_000,
                max_band_ticks: i64::MAX / 4,
            },
        }
    }

    fn book_event(at: u64) -> Event {
        Event::Book {
            at: Nanos(at),
            view: BookView {
                bid: Some(Level {
                    px: Px(FAIR - 1),
                    qty: 5,
                }),
                ask: Some(Level {
                    px: Px(FAIR + 1),
                    qty: 5,
                }),
            },
        }
    }

    fn qty(n: u32) -> Qty {
        match Qty::new(n) {
            Some(q) => q,
            None => panic!("quantity must be positive"),
        }
    }

    fn places(out: &[Approved]) -> Vec<(Side, Px, Qty, crate::domain::OrderId)> {
        let mut found = Vec::new();
        for approved in out {
            if let Command::Place {
                id, side, px, qty, ..
            } = approved.command()
            {
                found.push((*side, *px, *qty, *id));
            }
        }
        found
    }

    fn drive_to_first_quotes(warmup: u32) -> (Agent, Vec<Approved>) {
        let mut agent = Agent::new(cfg(warmup));
        let mut out = Vec::new();
        for step in 0..warmup.saturating_sub(1) {
            out.clear();
            agent.on_event(&book_event(u64::from(step)), &mut out);
            assert!(out.is_empty(), "unexpected output before warm-up");
        }
        out.clear();
        agent.on_event(&book_event(u64::from(warmup.saturating_sub(1))), &mut out);
        (agent, out)
    }

    #[test]
    fn warmup_produces_no_output() {
        let mut agent = Agent::new(cfg(5));
        let mut out = Vec::new();
        for step in 0..4u64 {
            out.clear();
            agent.on_event(&book_event(step), &mut out);
            assert!(out.is_empty());
        }
        out.clear();
        agent.on_event(&book_event(4), &mut out);
        assert_eq!(places(&out).len(), 2);
    }

    #[test]
    fn book_after_warmup_quotes_both_sides_around_fair() {
        let (agent, out) = drive_to_first_quotes(2);
        let found = places(&out);
        assert_eq!(found.len(), 2);

        let mut bid = None;
        let mut ask = None;
        for (side, px, _, _) in &found {
            match side {
                Side::Bid => bid = Some(*px),
                Side::Ask => ask = Some(*px),
            }
        }
        let bid = match bid {
            Some(px) => px,
            None => panic!("no bid placed"),
        };
        let ask = match ask {
            Some(px) => px,
            None => panic!("no ask placed"),
        };
        assert!(bid.0 < FAIR && ask.0 > FAIR);
        for approved in &out {
            match approved.command() {
                Command::Place { post_only, .. } => assert!(*post_only),
                Command::Cancel { .. } => panic!("unexpected cancel"),
            }
        }
        assert_eq!(agent.gate_state(), GateState::Active);
    }

    #[test]
    fn fill_updates_the_oms_position() {
        let (mut agent, out) = drive_to_first_quotes(1);
        let (side, px, ordered_qty, id) = places(&out)[0];
        assert_eq!(side, Side::Bid);
        agent.on_event(
            &Event::Fill {
                at: Nanos(10),
                id,
                side,
                px,
                qty: ordered_qty,
            },
            &mut Vec::new(),
        );
        assert_eq!(
            agent.oms().position(),
            Position(i64::from(ordered_qty.get()))
        );
        assert!(agent.oms().violations().is_empty());
    }

    #[test]
    fn stale_timer_cancels_everything_and_places_nothing() {
        let (mut agent, out) = drive_to_first_quotes(1);
        assert_eq!(places(&out).len(), 2);
        let stale_at = 200_000_001;
        let mut timer_out = Vec::new();
        agent.on_event(
            &Event::Timer {
                at: Nanos(stale_at),
            },
            &mut timer_out,
        );
        assert!(!timer_out.is_empty());
        for approved in &timer_out {
            assert!(matches!(approved.command(), Command::Cancel { .. }));
        }
        assert!(agent.oms().own_live_px(Side::Bid).is_some());
        // The orders are now pending cancel, so a second timer is a no-op.
        let mut second = Vec::new();
        agent.on_event(
            &Event::Timer {
                at: Nanos(stale_at + 1),
            },
            &mut second,
        );
        assert!(second.is_empty());
    }

    #[test]
    fn unknown_fill_kills_the_gate_and_stops_quotes() {
        let (mut agent, out) = drive_to_first_quotes(1);
        assert_eq!(places(&out).len(), 2);

        agent.on_event(
            &Event::Fill {
                at: Nanos(10),
                id: crate::domain::OrderId(9_999),
                side: Side::Bid,
                px: Px(FAIR),
                qty: qty(1),
            },
            &mut Vec::new(),
        );
        assert_eq!(agent.gate_state(), GateState::Active);

        let mut after = Vec::new();
        agent.on_event(&book_event(11), &mut after);
        assert_eq!(agent.gate_state(), GateState::Killed);
        assert!(places(&after).is_empty());

        let mut again = Vec::new();
        agent.on_event(&book_event(12), &mut again);
        assert!(places(&again).is_empty());
    }

    #[test]
    fn reconcile_keeps_an_unchanged_quote() {
        let (mut agent, out) = drive_to_first_quotes(1);
        let found = places(&out);
        assert_eq!(found.len(), 2);

        for (side, px, ordered_qty, id) in &found {
            agent.on_event(
                &Event::Ack {
                    at: Nanos(1),
                    id: *id,
                },
                &mut Vec::new(),
            );
            let _ = (side, px, ordered_qty);
        }

        let mut unchanged = Vec::new();
        agent.on_event(&book_event(1_000), &mut unchanged);
        assert!(unchanged.is_empty());
    }

    #[test]
    fn min_quote_ticks_widens_both_quotes() {
        let mut config = cfg(1);
        config.quote.min_quote_ticks = 2;
        let mut agent = Agent::new(config);
        let mut out = Vec::new();
        agent.on_event(&book_event(0), &mut out);

        let found = places(&out);
        assert_eq!(found.len(), 2);
        let mut bid = None;
        let mut ask = None;
        for (side, px, _, _) in &found {
            match side {
                Side::Bid => bid = Some(*px),
                Side::Ask => ask = Some(*px),
            }
        }
        // Fair is FAIR, so a two-tick minimum pins the bid at FAIR - 2 and the
        // ask at FAIR + 2 even though the policy wanted one tick either way.
        assert_eq!(bid, Some(Px(FAIR - 2)));
        assert_eq!(ask, Some(Px(FAIR + 2)));
    }

    #[test]
    fn excluding_own_size_removes_it_from_the_microprice() {
        let mut config = cfg(1);
        config.quote.exclude_own_from_book = true;
        let mut agent = Agent::new(config);

        // First book establishes a microprice of FAIR (symmetric top of book).
        agent.on_event(&book_event(0), &mut Vec::new());
        let first = agent.signals().snapshot().expect("snapshot");
        assert!((first.microprice - FAIR as f64).abs() < 1e-9);

        // Our own bid is the entire displayed bid level at FAIR - 3.
        let id = agent.oms.next_id();
        agent.oms.on_sent(&Command::Place {
            id,
            side: Side::Bid,
            px: Px(FAIR - 3),
            qty: qty(3),
            post_only: true,
        });
        let view = BookView {
            bid: Some(Level {
                px: Px(FAIR - 3),
                qty: 3,
            }),
            ask: Some(Level {
                px: Px(FAIR + 1),
                qty: 5,
            }),
        };
        agent.on_event(&Event::Book { at: Nanos(1), view }, &mut Vec::new());

        let s = agent.signals().snapshot().expect("snapshot");
        // Removing the whole bid level leaves no bid, so the microprice keeps
        // its previous value instead of drifting toward the ask.
        assert!(
            (s.microprice - FAIR as f64).abs() < 1e-9,
            "microprice {} should stay at {FAIR}",
            s.microprice
        );
        // The raw book would have moved it well below FAIR.
        let raw = ((FAIR - 3) as f64 * 5.0 + (FAIR + 1) as f64 * 3.0) / 8.0;
        assert!((s.microprice - raw).abs() > 0.1);
    }

    #[test]
    fn fingerprint_is_deterministic_for_the_same_sequence() {
        let (agent_a, _) = drive_to_first_quotes(1);
        let (agent_b, _) = drive_to_first_quotes(1);
        assert_eq!(agent_a.fingerprint(), agent_b.fingerprint());

        let mut agent_c = Agent::new(cfg(1));
        let mut out = Vec::new();
        agent_c.on_event(&book_event(0), &mut out);
        assert_ne!(agent_a.fingerprint(), 0);
    }

    #[test]
    fn equity_marks_cash_plus_position() {
        let agent = Agent::new(cfg(1));
        assert_eq!(agent.equity(FAIR as f64), 0);
        assert_eq!(agent.equity(f64::NAN), 0);
    }
}
