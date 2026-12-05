//! Parameter sweep for robust agent tuning.
//!
//! Runs each hand-written scenario over a range of TRAIN seeds and prints, per
//! scenario: mean PnL with a 95% bootstrap CI, mean fills, mean attribution
//! (spread / adverse / fees / inventory residual), mean end-of-run |position|,
//! and the fraction of steps with a resting bid and ask.
//!
//! Several configs can be compared in one invocation. Each variant is a name
//! plus `--set`-style overrides applied through [`mm_lab::config::load`]:
//!
//! ```text
//! cargo run --release --locked -p mm-lab --example sweep -- \
//!     --seeds 20 \
//!     --variant base: \
//!     --variant wide:agent.learner.portfolio=[{kind="glft",gamma=0.1,spread_mult=1.6,flow_weight=0.0,toxicity_weight=1.0,jump_widen_sigmas=2.0,size=5}]
//! ```
//!
//! Overrides are separated by commas only at the top level, so TOML arrays and
//! inline tables (which contain commas) are passed through intact.
//!
//! Quoting duty cycle is measured from the public top-of-book: the background
//! ladder always rests at `center ± background.spread_ticks` where `center` is
//! the lagged true value rounded at the last refresh. A top of book tighter
//! than that is ours (or, in `crowded`, a rival maker's; in `spoofed`, the
//! spoofer's). See the `duty` note printed in the legend.
//!
//! Only TRAIN seeds (`0..seeds`) are used. Never pass held-out seeds here.

use std::path::PathBuf;
use std::process::ExitCode;

use mm_lab::config::{Config, load};
use mm_lab::harness::run_all;
use mm_lab::report::{Summary, attribute, fmt_ci, summarize};
use mm_lab::scenario::load_all;
use mm_lab::theta::{Scenario, ThetaKey};
use mm_sim::market::run_with_audit;
use rayon::prelude::*;

const USAGE: &str = "\
usage: sweep [options]

  --config <path>        config file (default: config/default.toml)
  --seeds <n>            number of TRAIN seeds per scenario (default: 10)
  --seed-start <n>       first TRAIN seed (default: 0)
  --scenarios <list>     comma-separated scenario names (default: all)
  --audit-seeds <n>      seeds used for the quoting duty-cycle pass (default: 3)
  --theta <k=v,...>      override a scenario theta key on every scenario
  --variant <name:ovr>   add a variant; ovr is key=val[,key=val] (repeatable)
                         a variant with no overrides is just `name:`
  --detail               also print per-scenario attribution per fill
  --help                 print this text
";

/// One config to evaluate.
struct Variant {
    name: String,
    overrides: Vec<String>,
}

/// Per-scenario aggregate over the train seeds.
struct ScenStats {
    name: String,
    pnls: Vec<i64>,
    summary: Summary,
    mean_fills: f64,
    buy_fills: f64,
    sell_fills: f64,
    mean_events: f64,
    mean_violations: f64,
    spread: f64,
    adverse: f64,
    fees: f64,
    residual: f64,
    mean_abs_pos: f64,
    bid_frac: f64,
    ask_frac: f64,
    both_frac: f64,
    bid_dist: f64,
    ask_dist: f64,
    spread_both: f64,
    duty_seeds: usize,
}

impl ScenStats {
    fn fills(&self) -> f64 {
        self.mean_fills
    }
}

struct VariantStats {
    name: String,
    scenarios: Vec<ScenStats>,
}

impl VariantStats {
    /// Robust objective: the plain mean over scenarios of the scenario mean.
    fn robust(&self) -> f64 {
        if self.scenarios.is_empty() {
            return 0.0;
        }
        self.scenarios.iter().map(|s| s.summary.mean).sum::<f64>() / self.scenarios.len() as f64
    }

    fn worst(&self) -> f64 {
        self.scenarios
            .iter()
            .map(|s| s.summary.mean)
            .fold(f64::INFINITY, f64::min)
    }
}

fn main() -> ExitCode {
    let args = match Args::parse(std::env::args().skip(1).collect()) {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

struct Args {
    config: PathBuf,
    seeds: u64,
    seed_start: u64,
    audit_seeds: u64,
    scenario_filter: Option<Vec<String>>,
    theta: Vec<(ThetaKey, f64)>,
    variants: Vec<Variant>,
    detail: bool,
}

impl Args {
    fn parse(argv: Vec<String>) -> Result<Option<Args>, String> {
        let mut config = PathBuf::from("config/default.toml");
        let mut seeds = 10u64;
        let mut seed_start = 0u64;
        let mut audit_seeds = 3u64;
        let mut scenario_filter: Option<Vec<String>> = None;
        let mut theta: Vec<(ThetaKey, f64)> = Vec::new();
        let mut variants: Vec<Variant> = Vec::new();
        let mut detail = false;

        let mut index = 0;
        while index < argv.len() {
            let flag = argv[index].as_str();
            let mut next = |what: &str| -> Result<&String, String> {
                index += 1;
                argv.get(index)
                    .ok_or_else(|| format!("{what} needs a value"))
            };
            match flag {
                "--help" | "-h" => return Ok(None),
                "--config" => config = PathBuf::from(next("--config")?),
                "--seeds" => seeds = parse_u64(next("--seeds")?, "--seeds")?,
                "--seed-start" => {
                    seed_start = parse_u64(next("--seed-start")?, "--seed-start")?;
                }
                "--audit-seeds" => {
                    audit_seeds = parse_u64(next("--audit-seeds")?, "--audit-seeds")?
                }
                "--scenarios" => {
                    let list = next("--scenarios")?;
                    scenario_filter = Some(list.split(',').map(|s| s.trim().to_string()).collect());
                }
                "--theta" => {
                    for pair in split_top_level(next("--theta")?, ',') {
                        if pair.trim().is_empty() {
                            continue;
                        }
                        let (key, value) = pair
                            .split_once('=')
                            .ok_or_else(|| format!("invalid --theta pair {pair:?}"))?;
                        let key = theta_key(key.trim())
                            .ok_or_else(|| format!("unknown theta key {key:?}"))?;
                        let value: f64 = value
                            .trim()
                            .parse()
                            .map_err(|_| format!("invalid theta value {value:?}"))?;
                        theta.push((key, value));
                    }
                }
                "--variant" => {
                    let spec = next("--variant")?;
                    let (name, overrides) = spec.split_once(':').ok_or_else(|| {
                        format!("variant {spec:?} must look like name:key=val,key=val")
                    })?;
                    let overrides = split_top_level(overrides, ',')
                        .into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    variants.push(Variant {
                        name: name.trim().to_string(),
                        overrides,
                    });
                }
                "--detail" => detail = true,
                other => return Err(format!("unknown argument {other:?}")),
            }
            index += 1;
        }

        if seeds == 0 {
            return Err("--seeds must be positive".to_string());
        }
        if variants.is_empty() {
            variants.push(Variant {
                name: "default".to_string(),
                overrides: Vec::new(),
            });
        }
        Ok(Some(Args {
            config,
            seeds,
            seed_start,
            audit_seeds: audit_seeds.min(seeds),
            scenario_filter,
            theta,
            variants,
            detail,
        }))
    }
}

fn parse_u64(text: &str, flag: &str) -> Result<u64, String> {
    text.parse()
        .map_err(|_| format!("{flag} expects an unsigned integer, got {text:?}"))
}

/// Split on `sep` only at bracket depth zero and outside quotes.
fn split_top_level(text: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for ch in text.chars() {
        if let Some(q) = quote {
            current.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            '[' | '{' => {
                depth += 1;
                current.push(ch);
            }
            ']' | '}' => {
                depth -= 1;
                current.push(ch);
            }
            c if c == sep && depth == 0 => {
                parts.push(current.clone());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    parts.push(current);
    parts
}

fn theta_key(name: &str) -> Option<ThetaKey> {
    let key = match name {
        "informed_rate" => ThetaKey::InformedRate,
        "informed_horizon" => ThetaKey::InformedHorizon,
        "jump_prob" => ThetaKey::JumpProb,
        "jump_size" => ThetaKey::JumpSize,
        "noise_rate" => ThetaKey::NoiseRate,
        "spoof_rate" => ThetaKey::SpoofRate,
        "manipulator_rate" => ThetaKey::ManipulatorRate,
        "rival_makers" => ThetaKey::RivalMakers,
        "arb_latency_us" => ThetaKey::ArbLatencyUs,
        _ => return None,
    };
    Some(key)
}

fn run(args: &Args) -> Result<(), String> {
    let mut scenarios =
        load_all(std::path::Path::new("scenarios")).map_err(|e| format!("load scenarios: {e}"))?;
    if let Some(filter) = &args.scenario_filter {
        scenarios.retain(|s| filter.iter().any(|name| name == &s.name));
        if scenarios.is_empty() {
            return Err("no scenario matched --scenarios".to_string());
        }
    }
    for scenario in &mut scenarios {
        for (key, value) in &args.theta {
            scenario.theta.0.insert(*key, *value);
        }
    }

    let seeds: Vec<u64> = (args.seed_start..args.seed_start.saturating_add(args.seeds)).collect();
    let audit_seeds: Vec<u64> = seeds
        .iter()
        .copied()
        .take(args.audit_seeds as usize)
        .collect();
    let jobs: Vec<(Scenario, u64)> = scenarios
        .iter()
        .flat_map(|sc| seeds.iter().map(move |&seed| (sc.clone(), seed)))
        .collect();

    let mut all = Vec::with_capacity(args.variants.len());
    for variant in &args.variants {
        let cfg = load(&args.config, &variant.overrides)
            .map_err(|e| format!("variant {:?}: {e}", variant.name))?;
        let results = run_all(&cfg, &jobs);
        let mut per_scenario = Vec::with_capacity(scenarios.len());
        for scenario in &scenarios {
            let subset: Vec<_> = results
                .iter()
                .filter(|r| r.scenario == scenario.name)
                .collect();
            let pnls: Vec<i64> = subset.iter().map(|r| r.pnl).collect();
            let count = subset.len().max(1) as f64;
            let mean_fills = subset
                .iter()
                .map(|r| f64::from(r.log.outcomes.first().map_or(0, |o| o.fills)))
                .sum::<f64>()
                / count;
            let mut spread = 0.0;
            let mut adverse = 0.0;
            let mut fees = 0.0;
            let mut residual = 0.0;
            let mut abs_pos = 0.0;
            let mut buy_fills = 0.0;
            let mut sell_fills = 0.0;
            let mut events = 0.0;
            let mut violations = 0.0;
            for result in &subset {
                let a = attribute(&result.log, 0);
                spread += a.spread;
                adverse += a.adverse;
                fees += a.fees as f64;
                residual += a.inventory_residual;
                abs_pos += result
                    .log
                    .outcomes
                    .first()
                    .map_or(0.0, |o| o.position.unsigned_abs() as f64);
                for fill in result.log.fills.iter().filter(|f| f.maker == 0) {
                    match fill.side {
                        mm_core::domain::Side::Bid => buy_fills += 1.0,
                        mm_core::domain::Side::Ask => sell_fills += 1.0,
                    }
                }
                events += result.log.events_processed as f64;
                violations += result
                    .log
                    .outcomes
                    .first()
                    .map_or(0.0, |o| f64::from(o.violations));
            }
            let duty = duty_cycle(&cfg, scenario, &audit_seeds);
            per_scenario.push(ScenStats {
                name: scenario.name.clone(),
                summary: summarize(&pnls, 7),
                pnls,
                mean_fills,
                buy_fills: buy_fills / count,
                sell_fills: sell_fills / count,
                mean_events: events / count,
                mean_violations: violations / count,
                spread: spread / count,
                adverse: adverse / count,
                fees: fees / count,
                residual: residual / count,
                mean_abs_pos: abs_pos / count,
                bid_frac: duty.bid_frac,
                ask_frac: duty.ask_frac,
                both_frac: duty.both_frac,
                bid_dist: duty.bid_dist,
                ask_dist: duty.ask_dist,
                spread_both: duty.spread_both,
                duty_seeds: audit_seeds.len(),
            });
        }
        all.push(VariantStats {
            name: variant.name.clone(),
            scenarios: per_scenario,
        });
    }

    print_tables(&all, args.detail);
    Ok(())
}

#[derive(Default)]
struct Duty {
    bid_frac: f64,
    ask_frac: f64,
    both_frac: f64,
    /// Mean distance of our resting bid below the rounded true value, and our
    /// resting ask above it, in ticks, over the steps where that side rests.
    bid_dist: f64,
    ask_dist: f64,
    /// Mean quoted spread over the steps where both sides rest, in ticks.
    spread_both: f64,
}

/// Fraction of steps with a bid, an ask, and both resting, from top of book.
fn duty_cycle(cfg: &Config, scenario: &Scenario, seeds: &[u64]) -> Duty {
    if seeds.is_empty() {
        return Duty::default();
    }
    let background = cfg.market.background;
    let refresh = background.refresh_steps.max(1);
    let spread = background.spread_ticks;
    let lag = background.lag_steps;
    // (bid steps, ask steps, both steps, bid dist sum, ask dist sum, spread sum, total)
    let parts: Vec<(u64, u64, u64, i64, i64, i64, u64)> = seeds
        .par_iter()
        .map(|&seed| {
            let spec = scenario.to_market(seed, cfg);
            let (_log, audit) = run_with_audit(&spec);
            let mut bid = 0u64;
            let mut ask = 0u64;
            let mut both = 0u64;
            let mut bid_dist = 0i64;
            let mut ask_dist = 0i64;
            let mut spread_both = 0i64;
            let steps = spec.steps;
            for step in 0..steps {
                let Some(view) = audit.tops.get(step as usize).copied() else {
                    continue;
                };
                let refresh_step = step - step % refresh;
                let value = audit
                    .value
                    .values
                    .get(step as usize)
                    .copied()
                    .unwrap_or(0.0);
                let center = audit
                    .value
                    .values
                    .get(refresh_step.saturating_sub(lag) as usize)
                    .copied()
                    .unwrap_or(0.0)
                    .round() as i64;
                let bid_ours = view.bid.is_some_and(|level| level.px.0 > center - spread);
                let ask_ours = view.ask.is_some_and(|level| level.px.0 < center + spread);
                if bid_ours {
                    bid += 1;
                    if let Some(level) = view.bid {
                        bid_dist += value.round() as i64 - level.px.0;
                    }
                }
                if ask_ours {
                    ask += 1;
                    if let Some(level) = view.ask {
                        ask_dist += level.px.0 - value.round() as i64;
                    }
                }
                if bid_ours && ask_ours {
                    both += 1;
                    if let (Some(b), Some(a)) = (view.bid, view.ask) {
                        spread_both += a.px.0 - b.px.0;
                    }
                }
            }
            (
                bid,
                ask,
                both,
                bid_dist,
                ask_dist,
                spread_both,
                u64::from(steps),
            )
        })
        .collect();
    let mut bid = 0u64;
    let mut ask = 0u64;
    let mut both = 0u64;
    let mut bid_dist = 0i64;
    let mut ask_dist = 0i64;
    let mut spread_both = 0i64;
    let mut total = 0u64;
    for (b, a, w, bd, ad, sd, n) in parts {
        bid += b;
        ask += a;
        both += w;
        bid_dist += bd;
        ask_dist += ad;
        spread_both += sd;
        total += n;
    }
    let denom = total.max(1) as f64;
    Duty {
        bid_frac: bid as f64 / denom,
        ask_frac: ask as f64 / denom,
        both_frac: both as f64 / denom,
        bid_dist: bid_dist as f64 / bid.max(1) as f64,
        ask_dist: ask_dist as f64 / ask.max(1) as f64,
        spread_both: spread_both as f64 / both.max(1) as f64,
    }
}

fn print_tables(all: &[VariantStats], detail: bool) {
    let baseline = all.first().map(|v| v.name.clone()).unwrap_or_default();
    println!();
    print!(
        "legend: mean = per-seed PnL mean (ticks x lots); ci95 = half-width; \
         fills = mean fills/run (buy/sell);\n\
         spread/adverse/fees/resid = mean attribution per run (ticks); \
         |pos| = mean end |position|; ev = mean events/run;\n\
         bid/ask/both = %% of steps with a resting bid / ask / both \
         (top-of-book proxy; contaminated in crowded/spoofed);\n\
         bD/aD = mean distance of our resting quote from the true value (ticks); \
         spr = mean quoted spread when both rest;\n\
         robust = mean over scenarios of the scenario mean.\n"
    );

    for (index, variant) in all.iter().enumerate() {
        println!();
        println!(
            "variant {} ({})",
            variant.name,
            if index == 0 {
                format!("baseline {baseline}")
            } else {
                format!("delta vs {baseline}")
            }
        );
        println!(
            "{:<12} {:>26} {:>7} {:>9} {:>7} {:>7} {:>5} {:>7} {:>5} {:>5} {:>5} {:>5} {:>5} {:>5} {:>4} {:>4} {:>7}",
            "scenario",
            "mean ± ci95",
            "fills",
            "buy/sell",
            "spread",
            "adverse",
            "fees",
            "resid",
            "|pos|",
            "ev",
            "bid%",
            "ask%",
            "both%",
            "bD",
            "aD",
            "spr",
            "Δmean"
        );
        for (sindex, s) in variant.scenarios.iter().enumerate() {
            let delta = all
                .first()
                .and_then(|b| b.scenarios.get(sindex))
                .map_or(0.0, |b| s.summary.mean - b.summary.mean);
            println!(
                "{:<12} {:>26} {:>7.1} {:>9} {:>7.1} {:>7.1} {:>5.0} {:>7.1} {:>5.2} {:>5.0} {:>5.0} {:>5.0} {:>5.0} {:>4.1} {:>4.1} {:>4.1} {:>+7.1}",
                s.name,
                fmt_ci(&s.summary),
                s.fills(),
                format!("{:.0}/{:.0}", s.buy_fills, s.sell_fills),
                s.spread,
                s.adverse,
                s.fees,
                s.residual,
                s.mean_abs_pos,
                s.mean_events,
                s.bid_frac * 100.0,
                s.ask_frac * 100.0,
                s.both_frac * 100.0,
                s.bid_dist,
                s.ask_dist,
                s.spread_both,
                delta,
            );
        }
        println!(
            "{:<12} {:>26} {:>7} {:>9} {:>7} {:>7} {:>5} {:>7} {:>5} {:>5} {:>5} {:>5} {:>5} {:>4} {:>4} {:>4} {:>7}",
            "ROBUST",
            format!("{:.1}", variant.robust()),
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            format!("worst {:.1}", variant.worst()),
            "",
            "",
            "",
            "",
            "",
            "",
        );
        if detail {
            for s in &variant.scenarios {
                let n = s.fills().max(1.0);
                println!(
                    "  {:<12} spread/fill {:>+6.2}  adverse/fill {:>+6.2}  seeds {}  duty-seeds {}  viol {:.1}",
                    s.name,
                    s.spread / n,
                    s.adverse / n,
                    s.pnls.len(),
                    s.duty_seeds,
                    s.mean_violations,
                );
            }
        }
    }
    println!();
}
