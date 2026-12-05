//! Hedge learner over a portfolio of quoting policies.
//!
//! Every expert keeps an independent *shadow book*: the inventory and cash it
//! would hold if the agent had followed that policy. Counterfactual fills are
//! optimistic — they ignore queue position and our own market impact — so the
//! weights are a relative ranking, not a PnL estimate.

use crate::config::LearnerConfig;
use crate::domain::{Position, Px, Qty, QuoteSide, Quotes, Side, TapeTrade};
use crate::policy::Policy;
use crate::signals::Signals;

/// One expert's counterfactual book.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShadowBook {
    pub inventory: i64,
    pub cash_ticks: f64,
    pub last_mark: f64,
}

/// Exponential-weights learner with forgetting.
#[derive(Debug, Clone)]
pub struct Learner {
    cfg: LearnerConfig,
    max_position: i64,
    books: Vec<ShadowBook>,
    /// What each expert quoted at the previous decision, using its own shadow
    /// inventory. Used to score counterfactual fills.
    last_quotes: Vec<Quotes>,
    /// What each expert would quote now against the *real* inventory. Reused
    /// every decision so `decide` does not allocate.
    real_quotes: Vec<Quotes>,
    /// Per-decision rewards, reused so the reward computation does not
    /// allocate.
    rewards: Vec<f64>,
    losses: Vec<f64>,
    weights: Vec<f64>,
    scale: f64,
    /// False until the first [`Learner::decide`]; the first one has no
    /// mark-to-market change to reward.
    initialised: bool,
}

impl Learner {
    pub fn new(cfg: &LearnerConfig, max_position: i64) -> Self {
        let n = cfg.portfolio.len();
        let uniform = if n == 0 { 0.0 } else { 1.0 / n as f64 };
        Self {
            cfg: cfg.clone(),
            max_position,
            books: vec![ShadowBook::default(); n],
            last_quotes: vec![Quotes::default(); n],
            real_quotes: vec![Quotes::default(); n],
            rewards: vec![0.0; n],
            losses: vec![0.0; n],
            weights: vec![uniform; n],
            scale: 1.0,
            initialised: false,
        }
    }

    /// Score every expert against a public tape print.
    ///
    /// Does nothing when the agent is configured to score its own fills
    /// instead of the public tape (`use_tape = false`).
    pub fn on_trade(&mut self, t: &TapeTrade) {
        if !self.cfg.use_tape {
            return;
        }
        for (book, quotes) in self.books.iter_mut().zip(self.last_quotes.iter()) {
            match t.aggressor {
                // A buyer lifts offers: experts quoting at or below the print
                // sell at their own ask.
                Side::Bid => {
                    let Some(ask) = quotes.ask else {
                        continue;
                    };
                    if ask.px > t.px.0 as f64 {
                        continue;
                    }
                    let room = book.inventory.saturating_add(self.max_position);
                    let q = i64::from(t.qty.get()).min(i64::from(ask.qty)).min(room);
                    if q <= 0 {
                        continue;
                    }
                    let q32 = q as u32;
                    book.inventory -= i64::from(q32);
                    book.cash_ticks += f64::from(q32) * ask.px;
                }
                // A seller hits bids: experts quoting at or above the print
                // buy at their own bid.
                Side::Ask => {
                    let Some(bid) = quotes.bid else {
                        continue;
                    };
                    if bid.px < t.px.0 as f64 {
                        continue;
                    }
                    let room = self.max_position.saturating_sub(book.inventory);
                    let q = i64::from(t.qty.get()).min(i64::from(bid.qty)).min(room);
                    if q <= 0 {
                        continue;
                    }
                    let q32 = q as u32;
                    book.inventory += i64::from(q32);
                    book.cash_ticks -= f64::from(q32) * bid.px;
                }
            }
        }
    }

    /// Score every expert against one of our fills (`use_tape = false` mode).
    ///
    /// An expert is filled only when its previous quote on that side was at
    /// least as aggressive as our fill price, which keeps the counterfactual
    /// book on the right side of the trade.
    pub fn on_own_fill(&mut self, side: Side, px: Px, qty: Qty) {
        for (book, quotes) in self.books.iter_mut().zip(self.last_quotes.iter()) {
            let quote = match side {
                Side::Bid => quotes.bid,
                Side::Ask => quotes.ask,
            };
            let Some(quote) = quote else {
                continue;
            };
            let aggressive = match side {
                Side::Bid => quote.px >= px.0 as f64,
                Side::Ask => quote.px <= px.0 as f64,
            };
            if !aggressive {
                continue;
            }
            let room = match side {
                Side::Bid => self.max_position.saturating_sub(book.inventory),
                Side::Ask => book.inventory.saturating_add(self.max_position),
            };
            let q = i64::from(qty.get()).min(i64::from(quote.qty)).min(room);
            if q <= 0 {
                continue;
            }
            let q32 = q as u32;
            match side {
                Side::Bid => {
                    book.inventory += i64::from(q32);
                    book.cash_ticks -= f64::from(q32) * quote.px;
                }
                Side::Ask => {
                    book.inventory -= i64::from(q32);
                    book.cash_ticks += f64::from(q32) * quote.px;
                }
            }
        }
    }

    /// Update the weights and return the combined float quote targets.
    pub fn decide(&mut self, s: &Signals, position: Position) -> Quotes {
        let n = self.books.len();
        if n == 0 {
            return Quotes::default();
        }
        let mark = s.fair;

        // Step 1: mark-to-market reward since the previous decision. The first
        // decision has no previous mark, so every reward is zero.
        if self.initialised {
            for (book, reward) in self.books.iter_mut().zip(self.rewards.iter_mut()) {
                let value = book.cash_ticks + book.inventory as f64 * mark;
                *reward = value - book.last_mark;
                book.last_mark = value;
            }
        } else {
            for (book, reward) in self.books.iter_mut().zip(self.rewards.iter_mut()) {
                book.last_mark = book.cash_ticks + book.inventory as f64 * mark;
                *reward = 0.0;
            }
            self.initialised = true;
        }

        // Steps 2–4. Move the reward buffer out and back so `update` can take
        // `&mut self` without aliasing it; both operations are O(1).
        let rewards = std::mem::take(&mut self.rewards);
        self.update(&rewards);
        self.rewards = rewards;

        // Step 5: what each expert would quote next (shadow inventory) and now
        // against the real inventory. Two rewrites of the same preallocated
        // buffers, so no allocation.
        for ((book, last), policy) in self
            .books
            .iter()
            .zip(self.last_quotes.iter_mut())
            .zip(self.cfg.portfolio.iter())
        {
            *last = policy.quote(s, Position(book.inventory), self.max_position);
        }
        for (real, policy) in self.real_quotes.iter_mut().zip(self.cfg.portfolio.iter()) {
            *real = policy.quote(s, position, self.max_position);
        }

        // Step 6: combine.
        combine(&self.weights, &self.real_quotes)
    }

    /// Steps 2–4 of the decision: scale, losses, weights.
    ///
    /// `rewards` is the mark-to-market change of each expert since the last
    /// decision. Factored out so tests can feed synthetic reward streams.
    fn update(&mut self, rewards: &[f64]) {
        let n = self.losses.len();
        if n == 0 {
            return;
        }
        let usable = rewards.len().min(n);
        let rewards = &rewards[..usable];

        // Step 2: EWMA of the mean absolute reward, with a floor so a quiet
        // stretch never divides by zero.
        let a = alpha_from_halflife(self.cfg.scale_halflife);
        let mean_abs = if usable == 0 {
            0.0
        } else {
            rewards.iter().map(|r| r.abs()).sum::<f64>() / usable as f64
        };
        self.scale = (1.0 - a) * self.scale + a * mean_abs;
        let scale = self.scale.max(1e-9);

        // Step 3: forget the old loss, then subtract the scaled reward.
        let mut min_loss = f64::INFINITY;
        for (loss, &reward) in self.losses.iter_mut().zip(rewards.iter()) {
            *loss = self.cfg.forget * *loss - reward / scale;
            if *loss < min_loss {
                min_loss = *loss;
            }
        }

        // Step 4: exponential weights, normalised. A non-finite total (e.g. a
        // reward so large that every exponential underflows) falls back to
        // uniform.
        let mut total = 0.0;
        for (weight, &loss) in self.weights.iter_mut().zip(self.losses.iter()) {
            let value = (-self.cfg.eta * (loss - min_loss)).exp();
            *weight = value;
            total += value;
        }
        if total.is_finite() && total > 0.0 {
            for weight in &mut self.weights {
                *weight /= total;
            }
        } else {
            let uniform = 1.0 / n as f64;
            self.weights.fill(uniform);
        }
    }

    /// Current expert weights, in portfolio order.
    pub fn weights(&self) -> &[f64] {
        &self.weights
    }

    /// The configured portfolio.
    pub fn policies(&self) -> &[Policy] {
        &self.cfg.portfolio
    }
}

/// Combine real per-side quotes by weight.
///
/// A side is quoted only when the experts quoting it hold more than half the
/// total weight; otherwise the weighted average would be controlled by a
/// minority. Price is the weighted mean and size is the weighted mean rounded
/// up to at least one lot.
fn combine(weights: &[f64], real: &[Quotes]) -> Quotes {
    Quotes {
        bid: combine_side(weights, real, Side::Bid),
        ask: combine_side(weights, real, Side::Ask),
    }
}

fn combine_side(weights: &[f64], real: &[Quotes], side: Side) -> Option<QuoteSide> {
    let mut weight_sum = 0.0;
    let mut price_sum = 0.0;
    let mut qty_sum = 0.0;
    for (&weight, quote) in weights.iter().zip(real.iter()) {
        let quote = match side {
            Side::Bid => quote.bid,
            Side::Ask => quote.ask,
        };
        if let Some(quote) = quote {
            weight_sum += weight;
            price_sum += weight * quote.px;
            qty_sum += weight * f64::from(quote.qty);
        }
    }
    if weight_sum <= 0.5 {
        return None;
    }
    let px = price_sum / weight_sum;
    if !px.is_finite() {
        return None;
    }
    let qty = (qty_sum / weight_sum).round();
    Some(QuoteSide {
        px,
        qty: if qty >= 1.0 { qty as u32 } else { 1 },
    })
}

/// EWMA weight for a half-life measured in decisions.
fn alpha_from_halflife(halflife: f64) -> f64 {
    if halflife <= 0.0 {
        1.0
    } else if !halflife.is_finite() {
        0.0
    } else {
        1.0 - 0.5_f64.powf(1.0 / halflife)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LearnerConfig;
    use crate::policy::{DefensiveParams, GlftParams};

    fn approx(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    fn cfg(portfolio: Vec<Policy>) -> LearnerConfig {
        LearnerConfig {
            eta: 0.1,
            forget: 0.99,
            scale_halflife: 1.0,
            use_tape: true,
            portfolio,
        }
    }

    fn defensive(half_spread_sigmas: f64, size: u32) -> Policy {
        Policy::Defensive(DefensiveParams {
            half_spread_sigmas,
            size,
        })
    }

    fn signals() -> Signals {
        Signals {
            fair: 100.0,
            microprice: 100.0,
            sigma: 1.0,
            flow: 0.0,
            flow_impact: 0.0,
            a: 1.0,
            k: 1.5,
            adverse_bid: 0.0,
            adverse_ask: 0.0,
            jump_guard: false,
            best_bid: Some(Px(99)),
            best_ask: Some(Px(101)),
        }
    }

    fn qty(n: u32) -> Qty {
        match Qty::new(n) {
            Some(q) => q,
            None => panic!("quantity must be positive"),
        }
    }

    fn side_quote(quotes: Quotes, side: Side) -> QuoteSide {
        let q = match side {
            Side::Bid => quotes.bid,
            Side::Ask => quotes.ask,
        };
        match q {
            Some(q) => q,
            None => panic!("expected a quote on {side:?}"),
        }
    }

    fn max_weight(learner: &Learner) -> (usize, f64) {
        let mut best = 0usize;
        let mut value = f64::NEG_INFINITY;
        for (index, &w) in learner.weights().iter().enumerate() {
            if w > value {
                value = w;
                best = index;
            }
        }
        (best, value)
    }

    #[test]
    fn hedge_shifts_weight_to_the_best_expert() {
        // Three identical policies; only their weights differ after training.
        let mut learner = Learner::new(
            &cfg(vec![
                defensive(1.0, 1),
                defensive(1.0, 1),
                defensive(1.0, 1),
            ]),
            10,
        );
        for _ in 0..300 {
            learner.update(&[0.0, 1.0, 0.0]);
        }
        let (best, weight) = max_weight(&learner);
        assert_eq!(best, 1);
        assert!(weight > 0.9, "best weight was {weight}");
    }

    #[test]
    fn hedge_returns_after_a_regime_switch() {
        let n = 400u32;
        let mut forgetting = Learner::new(
            &cfg(vec![
                defensive(1.0, 1),
                defensive(1.0, 1),
                defensive(1.0, 1),
            ]),
            10,
        );
        for _ in 0..n {
            forgetting.update(&[0.0, 1.0, 0.0]);
        }
        let mut switch_steps = 0u32;
        for step in 0..500u32 {
            forgetting.update(&[1.0, 0.0, 0.0]);
            switch_steps = step + 1;
            if forgetting.weights()[0] > 0.9 {
                break;
            }
        }
        assert!(
            forgetting.weights()[0] > 0.9,
            "weight did not return after {switch_steps} steps"
        );

        // With no forgetting the old losses linger and the switch takes longer.
        let mut sticky = Learner::new(
            &cfg(vec![
                defensive(1.0, 1),
                defensive(1.0, 1),
                defensive(1.0, 1),
            ]),
            10,
        );
        sticky.cfg.forget = 1.0;
        for _ in 0..n {
            sticky.update(&[0.0, 1.0, 0.0]);
        }
        let mut sticky_steps = 0u32;
        for step in 0..5_000u32 {
            sticky.update(&[1.0, 0.0, 0.0]);
            sticky_steps = step + 1;
            if sticky.weights()[0] > 0.9 {
                break;
            }
        }
        assert!(
            sticky.weights()[0] > 0.9,
            "sticky weight never returned after {sticky_steps} steps"
        );
        assert!(
            sticky_steps > switch_steps,
            "forget=1.0 ({sticky_steps}) should take longer than forget=0.99 ({switch_steps})"
        );
    }

    #[test]
    fn one_update_matches_hand_computed_weights() {
        let mut c = cfg(vec![defensive(1.0, 1), defensive(1.0, 1)]);
        c.eta = 1.0;
        c.forget = 0.0;
        // An infinite half-life freezes scale at its initial value of 1.0.
        c.scale_halflife = f64::INFINITY;
        let mut learner = Learner::new(&c, 10);

        learner.update(&[1.0, 0.0]);

        // losses = [-1, 0]; min = -1; weights ∝ exp(-1 * (loss + 1)).
        let a = 1.0 / (1.0 + (-1.0f64).exp());
        let b = (-1.0f64).exp() / (1.0 + (-1.0f64).exp());
        assert!(approx(learner.weights()[0], a, 1e-12));
        assert!(approx(learner.weights()[1], b, 1e-12));
        assert!(approx(
            learner.weights()[0] + learner.weights()[1],
            1.0,
            1e-12
        ));
    }

    #[test]
    fn counterfactual_tape_fills_respect_price_and_limits() {
        let mut learner = Learner::new(&cfg(vec![defensive(1.0, 5)]), 2);
        // Pretend the expert quoted a 101 ask (and a 99 bid) last decision.
        learner.last_quotes[0] = Quotes {
            bid: Some(QuoteSide { px: 99.0, qty: 5 }),
            ask: Some(QuoteSide { px: 101.0, qty: 5 }),
        };

        // A buyer aggressor below the ask does not fill the expert.
        learner.on_trade(&TapeTrade {
            px: Px(100),
            qty: qty(3),
            aggressor: Side::Bid,
        });
        assert_eq!(learner.books[0].inventory, 0);

        // At 102 it sells the trade size at its own ask, capped by the limit.
        learner.on_trade(&TapeTrade {
            px: Px(102),
            qty: qty(3),
            aggressor: Side::Bid,
        });
        assert_eq!(learner.books[0].inventory, -2);
        assert!(approx(learner.books[0].cash_ticks, 202.0, 1e-9));

        // Already at -max_position: no further selling.
        learner.on_trade(&TapeTrade {
            px: Px(103),
            qty: qty(3),
            aggressor: Side::Bid,
        });
        assert_eq!(learner.books[0].inventory, -2);
    }

    #[test]
    fn counterfactual_bid_fills_on_seller_aggression() {
        let mut learner = Learner::new(&cfg(vec![defensive(1.0, 5)]), 2);
        learner.last_quotes[0] = Quotes {
            bid: Some(QuoteSide { px: 99.0, qty: 5 }),
            ask: Some(QuoteSide { px: 101.0, qty: 5 }),
        };
        learner.on_trade(&TapeTrade {
            px: Px(98),
            qty: qty(4),
            aggressor: Side::Ask,
        });
        assert_eq!(learner.books[0].inventory, 2);
        assert!(approx(learner.books[0].cash_ticks, -198.0, 1e-9));
    }

    #[test]
    fn combined_quote_requires_a_majority_of_weight() {
        let weights = [0.5, 0.5];
        let real = [
            Quotes {
                bid: Some(QuoteSide { px: 99.0, qty: 5 }),
                ask: None,
            },
            Quotes {
                bid: Some(QuoteSide { px: 98.0, qty: 5 }),
                ask: Some(QuoteSide { px: 101.0, qty: 5 }),
            },
        ];
        let quotes = combine(&weights, &real);
        // Half the weight quotes the ask, so it is not quoted.
        assert!(quotes.ask.is_none());
        assert!(quotes.bid.is_some());
    }

    #[test]
    fn combined_quote_is_the_weighted_mean() {
        let weights = [0.75, 0.25];
        let real = [
            Quotes {
                bid: Some(QuoteSide { px: 98.0, qty: 4 }),
                ask: Some(QuoteSide { px: 102.0, qty: 4 }),
            },
            Quotes {
                bid: Some(QuoteSide { px: 96.0, qty: 8 }),
                ask: Some(QuoteSide { px: 104.0, qty: 8 }),
            },
        ];
        let quotes = combine(&weights, &real);
        assert!(approx(side_quote(quotes, Side::Bid).px, 97.5, 1e-12));
        assert!(approx(side_quote(quotes, Side::Ask).px, 102.5, 1e-12));
        assert_eq!(side_quote(quotes, Side::Bid).qty, 5);
        assert_eq!(side_quote(quotes, Side::Ask).qty, 5);
    }

    #[test]
    fn own_fills_score_experts_in_fallback_mode() {
        let mut c = cfg(vec![defensive(1.0, 3), defensive(1.0, 3)]);
        c.use_tape = false;
        let mut learner = Learner::new(&c, 10);
        learner.last_quotes[0] = Quotes {
            bid: Some(QuoteSide { px: 99.0, qty: 3 }),
            ask: Some(QuoteSide { px: 101.0, qty: 3 }),
        };
        learner.last_quotes[1] = Quotes {
            bid: Some(QuoteSide { px: 97.0, qty: 3 }),
            ask: Some(QuoteSide { px: 103.0, qty: 3 }),
        };

        // Our ask fills at 102: expert 0's 101 ask is at least as aggressive,
        // while expert 1's 103 is not.
        learner.on_own_fill(Side::Ask, Px(102), qty(2));
        assert_eq!(learner.books[0].inventory, -2);
        assert_eq!(learner.books[1].inventory, 0);

        // Trades are ignored in fallback mode.
        learner.on_trade(&TapeTrade {
            px: Px(200),
            qty: qty(5),
            aggressor: Side::Bid,
        });
        assert_eq!(learner.books[0].inventory, -2);
        assert_eq!(learner.books[1].inventory, 0);
    }

    #[test]
    fn decide_uses_shadow_inventory_for_last_quotes() {
        let mut learner = Learner::new(&cfg(vec![defensive(1.0, 1)]), 10);
        // The expert is long, so its shadow bid should be blocked at the limit.
        learner.books[0].inventory = 10;
        let quotes = learner.decide(&signals(), Position(0));
        assert!(quotes.bid.is_some());
        assert!(learner.last_quotes[0].bid.is_none());
        assert!(learner.last_quotes[0].ask.is_some());
    }

    #[test]
    fn decide_skips_when_the_portfolio_is_empty() {
        let mut learner = Learner::new(&cfg(Vec::new()), 10);
        let quotes = learner.decide(&signals(), Position(0));
        assert!(quotes.bid.is_none());
        assert!(quotes.ask.is_none());
    }

    #[test]
    fn first_decide_has_zero_reward() {
        let mut learner = Learner::new(&cfg(vec![defensive(1.0, 1)]), 10);
        let _ = learner.decide(&signals(), Position(0));
        assert!(approx(learner.books[0].last_mark, 0.0, 1e-12));
        assert!(approx(
            learner.books[0].last_mark,
            learner.books[0].cash_ticks,
            1e-9
        ));
    }

    #[test]
    fn glft_portfolio_produces_a_two_sided_quote() {
        let glft = Policy::Glft(GlftParams {
            gamma: 0.1,
            spread_mult: 1.0,
            flow_weight: 0.0,
            toxicity_weight: 0.0,
            jump_widen_sigmas: 2.0,
            size: 5,
        });
        let mut learner = Learner::new(&cfg(vec![glft]), 10);
        let mut s = signals();
        s.best_bid = Some(Px(99));
        s.best_ask = Some(Px(101));
        let quotes = learner.decide(&s, Position(0));
        let bid = side_quote(quotes, Side::Bid);
        let ask = side_quote(quotes, Side::Ask);
        assert!(bid.px < ask.px);
    }
}
