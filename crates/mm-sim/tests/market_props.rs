//! Integration properties of the deterministic market loop.
//!
//! Every spec here uses `makers: vec![]` (or a single zero-maker market), so
//! the loop never constructs an `Agent`, which is still being implemented by
//! another worker. Once the agent lands the same properties should hold with
//! real makers.

use std::time::Instant;

use mm_sim::adversary::{
    Adversary, BackgroundParams, FlowManipulatorParams, InformedParams, LatencyArbParams,
    NoiseParams, SpooferParams, SweeperParams,
};
use mm_sim::market::{Audit, MarketSpec, adversary_participant, run_with_audit};
use mm_sim::value::ValueParams;

fn value_params(steps: u32) -> ValueParams {
    ValueParams {
        start: 10_000,
        sigma: 0.5,
        jump_prob: 0.01,
        jump_size: 3,
        steps,
    }
}

fn background() -> Adversary {
    Adversary::Background(BackgroundParams {
        levels: 3,
        size: 5,
        spread_ticks: 5,
        lag_steps: 2,
        refresh_steps: 5,
    })
}

fn all_seven() -> Vec<Adversary> {
    vec![
        background(),
        Adversary::Noise(NoiseParams {
            rate: 0.8,
            size: 2,
            distance_ticks: 3.0,
        }),
        Adversary::Informed(InformedParams {
            rate: 0.3,
            horizon: 10,
            size: 2,
            min_edge_ticks: 1,
        }),
        Adversary::LatencyArb(LatencyArbParams {
            latency_us: 50,
            size: 2,
        }),
        Adversary::Sweeper(SweeperParams {
            rate: 0.05,
            size: 6,
            levels: 2,
        }),
        Adversary::Spoofer(SpooferParams {
            rate: 0.05,
            size: 20,
            distance_ticks: 1,
            cancel_after_steps: 3,
        }),
        Adversary::FlowManipulator(FlowManipulatorParams {
            rate: 0.02,
            size: 1,
            push_len: 4,
            push_ticks: 2,
        }),
    ]
}

fn spec(seed: u64, steps: u32, adversaries: Vec<Adversary>) -> MarketSpec {
    MarketSpec {
        seed,
        steps,
        step_ns: 1_000_000,
        value: value_params(steps),
        informed_schedule: vec![(40, 0.4), (80, 0.02)],
        maker_fee_ticks: 0,
        taker_fee_ticks: 1,
        our_latency_ns: 500_000,
        rival_latency_ns: 1_000_000,
        adversaries,
        makers: Vec::new(),
    }
}

/// The value path is generated before the adversary list is used, so appending
/// an adversary at the end cannot change it.
#[test]
fn value_path_is_independent_of_adversaries() {
    let base = spec(9, 120, all_seven());
    let mut grown = base.clone();
    grown.adversaries.push(Adversary::Sweeper(SweeperParams {
        rate: 0.5,
        size: 4,
        levels: 1,
    }));

    let (_, a) = run_with_audit(&base);
    let (_, b) = run_with_audit(&grown);
    assert_eq!(a.value, b.value);
    // Appending cannot change the streams of the participants before it.
    assert_eq!(a.tops.len(), b.tops.len());
}

#[test]
fn same_spec_is_byte_identical() {
    let spec = spec(11, 120, all_seven());
    let (log_a, audit_a) = run_with_audit(&spec);
    let (log_b, audit_b) = run_with_audit(&spec);

    assert_eq!(log_a, log_b);
    assert_eq!(audit_a.tops, audit_b.tops);
    assert_eq!(audit_a.trades, audit_b.trades);
    assert!(!audit_a.trades.is_empty(), "the mix should trade");
}

#[test]
fn different_seed_changes_the_run() {
    let a = spec(11, 120, all_seven());
    let b = spec(12, 120, all_seven());
    let (_, audit_a) = run_with_audit(&a);
    let (_, audit_b) = run_with_audit(&b);
    // With zero makers the run log is empty by construction, so the seed
    // difference shows up in the book and trade records.
    assert_ne!(audit_a.tops, audit_b.tops);
    assert_ne!(audit_a.trades, audit_b.trades);
}

#[test]
fn background_keeps_both_sides_populated() {
    let spec = spec(5, 80, vec![background()]);
    let (_, audit) = run_with_audit(&spec);
    assert!(audit.tops.len() >= 2);
    for (step, view) in audit.tops.iter().enumerate().skip(1) {
        assert!(
            view.bid.is_some(),
            "bid side empty at step {step}: {view:?}"
        );
        assert!(
            view.ask.is_some(),
            "ask side empty at step {step}: {view:?}"
        );
    }
}

#[test]
fn cash_and_position_are_conserved_across_all_participants() {
    let spec = spec(3, 150, all_seven());
    let (_, audit) = run_with_audit(&spec);
    assert!(!audit.trades.is_empty());
    assert_eq!(audit.cash_total(), 0, "cash must balance");
    assert_eq!(audit.position_total(), 0, "position must balance");
    // Fees are booked separately and never break the cash identity.
    assert_eq!(audit.fees.values().copied().sum::<i64>(), 0);
}

/// Markout, at the informed trader's own horizon, of every fill it took.
///
/// Simulator PnL marks at the final value, which washes out a short-horizon
/// informational edge. The markout at the horizon is the meaningful measure
/// and is positive by construction when the adversary is truly informed.
fn informed_markout(audit: &Audit, informed: u32, horizon: u32) -> (i64, u32) {
    let mut pnl = 0;
    let mut count = 0;
    for trade in &audit.trades {
        let signed = if trade.taker == informed {
            trade.aggressor.sign()
        } else if trade.maker == informed {
            trade.aggressor.opposite().sign()
        } else {
            continue;
        };
        let mark = audit.value.at(trade.step.saturating_add(horizon)).round() as i64;
        pnl += signed * i64::from(trade.qty) * (mark - trade.px.0);
        count += 1;
    }
    (pnl, count)
}

#[test]
fn informed_flow_earns_its_edge_against_the_background() {
    let horizon = 20;
    let mut total = 0;
    for seed in 1..=3 {
        let mut spec = spec(
            seed,
            300,
            vec![
                Adversary::Background(BackgroundParams {
                    levels: 2,
                    size: 10,
                    spread_ticks: 1,
                    lag_steps: 0,
                    refresh_steps: 1,
                }),
                Adversary::Informed(InformedParams {
                    rate: 0.5,
                    horizon,
                    size: 2,
                    min_edge_ticks: 1,
                }),
            ],
        );
        spec.informed_schedule.clear();
        let (_, audit) = run_with_audit(&spec);

        let informed = adversary_participant(1);
        let (pnl, fills) = informed_markout(&audit, informed, horizon);
        assert!(fills > 0, "seed {seed}: informed should trade");
        assert!(pnl > 0, "seed {seed}: informed markout {pnl} <= 0");
        total += pnl;
    }
    assert!(total > 0);
}

#[test]
fn throughput_zero_makers() {
    let spec = spec(1, 3_000, all_seven());
    let started = Instant::now();
    let (log, audit) = run_with_audit(&spec);
    let elapsed = started.elapsed();
    let per_second = f64::from(spec.steps) / elapsed.as_secs_f64();
    println!(
        "mm-sim throughput: {} steps in {:?} ({per_second:.0} steps/s), {} trades, {} fills",
        spec.steps,
        elapsed,
        audit.trades.len(),
        log.fills.len()
    );
    assert_eq!(audit.tops.len(), spec.steps as usize);
}

/// Rebuild every participant's cash and position from the trade list with the
/// buyer-pays rule and compare with the simulator's ledger. Regression test for
/// a sign bug where the maker was always credited, even when it bought.
fn assert_ledger_matches_trades(audit: &Audit) {
    use std::collections::BTreeMap;
    let mut cash: BTreeMap<u32, i64> = BTreeMap::new();
    let mut position: BTreeMap<u32, i64> = BTreeMap::new();
    for t in &audit.trades {
        let notional = t.px.0 * i64::from(t.qty);
        let lots = i64::from(t.qty);
        let taker_sign = t.aggressor.sign();
        *cash.entry(t.taker).or_insert(0) -= taker_sign * notional;
        *position.entry(t.taker).or_insert(0) += taker_sign * lots;
        *cash.entry(t.maker).or_insert(0) += taker_sign * notional;
        *position.entry(t.maker).or_insert(0) -= taker_sign * lots;
    }
    for (participant, expected) in &cash {
        assert_eq!(
            audit.cash.get(participant).copied().unwrap_or(0),
            *expected,
            "cash of participant {participant}"
        );
    }
    for (participant, expected) in &position {
        assert_eq!(
            audit.position.get(participant).copied().unwrap_or(0),
            *expected,
            "position of participant {participant}"
        );
    }
}

#[test]
fn ledger_matches_trades_buyer_pays() {
    for seed in 1..=3 {
        let (_, audit) = run_with_audit(&spec(seed, 1000, all_seven()));
        assert!(!audit.trades.is_empty());
        assert_ledger_matches_trades(&audit);
    }
}
