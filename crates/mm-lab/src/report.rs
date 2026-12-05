//! Statistical reports and attribution.

use hdrhistogram::Histogram;
use mm_sim::market::RunLog;
use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

/// Upper bound recorded in the latency histogram: 10 seconds in nanoseconds.
const LATENCY_MAX_NS: u64 = 10_000_000_000;
/// Default number of bootstrap resamples (see `docs/SPEC.md` §8.5).
const DEFAULT_RESAMPLES: u32 = 2_000;

/// Mean and 95% bootstrap confidence interval.
///
/// The interval is a percentile bootstrap: `resamples` means are drawn with
/// replacement (size `n`) using a `ChaCha8Rng` seeded from `seed`, then sorted
/// and read at the 2.5% / 97.5% nearest-rank percentiles.
///
/// An empty input has no meaningful mean, so `(0.0, 0.0, 0.0)` is returned and
/// documented here rather than panicking. A single sample yields
/// `(x, x, x)` because every resample is that sample.
pub fn bootstrap_ci(xs: &[i64], resamples: u32, seed: u64) -> (f64, f64, f64) {
    let n = xs.len();
    if n == 0 {
        return (0.0, 0.0, 0.0);
    }
    let mean = mean_f64(xs);
    if n == 1 || resamples == 0 {
        return (mean, mean, mean);
    }

    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut means = Vec::with_capacity(resamples as usize);
    for _ in 0..resamples {
        let mut sum = 0i64;
        for _ in 0..n {
            let index = rng.random_range(0..n);
            sum += xs[index];
        }
        means.push(sum as f64 / n as f64);
    }
    // Sequential accumulation above and a stable sort here keep the result
    // byte-identical for a given input and seed.
    means.sort_by(f64::total_cmp);

    let lo = percentile_sorted(&means, 0.025);
    let hi = percentile_sorted(&means, 0.975);
    (mean, lo, hi)
}

/// The nearest-rank `p`-quantile of an already sorted, non-empty slice.
///
/// `p` is in `[0, 1]`. Rank is `ceil(p * len)` clamped to `1..=len`.
fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    let len = sorted.len();
    let rank = (p * len as f64).ceil();
    let index = if rank <= 0.0 {
        0
    } else {
        (rank as usize).saturating_sub(1).min(len - 1)
    };
    sorted[index]
}

/// Arithmetic mean as `f64`.
fn mean_f64(xs: &[i64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.iter().map(|&x| x as f64).sum::<f64>() / xs.len() as f64
}

/// Mean over standard deviation of per-run PnL.
///
/// Uses the sample standard deviation (`n - 1` denominator). Returns `0.0`
/// when there are fewer than two samples or when the deviation is zero, since
/// Sharpe is undefined in both cases.
pub fn sharpe(xs: &[i64]) -> f64 {
    let n = xs.len();
    if n < 2 {
        return 0.0;
    }
    let mean = mean_f64(xs);
    let variance = xs
        .iter()
        .map(|&x| {
            let deviation = x as f64 - mean;
            deviation * deviation
        })
        .sum::<f64>()
        / (n - 1) as f64;
    let std_dev = variance.sqrt();
    if std_dev.abs() <= f64::EPSILON {
        return 0.0;
    }
    mean / std_dev
}

/// Largest peak-to-trough fall in an equity curve.
///
/// The result is non-negative: each point is compared against the highest peak
/// seen so far and the largest drop is kept. An empty curve has no drawdown.
pub fn max_drawdown(equity: &[i64]) -> i64 {
    let mut peak = i64::MIN;
    let mut worst = 0i64;
    for &value in equity {
        if value > peak {
            peak = value;
        }
        let drop = peak - value;
        if drop > worst {
            worst = drop;
        }
    }
    worst
}

/// Signed PnL decomposition over a run's fills.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Attribution {
    pub spread: f64,
    pub adverse: f64,
    pub fees: i64,
    pub inventory_residual: f64,
    pub total: i64,
}

/// Attribute one maker's fills.
///
/// For each fill let `s = +qty` for a `Bid` (buy) and `-qty` for an `Ask`
/// (sell), `px` the fill price, `f0` the fair value at the fill and `f5` the
/// fair value five events later. Then
///
/// * `spread += s * (f0 - px)`,
/// * `adverse += s * (f5 - f0)`,
/// * `fees += fee`.
///
/// `total` is the maker's reported outcome PnL. Inventory PnL is a **residual**
/// — everything the spread and adverse-selection terms do not explain:
/// `inventory_residual = total - spread - adverse + fees`. This makes
/// `spread + adverse - fees + inventory_residual == total` by construction.
/// An out-of-range maker index returns an all-zero attribution.
pub fn attribute(log: &RunLog, maker: u32) -> Attribution {
    let Some(outcome) = log.outcomes.get(maker as usize) else {
        return Attribution {
            spread: 0.0,
            adverse: 0.0,
            fees: 0,
            inventory_residual: 0.0,
            total: 0,
        };
    };

    let mut spread = 0.0;
    let mut adverse = 0.0;
    let mut fees = 0i64;
    for fill in log.fills.iter().filter(|fill| fill.maker == maker) {
        let signed_qty = fill.side.sign() as f64 * f64::from(fill.qty);
        spread += signed_qty * (fill.fair_at_fill - fill.px.0 as f64);
        adverse += signed_qty * (fill.fair_after5 - fill.fair_at_fill);
        fees += fill.fee;
    }

    let total = outcome.pnl;
    let inventory_residual = total as f64 - spread - adverse + fees as f64;
    Attribution {
        spread,
        adverse,
        fees,
        inventory_residual,
        total,
    }
}

/// Latency percentiles in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub p50_ns: u64,
    pub p99_ns: u64,
    pub p999_ns: u64,
    pub count: u64,
}

/// Percentiles from an HDR histogram with three significant figures.
///
/// Samples are clamped into `1 ns ..= 10 s` (the histogram's bounds). An empty
/// input reports a zero count and zero percentiles.
pub fn latency_stats(samples_ns: &[u64]) -> LatencyStats {
    let mut histogram = Histogram::<u64>::new_with_bounds(1, LATENCY_MAX_NS, 3)
        .expect("latency histogram bounds are valid");
    for &sample in samples_ns {
        let clamped = sample.clamp(1, LATENCY_MAX_NS);
        histogram
            .record(clamped)
            .expect("clamped sample fits the histogram bounds");
    }
    LatencyStats {
        p50_ns: histogram.value_at_quantile(0.5),
        p99_ns: histogram.value_at_quantile(0.99),
        p999_ns: histogram.value_at_quantile(0.999),
        count: histogram.len(),
    }
}

/// Aggregate statistics over per-run PnL.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub mean: f64,
    pub lo: f64,
    pub hi: f64,
    pub sharpe: f64,
    pub n: usize,
    pub worst: i64,
    pub best: i64,
}

/// Summarize per-run PnL with a 2,000-resample bootstrap CI.
///
/// `worst`/`best` are `0` for an empty slice, matching the empty-input
/// convention of [`bootstrap_ci`].
pub fn summarize(xs: &[i64], seed: u64) -> Summary {
    let (mean, lo, hi) = bootstrap_ci(xs, DEFAULT_RESAMPLES, seed);
    Summary {
        mean,
        lo,
        hi,
        sharpe: sharpe(xs),
        n: xs.len(),
        worst: xs.iter().copied().min().unwrap_or(0),
        best: xs.iter().copied().max().unwrap_or(0),
    }
}

/// Render a GitHub-flavoured markdown table.
///
/// Short rows are padded with empty cells so the table stays rectangular.
/// The returned string ends with a newline.
pub fn markdown_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push('|');
    for header in headers {
        out.push(' ');
        out.push_str(header);
        out.push_str(" |");
    }
    out.push('\n');
    out.push('|');
    for _ in headers {
        out.push_str(" --- |");
    }
    out.push('\n');
    for row in rows {
        out.push('|');
        for (index, _) in headers.iter().enumerate() {
            out.push(' ');
            if let Some(cell) = row.get(index) {
                out.push_str(cell);
            }
            out.push_str(" |");
        }
        out.push('\n');
    }
    out
}

/// Format a summary's mean and interval, e.g. `512.3 ± 7.1 [505.2, 519.4]`.
///
/// The half-width is `(hi - lo) / 2`.
pub fn fmt_ci(s: &Summary) -> String {
    format!(
        "{:.1} ± {:.1} [{:.1}, {:.1}]",
        s.mean,
        (s.hi - s.lo) / 2.0,
        s.lo,
        s.hi
    )
}

#[cfg(test)]
mod tests {
    use mm_core::domain::{Nanos, Px, Side};
    use mm_sim::market::{FillRecord, MakerOutcome, RunLog};

    use super::*;

    fn approx(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {actual} to equal {expected}"
        );
    }

    fn fill(
        maker: u32,
        side: Side,
        px: i64,
        qty: u32,
        fee: i64,
        fair_at_fill: f64,
        fair_after5: f64,
    ) -> FillRecord {
        FillRecord {
            maker,
            at: Nanos(0),
            side,
            px: Px(px),
            qty,
            fee,
            fair_at_fill,
            fair_after5,
        }
    }

    fn outcome(pnl: i64) -> MakerOutcome {
        MakerOutcome {
            cash: 0,
            position: 0,
            final_mark: 0,
            fills: 0,
            fees: 0,
            violations: 0,
            pnl,
        }
    }

    fn sample_log() -> RunLog {
        RunLog {
            outcomes: vec![outcome(-5), outcome(42)],
            fills: vec![
                // Buy 2 at 100, fair moves 101 -> 102.
                fill(0, Side::Bid, 100, 2, -1, 101.0, 102.0),
                // Sell 1 at 103, fair moves 102 -> 100.
                fill(0, Side::Ask, 103, 1, 2, 102.0, 100.0),
                // Buy 4 at 99, fair moves 98 -> 96.5.
                fill(0, Side::Bid, 99, 4, -3, 98.0, 96.5),
                // Another maker, must be ignored.
                fill(1, Side::Bid, 100, 10, 1_000, 100.0, 100.0),
            ],
            equity: vec![],
            events_processed: 0,
        }
    }

    #[test]
    fn attribution_matches_hand_computed_components() {
        let attribution = attribute(&sample_log(), 0);
        // spread = 2*(101-100) + (-1)*(102-103) + 4*(98-99) = 2 + 1 - 4 = -1
        approx(attribution.spread, -1.0);
        // adverse = 2*(102-101) + (-1)*(100-102) + 4*(96.5-98) = 2 + 2 - 6 = -2
        approx(attribution.adverse, -2.0);
        // fees = -1 + 2 - 3 = -2
        assert_eq!(attribution.fees, -2);
        // residual = total - spread - adverse + fees = -5 + 1 + 2 - 2 = -4
        approx(attribution.inventory_residual, -4.0);
        assert_eq!(attribution.total, -5);
        // Identity: spread + adverse - fees + residual == total exactly.
        approx(
            attribution.spread + attribution.adverse - attribution.fees as f64
                + attribution.inventory_residual,
            attribution.total as f64,
        );
    }

    #[test]
    fn attribution_ignores_other_makers_and_out_of_range() {
        // Maker 1 has one flat fill, so spread and adverse are zero.
        let other = attribute(&sample_log(), 1);
        approx(other.spread, 0.0);
        approx(other.adverse, 0.0);
        assert_eq!(other.fees, 1_000);
        assert_eq!(other.total, 42);

        let missing = attribute(&sample_log(), 9);
        approx(missing.spread, 0.0);
        approx(missing.adverse, 0.0);
        assert_eq!(missing.fees, 0);
        approx(missing.inventory_residual, 0.0);
        assert_eq!(missing.total, 0);
    }

    #[test]
    fn max_drawdown_finds_largest_peak_to_trough() {
        // peak 12 at index 3, trough 3 at index 4 -> 9.
        assert_eq!(max_drawdown(&[0, 10, 5, 12, 3, 8]), 9);
    }

    #[test]
    fn max_drawdown_is_zero_when_monotone_or_empty() {
        assert_eq!(max_drawdown(&[1, 2, 3, 4, 5]), 0);
        assert_eq!(max_drawdown(&[]), 0);
    }

    #[test]
    fn sharpe_matches_hand_computed_value() {
        // mean 2.5; sample variance = 5/3; std = 1.2909944487...
        // sharpe = 2.5 / 1.2909944487 = 1.9364916731...
        approx(sharpe(&[1, 2, 3, 4]), 1.936_491_673_1);
        // Degenerate inputs are defined as zero.
        approx(sharpe(&[5, 5, 5]), 0.0);
        approx(sharpe(&[7]), 0.0);
        approx(sharpe(&[]), 0.0);
    }

    #[test]
    fn bootstrap_is_deterministic_for_a_seed() {
        let xs: Vec<i64> = (0..50).map(|i| (i * 37 % 101) - 50).collect();
        let first = bootstrap_ci(&xs, 500, 42);
        let second = bootstrap_ci(&xs, 500, 42);
        assert_eq!(first.0.to_bits(), second.0.to_bits());
        assert_eq!(first.1.to_bits(), second.1.to_bits());
        assert_eq!(first.2.to_bits(), second.2.to_bits());
    }

    #[test]
    fn bootstrap_of_constant_series_is_degenerate() {
        let (mean, lo, hi) = bootstrap_ci(&[7, 7, 7, 7], 200, 1);
        approx(mean, 7.0);
        approx(lo, 7.0);
        approx(hi, 7.0);
    }

    #[test]
    fn bootstrap_handles_empty_and_singleton() {
        assert_eq!(bootstrap_ci(&[], 2_000, 1), (0.0, 0.0, 0.0));
        let (mean, lo, hi) = bootstrap_ci(&[13], 2_000, 1);
        approx(mean, 13.0);
        approx(lo, 13.0);
        approx(hi, 13.0);
    }

    #[test]
    fn bootstrap_interval_contains_mean_and_narrows_with_data() {
        // Same distribution, four times as many samples: the mean is unchanged
        // but the bootstrap interval shrinks roughly like 1/sqrt(n).
        let short: Vec<i64> = (0..100).map(|i| (i * 37 % 101) - 50).collect();
        let long: Vec<i64> = short.iter().copied().cycle().take(400).collect();

        let (mean_short, lo_short, hi_short) = bootstrap_ci(&short, 2_000, 7);
        let (mean_long, lo_long, hi_long) = bootstrap_ci(&long, 2_000, 7);

        // The long series repeats the short one, so both means coincide.
        approx(mean_long, mean_short);
        assert!(lo_short <= mean_short && mean_short <= hi_short);
        assert!(lo_long <= mean_long && mean_long <= hi_long);
        assert!((hi_long - lo_long) < (hi_short - lo_short));
    }

    #[test]
    fn latency_percentiles_match_recorded_samples() {
        let samples: Vec<u64> = (1..=1_000).collect();
        let stats = latency_stats(&samples);
        assert_eq!(stats.count, 1_000);
        // HDR with three significant figures is within a few ns here.
        assert!((stats.p50_ns as i64 - 500).abs() <= 5);
        assert!((stats.p99_ns as i64 - 990).abs() <= 5);
        assert!((stats.p999_ns as i64 - 999).abs() <= 5);
    }

    #[test]
    fn latency_stats_of_empty_input_is_zero() {
        let stats = latency_stats(&[]);
        assert_eq!(stats.count, 0);
        assert_eq!(stats.p50_ns, 0);
        assert_eq!(stats.p99_ns, 0);
        assert_eq!(stats.p999_ns, 0);
    }

    #[test]
    fn summarize_reports_mean_and_extremes() {
        let summary = summarize(&[1, 2, 3, 4], 11);
        approx(summary.mean, 2.5);
        assert_eq!(summary.n, 4);
        assert_eq!(summary.worst, 1);
        assert_eq!(summary.best, 4);
        approx(summary.sharpe, 1.936_491_673_1);
        assert!(summary.lo <= summary.mean && summary.mean <= summary.hi);
    }

    #[test]
    fn markdown_table_renders_header_and_rows() {
        let rows = vec![
            vec!["a1".to_string(), "b1".to_string()],
            vec!["a2".to_string(), "b2".to_string()],
        ];
        let table = markdown_table(&["a", "b"], &rows);
        assert_eq!(
            table,
            "| a | b |\n| --- | --- |\n| a1 | b1 |\n| a2 | b2 |\n"
        );
    }

    #[test]
    fn markdown_table_pads_short_rows() {
        let rows = vec![vec!["only".to_string()]];
        let table = markdown_table(&["a", "b"], &rows);
        assert_eq!(table, "| a | b |\n| --- | --- |\n| only |  |\n");
    }

    #[test]
    fn fmt_ci_matches_the_documented_format() {
        let summary = Summary {
            mean: 512.3,
            lo: 505.2,
            hi: 519.4,
            sharpe: 1.0,
            n: 10,
            worst: 490,
            best: 530,
        };
        assert_eq!(fmt_ci(&summary), "512.3 ± 7.1 [505.2, 519.4]");
    }
}
