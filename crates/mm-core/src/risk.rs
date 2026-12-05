//! The risk gate. The only place an [`Approved`] command is constructed.

use std::collections::VecDeque;
use std::num::NonZeroU32;

use crate::config::RiskConfig;
use crate::domain::{Approved, Command, Nanos, Px, Side};
use crate::oms::Exposure;

/// Length of the sliding rate-limit window.
const ONE_SECOND_NS: u64 = 1_000_000_000;

/// Whether the gate is accepting places.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GateState {
    #[default]
    Active,
    Killed,
}

/// Everything the gate needs for one decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RiskContext {
    pub now: Nanos,
    pub exposure: Exposure,
    pub fair: f64,
    pub sigma: f64,
    pub best_bid: Option<Px>,
    pub best_ask: Option<Px>,
    pub own_bid: Option<Px>,
    pub own_ask: Option<Px>,
    pub last_book_at: Option<Nanos>,
    pub equity: i64,
    pub has_violation: bool,
}

/// Filters commands, never adds or grows one.
#[derive(Debug, Clone)]
pub struct RiskGate {
    cfg: RiskConfig,
    state: GateState,
    message_times: VecDeque<Nanos>,
    /// Highest equity seen while the gate was active. `None` until the first
    /// check. Starting from the first equity seen (rather than zero) keeps a
    /// negative starting equity from looking like drawdown.
    peak_equity: Option<i64>,
}

impl RiskGate {
    pub fn new(cfg: &RiskConfig) -> Self {
        Self {
            cfg: cfg.clone(),
            state: GateState::Active,
            message_times: VecDeque::new(),
            peak_equity: None,
        }
    }

    /// Check commands in order against a running copy of exposure.
    ///
    /// The gate may shrink or drop a command, never add, grow, or reorder one.
    pub fn check(&mut self, cmds: &[Command], ctx: &RiskContext, out: &mut Vec<Approved>) {
        // Kill latch first, so a violation or drawdown in this context stops
        // every place below. Cancels still pass (they reduce risk).
        self.latch(ctx);
        self.evict_old(ctx.now);

        let mut running = ctx.exposure;
        let mut own_bid = ctx.own_bid;
        let mut own_ask = ctx.own_ask;

        for cmd in cmds {
            match cmd {
                Command::Cancel { .. } => {
                    // Rule 1: a cancel always passes, and counts toward the
                    // rate window even though it is never dropped.
                    out.push(Approved(cmd.clone()));
                    self.message_times.push_back(ctx.now);
                }
                Command::Place {
                    id,
                    side,
                    px,
                    qty,
                    post_only,
                } => {
                    // Rule 2: killed gate drops every place.
                    if self.state == GateState::Killed {
                        continue;
                    }
                    // Rule 3: stale or missing book data drops every place.
                    if self.is_stale(ctx) {
                        continue;
                    }
                    // Rule 4: clamp to the per-order cap.
                    let mut qty = qty.get().min(self.cfg.max_order_qty);
                    if qty == 0 {
                        continue;
                    }
                    // Rule 5: shrink to fit the position limit.
                    let available = match side {
                        Side::Bid => self.cfg.max_position.saturating_sub(running.worst_long),
                        Side::Ask => self.cfg.max_position.saturating_add(running.worst_short),
                    };
                    if available <= 0 {
                        continue;
                    }
                    if i64::from(qty) > available {
                        let Ok(shrunken) = u32::try_from(available) else {
                            continue;
                        };
                        qty = shrunken;
                        if qty == 0 {
                            continue;
                        }
                    }
                    // Rule 6: open-order cap.
                    if running.open_orders.saturating_add(1) > self.cfg.max_open_orders {
                        continue;
                    }
                    // Rule 7: price band. The sigma-scaled band is capped by
                    // `max_band_ticks`, so a corrupted sigma cannot open it.
                    if !ctx.fair.is_finite() || !ctx.sigma.is_finite() {
                        continue;
                    }
                    let band = (self.cfg.price_band_sigmas * ctx.sigma)
                        .max(self.cfg.min_band_ticks as f64)
                        .min(self.cfg.max_band_ticks.max(0) as f64);
                    let distance = (px.0 as f64 - ctx.fair).abs();
                    if distance > band {
                        continue;
                    }
                    // Rule 7b: a non-positive or unrepresentable price cannot
                    // come from a sane quote. Check the cash arithmetic too, so
                    // a huge price cannot overflow `px * qty` downstream.
                    if px.0 <= 0 {
                        continue;
                    }
                    if px
                        .0
                        .checked_mul(i64::from(self.cfg.max_order_qty))
                        .is_none()
                    {
                        continue;
                    }
                    // Rule 8: never cross our own working quote.
                    match side {
                        Side::Bid => {
                            if let Some(ask) = own_ask
                                && *px >= ask
                            {
                                continue;
                            }
                        }
                        Side::Ask => {
                            if let Some(bid) = own_bid
                                && *px <= bid
                            {
                                continue;
                            }
                        }
                    }
                    // Rule 9: post-only orders must not cross the public book.
                    if *post_only {
                        match side {
                            Side::Bid => {
                                if let Some(ask) = ctx.best_ask
                                    && *px >= ask
                                {
                                    continue;
                                }
                            }
                            Side::Ask => {
                                if let Some(bid) = ctx.best_bid
                                    && *px <= bid
                                {
                                    continue;
                                }
                            }
                        }
                    }
                    // Rule 10: sliding-window rate limit. Dropped places are
                    // not recorded; approved ones are.
                    if self.window_len() >= u64::from(self.cfg.max_msgs_per_sec) {
                        continue;
                    }
                    let Some(approved_qty) = NonZeroU32::new(qty) else {
                        continue;
                    };
                    out.push(Approved(Command::Place {
                        id: *id,
                        side: *side,
                        px: *px,
                        qty: approved_qty,
                        post_only: *post_only,
                    }));
                    self.message_times.push_back(ctx.now);

                    // Update the running view so a later command in this batch
                    // cannot jointly breach a limit.
                    let qty_i = i64::from(qty);
                    match side {
                        Side::Bid => {
                            running.open_buy = running.open_buy.saturating_add(qty_i);
                            running.worst_long = running.position.saturating_add(running.open_buy);
                            own_bid = Some(match own_bid {
                                Some(bid) => bid.max(*px),
                                None => *px,
                            });
                        }
                        Side::Ask => {
                            running.open_sell = running.open_sell.saturating_add(qty_i);
                            running.worst_short =
                                running.position.saturating_sub(running.open_sell);
                            own_ask = Some(match own_ask {
                                Some(ask) => ask.min(*px),
                                None => *px,
                            });
                        }
                    }
                    running.open_orders = running.open_orders.saturating_add(1);
                }
            }
        }
    }

    pub fn state(&self) -> GateState {
        self.state
    }

    pub fn is_stale(&self, ctx: &RiskContext) -> bool {
        match ctx.last_book_at {
            None => true,
            Some(last) => ctx.now.0.saturating_sub(last.0) > self.cfg.stale_after_ns,
        }
    }

    /// Update peak equity and latch the gate if drawdown or a violation calls
    /// for it. Once killed, the gate stays killed.
    fn latch(&mut self, ctx: &RiskContext) {
        if self.state == GateState::Killed {
            return;
        }
        let peak = match self.peak_equity {
            Some(previous) => previous.max(ctx.equity),
            None => ctx.equity,
        };
        self.peak_equity = Some(peak);
        let drawdown = peak.saturating_sub(ctx.equity);
        if ctx.has_violation || drawdown > self.cfg.max_drawdown {
            self.state = GateState::Killed;
        }
    }

    /// Drop rate-window entries that have fallen out of `(now - 1s, now]`.
    fn evict_old(&mut self, now: Nanos) {
        loop {
            let expired = match self.message_times.front() {
                Some(time) => time.0.saturating_add(ONE_SECOND_NS) <= now.0,
                None => false,
            };
            if !expired {
                break;
            }
            self.message_times.pop_front();
        }
    }

    fn window_len(&self) -> u64 {
        u64::try_from(self.message_times.len()).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{OrderId, Px, Qty};
    use crate::oms::Exposure;

    fn cfg() -> RiskConfig {
        RiskConfig {
            max_position: 10,
            max_order_qty: 5,
            max_open_orders: 3,
            price_band_sigmas: 2.0,
            min_band_ticks: 3,
            max_msgs_per_sec: 100,
            stale_after_ns: 1_000,
            max_drawdown: 50,
            max_band_ticks: i64::MAX / 4,
        }
    }

    fn exposure(position: i64, open_buy: i64, open_sell: i64, open_orders: u32) -> Exposure {
        Exposure {
            position,
            open_buy,
            open_sell,
            worst_long: position + open_buy,
            worst_short: position - open_sell,
            open_orders,
        }
    }

    fn base_ctx() -> RiskContext {
        RiskContext {
            now: Nanos(10_000),
            exposure: Exposure::default(),
            fair: 100.0,
            sigma: 1.0,
            best_bid: Some(Px(99)),
            best_ask: Some(Px(101)),
            own_bid: None,
            own_ask: None,
            last_book_at: Some(Nanos(9_999)),
            equity: 1_000,
            has_violation: false,
        }
    }

    fn place(id: u64, side: Side, px: i64, qty: u32, post_only: bool) -> Command {
        Command::Place {
            id: OrderId(id),
            side,
            px: Px(px),
            qty: Qty::new(qty).expect("quantity must be nonzero"),
            post_only,
        }
    }

    fn cancel(id: u64) -> Command {
        Command::Cancel { id: OrderId(id) }
    }

    fn run(gate: &mut RiskGate, ctx: &RiskContext, cmds: &[Command]) -> Vec<Command> {
        let mut out = Vec::new();
        gate.check(cmds, ctx, &mut out);
        out.into_iter()
            .map(|approved| approved.into_command())
            .collect()
    }

    fn approved_qty(cmd: &Command) -> u32 {
        match cmd {
            Command::Place { qty, .. } => qty.get(),
            Command::Cancel { .. } => 0,
        }
    }

    #[test]
    fn cancel_is_always_approved_even_when_killed_and_stale() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.has_violation = true;
        ctx.last_book_at = None;
        let out = run(
            &mut gate,
            &ctx,
            &[cancel(1), place(2, Side::Bid, 100, 1, true)],
        );
        assert_eq!(out, vec![cancel(1)]);
        assert_eq!(gate.state(), GateState::Killed);
    }

    #[test]
    fn killed_gate_drops_places() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.has_violation = true;
        let out = run(&mut gate, &ctx, &[place(1, Side::Bid, 100, 1, true)]);
        assert!(out.is_empty());
        assert_eq!(gate.state(), GateState::Killed);
    }

    #[test]
    fn stale_book_drops_places() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.last_book_at = None;
        assert!(run(&mut gate, &ctx, &[place(1, Side::Bid, 100, 1, true)]).is_empty());

        // Age beyond stale_after_ns.
        let mut ctx2 = base_ctx();
        ctx2.now = Nanos(10_000);
        ctx2.last_book_at = Some(Nanos(8_000));
        assert!(gate.is_stale(&ctx2));
        assert!(run(&mut gate, &ctx2, &[place(2, Side::Bid, 100, 1, true)]).is_empty());

        // Exactly at the threshold is still fresh.
        let mut ctx3 = base_ctx();
        ctx3.last_book_at = Some(Nanos(9_000));
        assert!(!gate.is_stale(&ctx3));
    }

    #[test]
    fn qty_is_clamped_to_max_order_qty() {
        let mut gate = RiskGate::new(&cfg());
        let out = run(
            &mut gate,
            &base_ctx(),
            &[place(1, Side::Bid, 100, 50, true)],
        );
        assert_eq!(approved_qty(&out[0]), 5);
    }

    #[test]
    fn bid_position_limit_shrinks_then_drops() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        // worst_long = 8, so only 2 lots fit under max_position = 10.
        ctx.exposure = exposure(0, 8, 0, 1);
        let out = run(&mut gate, &ctx, &[place(1, Side::Bid, 100, 5, true)]);
        assert_eq!(approved_qty(&out[0]), 2);

        // No room at all: dropped.
        ctx.exposure = exposure(0, 10, 0, 1);
        let out = run(&mut gate, &ctx, &[place(2, Side::Bid, 100, 5, true)]);
        assert!(out.is_empty());
    }

    #[test]
    fn ask_position_limit_shrinks_then_drops() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        // worst_short = -8, so only 2 lots fit above -max_position.
        ctx.exposure = exposure(0, 0, 8, 1);
        let out = run(&mut gate, &ctx, &[place(1, Side::Ask, 100, 5, true)]);
        assert_eq!(approved_qty(&out[0]), 2);

        ctx.exposure = exposure(0, 0, 10, 1);
        let out = run(&mut gate, &ctx, &[place(2, Side::Ask, 100, 5, true)]);
        assert!(out.is_empty());
    }

    #[test]
    fn two_bids_shrink_against_the_running_limit() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        // Four lots fit. The first bid of 3 leaves 1 for the second.
        ctx.exposure = exposure(0, 6, 0, 0);
        let out = run(
            &mut gate,
            &ctx,
            &[
                place(1, Side::Bid, 99, 3, true),
                place(2, Side::Bid, 98, 3, true),
            ],
        );
        assert_eq!(out.len(), 2);
        assert_eq!(approved_qty(&out[0]), 3);
        assert_eq!(approved_qty(&out[1]), 1);

        // With 5 lots each and 5 free, the first fills the limit and the
        // second is dropped.
        let mut gate = RiskGate::new(&cfg());
        ctx.exposure = exposure(0, 5, 0, 0);
        let out = run(
            &mut gate,
            &ctx,
            &[
                place(1, Side::Bid, 99, 5, true),
                place(2, Side::Bid, 98, 5, true),
            ],
        );
        assert_eq!(out.len(), 1);
        assert_eq!(approved_qty(&out[0]), 5);
    }

    #[test]
    fn open_order_limit_drops_places() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.exposure = exposure(0, 0, 0, 3);
        let out = run(&mut gate, &ctx, &[place(1, Side::Bid, 100, 1, true)]);
        assert!(out.is_empty());
    }

    #[test]
    fn price_band_drops_outside_and_non_finite() {
        let mut gate = RiskGate::new(&cfg());
        // Band is max(2 * 1.0, 3) = 3 ticks.
        assert!(run(&mut gate, &base_ctx(), &[place(1, Side::Bid, 200, 1, true)]).is_empty());
        assert_eq!(
            run(
                &mut gate,
                &base_ctx(),
                &[place(2, Side::Bid, 102, 1, false)]
            )
            .len(),
            1
        );

        let mut bad_fair = base_ctx();
        bad_fair.fair = f64::NAN;
        assert!(run(&mut gate, &bad_fair, &[place(3, Side::Bid, 100, 1, true)]).is_empty());

        let mut bad_sigma = base_ctx();
        bad_sigma.sigma = f64::INFINITY;
        assert!(run(&mut gate, &bad_sigma, &[place(4, Side::Bid, 100, 1, true)]).is_empty());
    }

    #[test]
    fn absolute_band_caps_the_sigma_scaled_band() {
        let mut config = cfg();
        config.price_band_sigmas = 1e6;
        config.min_band_ticks = 1;
        config.max_band_ticks = 7;
        let mut gate = RiskGate::new(&config);
        // Fair is 100, so these bids sit 7 and 8 ticks away. The sigma-scaled
        // band is effectively infinite, so only the absolute cap applies.
        assert_eq!(
            run(&mut gate, &base_ctx(), &[place(1, Side::Bid, 93, 1, true)]).len(),
            1
        );
        assert!(run(&mut gate, &base_ctx(), &[place(2, Side::Bid, 92, 1, true)]).is_empty());
    }

    #[test]
    fn non_positive_and_overflowing_prices_are_dropped() {
        let mut config = cfg();
        config.price_band_sigmas = 1.0;
        config.min_band_ticks = 1;
        config.max_band_ticks = i64::MAX;
        let mut gate = RiskGate::new(&config);

        assert!(run(&mut gate, &base_ctx(), &[place(1, Side::Bid, 0, 1, true)]).is_empty());
        assert!(run(&mut gate, &base_ctx(), &[place(2, Side::Bid, -5, 1, true)]).is_empty());

        // A giant price with fair next to it passes the band and positivity
        // checks, but `px * max_order_qty` would overflow.
        let mut ctx = base_ctx();
        ctx.fair = (i64::MAX / 2) as f64;
        ctx.best_bid = Some(Px(i64::MAX / 4));
        ctx.best_ask = Some(Px(i64::MAX));
        let px = i64::MAX / 2;
        assert!(run(&mut gate, &ctx, &[place(3, Side::Bid, px, 1, false)]).is_empty());
    }

    #[test]
    fn self_cross_is_dropped() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.own_ask = Some(Px(100));
        assert!(run(&mut gate, &ctx, &[place(1, Side::Bid, 100, 1, true)]).is_empty());
        assert_eq!(
            run(&mut gate, &ctx, &[place(2, Side::Bid, 99, 1, true)]).len(),
            1
        );

        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.own_bid = Some(Px(100));
        assert!(run(&mut gate, &ctx, &[place(3, Side::Ask, 100, 1, true)]).is_empty());
        assert_eq!(
            run(&mut gate, &ctx, &[place(4, Side::Ask, 101, 1, true)]).len(),
            1
        );
    }

    #[test]
    fn running_own_quote_blocks_a_second_crossing_place() {
        let mut gate = RiskGate::new(&cfg());
        let out = run(
            &mut gate,
            &base_ctx(),
            &[
                place(1, Side::Bid, 100, 1, true),
                place(2, Side::Ask, 100, 1, true),
            ],
        );
        assert_eq!(out, vec![place(1, Side::Bid, 100, 1, true)]);
    }

    #[test]
    fn post_only_respects_the_public_book() {
        let mut gate = RiskGate::new(&cfg());
        // post-only bid at the best ask is rejected.
        assert!(run(&mut gate, &base_ctx(), &[place(1, Side::Bid, 101, 1, true)]).is_empty());
        // The same price is fine when the order is not post-only.
        assert_eq!(
            run(
                &mut gate,
                &base_ctx(),
                &[place(2, Side::Bid, 101, 1, false)]
            )
            .len(),
            1
        );
        // post-only ask at the best bid is rejected.
        assert!(run(&mut gate, &base_ctx(), &[place(3, Side::Ask, 99, 1, true)]).is_empty());
    }

    #[test]
    fn rate_limit_drops_places_but_not_cancels() {
        let mut config = cfg();
        config.max_msgs_per_sec = 2;
        let mut gate = RiskGate::new(&config);
        let out = run(
            &mut gate,
            &base_ctx(),
            &[
                place(1, Side::Bid, 100, 1, true),
                place(2, Side::Bid, 99, 1, true),
                place(3, Side::Bid, 98, 1, true),
            ],
        );
        assert_eq!(out.len(), 2);

        // A cancel is still approved at the limit, and it counts.
        let out = run(
            &mut gate,
            &base_ctx(),
            &[cancel(4), place(5, Side::Bid, 97, 1, true)],
        );
        assert_eq!(out, vec![cancel(4)]);

        // One second later the window has slid and places pass again.
        let mut later = base_ctx();
        later.now = Nanos(10_000 + ONE_SECOND_NS);
        later.last_book_at = Some(Nanos(later.now.0 - 1));
        let out = run(&mut gate, &later, &[place(6, Side::Bid, 98, 1, true)]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn drawdown_latches_the_kill_switch() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.equity = 1_000;
        assert_eq!(
            run(&mut gate, &ctx, &[place(1, Side::Bid, 100, 1, true)]).len(),
            1
        );

        // Drawdown of 100 exceeds max_drawdown = 50.
        let mut drawdown = base_ctx();
        drawdown.equity = 900;
        assert!(run(&mut gate, &drawdown, &[place(2, Side::Bid, 100, 1, true)]).is_empty());
        assert_eq!(gate.state(), GateState::Killed);

        // Even a recovered equity does not clear the latch.
        let mut recovered = base_ctx();
        recovered.equity = 2_000;
        assert!(run(&mut gate, &recovered, &[place(3, Side::Bid, 100, 1, true)]).is_empty());
        assert_eq!(gate.state(), GateState::Killed);
    }

    #[test]
    fn violation_latches_the_kill_switch() {
        let mut gate = RiskGate::new(&cfg());
        let mut ctx = base_ctx();
        ctx.has_violation = true;
        assert!(run(&mut gate, &ctx, &[place(1, Side::Bid, 100, 1, true)]).is_empty());
        assert_eq!(gate.state(), GateState::Killed);

        let mut clean = base_ctx();
        clean.has_violation = false;
        assert!(run(&mut gate, &clean, &[place(2, Side::Bid, 100, 1, true)]).is_empty());
        assert_eq!(gate.state(), GateState::Killed);
    }

    #[test]
    fn drawdown_is_measured_from_the_highest_equity() {
        let mut config = cfg();
        config.max_drawdown = 100;
        let mut gate = RiskGate::new(&config);
        let mut ctx = base_ctx();
        ctx.equity = 500;
        let _ = run(&mut gate, &ctx, &[]);
        // New peak, no drawdown yet.
        ctx.equity = 600;
        let _ = run(&mut gate, &ctx, &[]);
        assert_eq!(gate.state(), GateState::Active);
        // 501 is within max_drawdown from the 600 peak.
        ctx.equity = 501;
        let _ = run(&mut gate, &ctx, &[]);
        assert_eq!(gate.state(), GateState::Active);
        // 499 is more than 100 below the peak.
        ctx.equity = 499;
        let _ = run(&mut gate, &ctx, &[]);
        assert_eq!(gate.state(), GateState::Killed);
    }
}
