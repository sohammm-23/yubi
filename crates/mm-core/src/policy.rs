//! Quoting policies.

use serde::{Deserialize, Serialize};

use crate::domain::{Position, QuoteSide, Quotes};
use crate::signals::{MAX_A, MAX_K, MIN_A, MIN_K, Signals};

/// Any quote price beyond this many ticks from zero is treated as a broken
/// estimator, not a tradeable price. The simulator starts at 10,000 ticks, so
/// this is four orders of magnitude away from any sane quote.
const MAX_ABS_QUOTE_TICKS: f64 = 1e9;

/// A closed set of quoting policies. The learner's portfolio is plain data.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Policy {
    Glft(GlftParams),
    Defensive(DefensiveParams),
}

/// Guéant (2017) closed-form market-making parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlftParams {
    pub gamma: f64,
    pub spread_mult: f64,
    pub flow_weight: f64,
    pub toxicity_weight: f64,
    pub jump_widen_sigmas: f64,
    pub size: u32,
}

/// A fixed-width fallback quote.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefensiveParams {
    pub half_spread_sigmas: f64,
    pub size: u32,
}

/// Guéant's closed-form half-spreads.
///
/// Returns `(delta_bid, delta_ask)` in ticks for inventory `q`.
///
/// Invalid inputs (non-positive `gamma`, a non-finite `sigma` or `q`) return
/// `(NaN, NaN)`, which [`Policy::quote`] turns into "quote no side". `A` and
/// `k` are clamped to the same admissible range the intensity fit uses, so a
/// pathological fit cannot shrink `A` towards zero and inflate `omega`.
pub fn glft_deltas(gamma: f64, sigma: f64, a: f64, k: f64, q: f64) -> (f64, f64) {
    let a = a.clamp(MIN_A, MAX_A);
    let k = k.clamp(MIN_K, MAX_K);
    if !(gamma.is_finite() && gamma > 0.0) || !sigma.is_finite() || !q.is_finite() || !a.is_finite()
    {
        return (f64::NAN, f64::NAN);
    }
    let c = (1.0 / gamma) * (1.0 + gamma / k).ln();
    let omega =
        ((gamma * sigma * sigma) / (2.0 * a * k) * (1.0 + gamma / k).powf(k / gamma + 1.0)).sqrt();
    let delta_bid = c + ((2.0 * q + 1.0) / 2.0) * omega;
    let delta_ask = c - ((2.0 * q - 1.0) / 2.0) * omega;
    if delta_bid.is_finite() && delta_ask.is_finite() {
        (delta_bid, delta_ask)
    } else {
        (f64::NAN, f64::NAN)
    }
}

impl Policy {
    /// Quote both sides given the current signals and inventory.
    pub fn quote(&self, s: &Signals, position: Position, max_position: i64) -> Quotes {
        match self {
            Policy::Glft(p) => {
                let centre = s.microprice + p.flow_weight * (s.fair - s.microprice);
                let q = position.0 as f64;
                let (delta_bid, delta_ask) = glft_deltas(p.gamma, s.sigma, s.a, s.k, q);
                let jump = if s.jump_guard {
                    p.jump_widen_sigmas * s.sigma
                } else {
                    0.0
                };
                let delta_bid = delta_bid + p.toxicity_weight * s.adverse_bid + jump;
                let delta_ask = delta_ask + p.toxicity_weight * s.adverse_ask + jump;
                Quotes {
                    bid: side_or_none(
                        position.0 >= max_position,
                        centre - p.spread_mult * delta_bid,
                        p.size,
                    ),
                    ask: side_or_none(
                        position.0 <= -max_position,
                        centre + p.spread_mult * delta_ask,
                        p.size,
                    ),
                }
            }
            Policy::Defensive(p) => {
                let half = p.half_spread_sigmas * s.sigma;
                Quotes {
                    bid: side_or_none(position.0 >= max_position, s.fair - half, p.size),
                    ask: side_or_none(position.0 <= -max_position, s.fair + half, p.size),
                }
            }
        }
    }

    /// The configured size for one side.
    pub fn size(&self) -> u32 {
        match self {
            Policy::Glft(p) => p.size,
            Policy::Defensive(p) => p.size,
        }
    }
}

/// Build a quote side, dropping it when inventory is at the limit, the size is
/// zero, the price is not finite, or the price is absurd.
fn side_or_none(blocked: bool, px: f64, qty: u32) -> Option<QuoteSide> {
    if blocked || qty == 0 || !px.is_finite() || px.abs() > MAX_ABS_QUOTE_TICKS {
        None
    } else {
        Some(QuoteSide { px, qty })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Px;

    fn approx(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    fn signals(microprice: f64, fair: f64, sigma: f64) -> Signals {
        Signals {
            fair,
            microprice,
            sigma,
            flow: 0.0,
            flow_impact: 0.0,
            a: 1.0,
            k: 1.5,
            adverse_bid: 0.0,
            adverse_ask: 0.0,
            jump_guard: false,
            best_bid: Some(Px(microprice as i64)),
            best_ask: Some(Px(fair as i64)),
        }
    }

    fn glft() -> GlftParams {
        GlftParams {
            gamma: 0.1,
            spread_mult: 1.0,
            flow_weight: 0.0,
            toxicity_weight: 0.0,
            jump_widen_sigmas: 2.0,
            size: 5,
        }
    }

    fn require(side: Option<QuoteSide>) -> QuoteSide {
        match side {
            Some(s) => s,
            None => panic!("expected a quote side"),
        }
    }

    #[test]
    fn glft_matches_hand_computed_values() {
        let cases = [
            (0.1, 1.0, 1.0, 1.5, 0.0, 0.798_366_800, 0.798_366_800),
            (0.1, 1.0, 1.0, 1.5, 2.0, 1.410_293_153, 0.186_440_446),
            (0.05, 2.0, 0.8, 0.5, -3.0, -0.205_192_826, 4.862_158_588),
        ];
        for &(g, s, a, k, q, want_bid, want_ask) in &cases {
            let (bid, ask) = glft_deltas(g, s, a, k, q);
            assert!(
                approx(bid, want_bid, 1e-6),
                "bid {bid} != {want_bid} for ({g},{s},{a},{k},{q})"
            );
            assert!(
                approx(ask, want_ask, 1e-6),
                "ask {ask} != {want_ask} for ({g},{s},{a},{k},{q})"
            );
        }
    }

    #[test]
    fn glft_is_skew_symmetric_in_inventory() {
        let cases = [
            (0.1, 1.0, 1.0, 1.5, 0.0),
            (0.1, 1.0, 1.0, 1.5, 2.0),
            (0.05, 2.0, 0.8, 0.5, -3.0),
            (0.2, 0.5, 1.2, 2.0, 7.0),
        ];
        for &(g, s, a, k, q) in &cases {
            let (bid_at_q, _) = glft_deltas(g, s, a, k, q);
            let (_, ask_at_neg_q) = glft_deltas(g, s, a, k, -q);
            assert!(
                approx(bid_at_q, ask_at_neg_q, 1e-9),
                "{bid_at_q} != {ask_at_neg_q} for q={q}"
            );
        }
    }

    #[test]
    fn glft_total_spread_is_inventory_invariant() {
        let (g, s, a, k): (f64, f64, f64, f64) = (0.1, 1.0, 1.0, 1.5);
        let c = (1.0 / g) * (1.0 + g / k).ln();
        let omega = ((g * s * s) / (2.0 * a * k) * (1.0 + g / k).powf(k / g + 1.0)).sqrt();
        let expected = 2.0 * c + omega;

        for q in [0.0, 1.0, -2.0, 5.5] {
            let (bid, ask) = glft_deltas(g, s, a, k, q);
            assert!(approx(bid + ask, expected, 1e-9), "q={q}");
        }

        // Because the total spread is positive, the quoted bid stays below the
        // quoted ask even with non-negative toxicity terms.
        let policy = Policy::Glft(glft());
        let quotes = policy.quote(&signals(100.0, 100.0, 1.0), Position(0), 20);
        assert!(require(quotes.bid).px < require(quotes.ask).px);
    }

    #[test]
    fn policy_respects_position_limits() {
        let policy = Policy::Glft(glft());
        let s = signals(100.0, 100.0, 1.0);

        let at_max = policy.quote(&s, Position(20), 20);
        assert!(at_max.bid.is_none());
        assert!(at_max.ask.is_some());

        let at_min = policy.quote(&s, Position(-20), 20);
        assert!(at_min.ask.is_none());
        assert!(at_min.bid.is_some());

        let defensive = Policy::Defensive(DefensiveParams {
            half_spread_sigmas: 1.5,
            size: 1,
        });
        assert!(defensive.quote(&s, Position(20), 20).bid.is_none());
        assert!(defensive.quote(&s, Position(-20), 20).ask.is_none());
    }

    #[test]
    fn jump_guard_widens_both_sides() {
        let policy = Policy::Glft(GlftParams {
            spread_mult: 1.5,
            jump_widen_sigmas: 2.0,
            ..glft()
        });
        let mut s = signals(100.0, 100.0, 1.0);

        s.jump_guard = false;
        let calm = policy.quote(&s, Position(0), 20);
        s.jump_guard = true;
        let guarded = policy.quote(&s, Position(0), 20);

        let widen = 2.0 * 1.0 * 1.5;
        let calm_bid = require(calm.bid).px;
        let guarded_bid = require(guarded.bid).px;
        let calm_ask = require(calm.ask).px;
        let guarded_ask = require(guarded.ask).px;
        assert!(approx(calm_bid - guarded_bid, widen, 1e-9));
        assert!(approx(guarded_ask - calm_ask, widen, 1e-9));
    }

    #[test]
    fn flow_weight_moves_centre_by_flow_impact_times_flow() {
        let flow_impact = 2.0;
        let flow = 0.5;
        let mut s = signals(100.0, 101.0, 1.0);
        s.flow_impact = flow_impact;
        s.flow = flow;

        let microprice_only = Policy::Glft(GlftParams {
            flow_weight: 0.0,
            ..glft()
        });
        let full_flow = Policy::Glft(GlftParams {
            flow_weight: 1.0,
            ..glft()
        });

        let a = microprice_only.quote(&s, Position(0), 20);
        let b = full_flow.quote(&s, Position(0), 20);
        let shift = flow_impact * flow;

        assert!(approx(require(b.bid).px - require(a.bid).px, shift, 1e-9));
        assert!(approx(require(b.ask).px - require(a.ask).px, shift, 1e-9));
    }

    #[test]
    fn non_finite_prices_are_dropped() {
        let s = signals(f64::NAN, f64::NAN, 1.0);
        let policy = Policy::Glft(glft());
        let quotes = policy.quote(&s, Position(0), 20);
        assert!(quotes.bid.is_none());
        assert!(quotes.ask.is_none());
    }

    #[test]
    fn glft_rejects_invalid_parameters() {
        for (g, sigma, a, k) in [
            (0.0, 1.0, 1.0, 1.5),
            (-0.1, 1.0, 1.0, 1.5),
            (f64::NAN, 1.0, 1.0, 1.5),
            (0.1, f64::INFINITY, 1.0, 1.5),
            (0.1, 1.0, f64::NAN, 1.5),
            (0.1, 1.0, 1.0, f64::NAN),
        ] {
            let (bid, ask) = glft_deltas(g, sigma, a, k, 0.0);
            assert!(bid.is_nan() && ask.is_nan(), "({g},{sigma},{a},{k})");
        }
    }

    #[test]
    fn glft_clamps_a_and_k_to_the_admissible_range() {
        let clamped = glft_deltas(0.1, 1.0, MIN_A, MAX_K, 1.0);
        let wild = glft_deltas(0.1, 1.0, 0.0, 100.0, 1.0);
        assert!(approx(clamped.0, wild.0, 1e-9));
        assert!(approx(clamped.1, wild.1, 1e-9));
        // Without the floor, A -> 0 would make omega diverge.
        assert!(wild.0.is_finite() && wild.1.is_finite());
    }

    #[test]
    fn absurd_quotes_are_dropped() {
        // An enormous sigma against the smallest admissible A.
        let mut s = signals(100.0, 100.0, 1e9);
        s.a = 1e-6;
        s.k = 0.1;
        let quotes = Policy::Glft(glft()).quote(&s, Position(0), 20);
        assert!(quotes.bid.is_none());
        assert!(quotes.ask.is_none());

        // A corrupted toxicity estimate must not leak through either.
        let mut s = signals(100.0, 100.0, 1.0);
        s.adverse_bid = 1e12;
        s.adverse_ask = 1e12;
        let toxic = Policy::Glft(GlftParams {
            toxicity_weight: 1.0,
            ..glft()
        });
        let quotes = toxic.quote(&s, Position(0), 20);
        assert!(quotes.bid.is_none());
        assert!(quotes.ask.is_none());
    }

    #[test]
    fn size_reports_the_configured_size() {
        assert_eq!(Policy::Glft(glft()).size(), 5);
        assert_eq!(
            Policy::Defensive(DefensiveParams {
                half_spread_sigmas: 1.5,
                size: 1,
            })
            .size(),
            1
        );
    }
}
