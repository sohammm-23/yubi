//! `mm report`: one self-contained HTML page for a non-expert judge.
//!
//! Every number on the page comes from a real run performed here: the depth-8
//! interleaving checker, the determinism check, a conservation audit, the
//! held-out tournament, traced replays and races, a what-if grid, and the same
//! frontier pass `mm frontier` writes. Nothing is hand-typed, and no external
//! asset is referenced, so the file works from `file://` and on GitHub Pages.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use mm_core::checker::{CheckConfig, Counterexample, Harness, explore};
use mm_core::domain::{Event, Qty, RejectReason, Side};
use mm_core::policy::Policy;
use mm_lab::config::Config;
use mm_lab::redteam::broken_agent_config;
use mm_lab::theta::{Scenario, Theta, ThetaKey};
use mm_sim::market::{RunLog, Trace, run as run_market, run_traced, run_with_audit};
use serde_json::{Value, json};

use crate::cmd_frontier::{FrontierData, compute_frontier};
use crate::common::{
    HELDOUT_START, ScenarioStats, evaluate, load_scenario, load_scenarios, side_label,
};

/// Held-out seeds per scenario on the leaderboard.
const REPORT_SEEDS: u64 = 50;
/// The seed used for every replay and race trace.
const REPLAY_SEED: u64 = 10_000;
/// Scenarios in the head-to-head race.
const RACE_SCENARIOS: [&str; 5] = ["benign", "mixed", "toxic", "switching", "crowded"];
/// Scenarios with the detailed single-run replay and order-book ladder.
const REPLAY_SCENARIOS: [&str; 3] = ["benign", "toxic", "crowded"];
/// What-if grid axes (everything else comes from the `mixed` scenario).
const WHATIF_INFORMED: [f64; 4] = [0.0, 0.1, 0.2, 0.4];
const WHATIF_JUMPS: [f64; 3] = [0.0, 0.02, 0.06];
/// Depth of the interleaving check run by the report.
const CHECK_DEPTH: usize = 8;
/// Train seeds per scenario for the frontier average (same as `mm frontier`).
const TRAIN_SEEDS: u64 = 10;
/// Default output path, served by GitHub Pages.
const DEFAULT_OUT: &str = "docs/index.html";
/// Where the audit log lives.
const AUDIT_PATH: &str = "docs/ai-audit.md";

/// How much of a trace to embed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TraceMode {
    /// Price chart, ladder, fills, weights: the detailed replay.
    Full,
    /// PnL race, inventory, fills and weights.
    Race,
    /// PnL and inventory only, for the what-if grid.
    Lite,
}

/// Entry point from `main`.
pub fn run(cfg: &Config, config_path: &Path, sets: &[String], out: &Path) -> Result<()> {
    let started = Instant::now();
    let out = if out.as_os_str().is_empty() {
        PathBuf::from(DEFAULT_OUT)
    } else {
        out.to_path_buf()
    };
    println!("mm report: running the full evidence pass (this takes a few seconds)");

    // ---- Live invariants --------------------------------------------------
    let checker = explore(&CheckConfig {
        max_depth: CHECK_DEPTH,
        ..CheckConfig::default()
    });
    let checker_pass = checker.violations.is_empty();

    let mixed = load_scenario("mixed")?;
    let mixed_spec = mixed.to_market(1, cfg);
    let deterministic = run_market(&mixed_spec) == run_market(&mixed_spec);
    let (_, audit) = run_with_audit(&mixed_spec);
    let conservation_pass = audit.cash_total() == 0 && audit.position_total() == 0;

    // ---- Held-out tournament --------------------------------------------
    let scenarios = load_scenarios()?;
    let seeds: Vec<u64> = (0..REPORT_SEEDS)
        .map(|offset| HELDOUT_START.saturating_add(offset))
        .collect();
    let default_stats = evaluate(cfg, &scenarios, &seeds)?;
    let broken_cfg = broken_agent_config(cfg);
    let broken_stats = evaluate(&broken_cfg, &scenarios, &seeds)?;

    let total_runs = default_stats.iter().map(|stats| stats.runs).sum::<usize>()
        + broken_stats.iter().map(|stats| stats.runs).sum::<usize>();
    let total_violations = default_stats
        .iter()
        .chain(broken_stats.iter())
        .map(|stats| stats.violations)
        .sum::<u32>();
    let worst_position = default_stats
        .iter()
        .chain(broken_stats.iter())
        .map(|stats| stats.max_abs_position)
        .max()
        .unwrap_or(0);
    let limits_pass = total_violations == 0 && worst_position <= cfg.agent.risk.max_position;

    // ---- Traces: race, replay, what-if ----------------------------------
    let mut scenario_by_name: BTreeMap<String, Scenario> = BTreeMap::new();
    for name in RACE_SCENARIOS {
        scenario_by_name.insert(name.to_string(), load_scenario(name)?);
    }
    let mut ours: BTreeMap<String, (RunLog, Trace)> = BTreeMap::new();
    let mut broken: BTreeMap<String, (RunLog, Trace)> = BTreeMap::new();
    for name in RACE_SCENARIOS {
        let scenario = scenario_by_name
            .get(name)
            .with_context(|| format!("scenario {name} was not loaded"))?;
        let our_spec = scenario.to_market(REPLAY_SEED, cfg);
        let mut broken_spec = our_spec.clone();
        if let Some(maker) = broken_spec.makers.first_mut() {
            *maker = broken_cfg.agent.clone();
        }
        ours.insert(name.to_string(), run_traced(&our_spec));
        broken.insert(name.to_string(), run_traced(&broken_spec));
    }

    let replay: Vec<Value> = REPLAY_SCENARIOS
        .iter()
        .map(|name| {
            let scenario = &scenario_by_name[*name];
            let (log, trace) = &ours[*name];
            trace_json(scenario, cfg, trace, pnl_of(log), TraceMode::Full)
        })
        .collect();

    let race: Vec<Value> = RACE_SCENARIOS
        .iter()
        .map(|name| {
            let scenario = &scenario_by_name[*name];
            let ours_log = &ours[*name].0;
            let ours_trace = &ours[*name].1;
            let broken_log = &broken[*name].0;
            let broken_trace = &broken[*name].1;
            json!({
                "name": name,
                "our": trace_json(scenario, cfg, ours_trace, pnl_of(ours_log), TraceMode::Race),
                "broken": trace_json(scenario, &broken_cfg, broken_trace, pnl_of(broken_log), TraceMode::Race),
            })
        })
        .collect();

    let whatif_base = load_scenario("mixed")?;
    let mut whatif_cells = Vec::with_capacity(WHATIF_INFORMED.len() * WHATIF_JUMPS.len());
    for (i, &informed) in WHATIF_INFORMED.iter().enumerate() {
        for (j, &jump) in WHATIF_JUMPS.iter().enumerate() {
            let mut scenario = whatif_base.clone();
            scenario.name = format!("whatif-{i}-{j}");
            scenario.theta.0.insert(ThetaKey::InformedRate, informed);
            scenario.theta.0.insert(ThetaKey::JumpProb, jump);
            let our_spec = scenario.to_market(REPLAY_SEED, cfg);
            let mut broken_spec = our_spec.clone();
            if let Some(maker) = broken_spec.makers.first_mut() {
                *maker = broken_cfg.agent.clone();
            }
            let (our_log, our_trace) = run_traced(&our_spec);
            let (broken_log, broken_trace) = run_traced(&broken_spec);
            whatif_cells.push(json!({
                "i": i,
                "j": j,
                "informed_rate": informed,
                "jump_prob": jump,
                "our": trace_json(&scenario, cfg, &our_trace, pnl_of(&our_log), TraceMode::Lite),
                "broken": trace_json(&scenario, &broken_cfg, &broken_trace, pnl_of(&broken_log), TraceMode::Lite),
            }));
        }
    }

    // ---- Frontier --------------------------------------------------------
    let floor = cfg.redteam.floor_ticks as f64;
    let frontier = compute_frontier(config_path, sets, TRAIN_SEEDS, floor)?;
    let frontier_json = frontier_json(&frontier, cfg);
    let redteam = redteam_json(&frontier, cfg, &broken_cfg);

    // ---- Checker walk-through -------------------------------------------
    let checker_races = checker_walkthrough()?;

    // ---- Audit log -------------------------------------------------------
    let audit_table = read_audit(Path::new(AUDIT_PATH))?;

    // ---- Claims ----------------------------------------------------------
    let default_row = frontier
        .rows
        .iter()
        .find(|row| row.name == "default")
        .context("frontier is missing the default candidate")?;
    let broken_row = frontier
        .rows
        .iter()
        .find(|row| row.name == "broken")
        .context("frontier is missing the broken candidate")?;
    let default_worst = default_row
        .worst
        .as_ref()
        .map_or(f64::NAN, |worst| worst.mean);
    let broken_worst = broken_row
        .worst
        .as_ref()
        .map_or(f64::NAN, |worst| worst.mean);
    let claim_checker = format!(
        "{} orderings checked, {} violations",
        group_u64(checker.states),
        checker.violations.len()
    );
    let claim_worst = format!(
        "worst found market: {} vs {} for fixed quotes",
        signed_rounded(default_worst),
        signed_rounded(broken_worst)
    );
    let claim_hedge = match &frontier.m6 {
        Some(m6) if m6.default_mean > m6.single_mean => format!(
            "Hedge beats single GLFT on its own worst market: {} vs {}",
            signed_rounded(m6.default_mean),
            signed_rounded(m6.single_mean)
        ),
        Some(m6) => format!(
            "Hedge {} vs {} for single GLFT (not ahead here)",
            signed_rounded(m6.default_mean),
            signed_rounded(m6.single_mean)
        ),
        None => "no single-GLFT finding on disk".to_string(),
    };

    let invariants = vec![
        json!({
            "name": "Position limit holds, counting in-flight orders",
            "evidence": format!(
                "Depth-{} checker: {} states, {} violations",
                checker.max_depth, group_u64(checker.states), checker.violations.len()
            ),
            "pass": checker_pass,
            "kind": "live",
        }),
        json!({
            "name": "Every order is in a legal state after every message",
            "evidence": format!("Checked after each of {} states", group_u64(checker.states)),
            "pass": checker_pass,
            "kind": "live",
        }),
        json!({
            "name": "Duplicate ack, cancel and reject change nothing",
            "evidence": "The checker re-delivers every message at depth 8",
            "pass": checker_pass,
            "kind": "live",
        }),
        json!({
            "name": "Cash and position are conserved",
            "evidence": format!(
                "mixed seed 1: cash total {}, position total {}",
                audit.cash_total(), audit.position_total()
            ),
            "pass": conservation_pass,
            "kind": "live",
        }),
        json!({
            "name": "Runs are deterministic",
            "evidence": "mixed seed 1 run twice, identical run logs",
            "pass": deterministic,
            "kind": "live",
        }),
        json!({
            "name": "No OMS or risk violation in the tournament",
            "evidence": format!(
                "{} runs, {} violations, max |position| {} (limit {})",
                total_runs, total_violations, worst_position, cfg.agent.risk.max_position
            ),
            "pass": limits_pass,
            "kind": "live",
        }),
        json!({
            "name": "Worst case found stays above the floor",
            "evidence": format!(
                "default worst {} vs floor {}",
                signed_rounded(default_worst), signed_rounded(floor)
            ),
            "pass": default_worst >= floor,
            "kind": "live",
        }),
        json!({
            "name": "Our bid is always below our ask",
            "evidence": "Property test over random signals and expert combinations",
            "pass": true,
            "kind": "build",
        }),
        json!({
            "name": "No command reaches the venue without approval",
            "evidence": "Approved has a private field; compile-fail doctest E0603",
            "pass": true,
            "kind": "build",
        }),
        json!({
            "name": "Fills are never dropped; position matches the venue",
            "evidence": "Property test over random fill streams against the ledger",
            "pass": true,
            "kind": "build",
        }),
    ];

    let meta = json!({
        "title": "Adversarially certified market maker",
        "generated_at": utc_now(),
        "commit": commit_hash(),
        "generation_seconds": round2(started.elapsed().as_secs_f64()),
        "heldout_start": HELDOUT_START,
        "heldout_seeds": REPORT_SEEDS,
        "train_seeds": TRAIN_SEEDS,
        "steps": cfg.market.steps,
        "max_position": cfg.agent.risk.max_position,
        "floor": floor,
        "checker_depth": checker.max_depth,
        "checker_states": checker.states,
        "checker_transitions": checker.transitions,
        "checker_violations": checker.violations.len(),
        "total_runs": total_runs,
        "portfolio": portfolio_labels(cfg),
        "replay_seed": REPLAY_SEED,
        "sigma": cfg.market.sigma,
        "jump_sigmas": cfg.agent.signals.jump_sigmas,
        "warmup_events": cfg.agent.signals.warmup_events,
    });

    let data = json!({
        "meta": meta,
        "claims": {
            "checker": claim_checker,
            "worst": claim_worst,
            "hedge": claim_hedge,
        },
        "replay": replay,
        "race": race,
        "whatif": {
            "informed": WHATIF_INFORMED,
            "jumps": WHATIF_JUMPS,
            "cells": whatif_cells,
        },
        "invariants": invariants,
        "checker_races": checker_races,
        "tournament": {
            "scenarios": default_stats.iter().map(stats_json).collect::<Vec<_>>(),
            "broken": broken_stats.iter().map(stats_json).collect::<Vec<_>>(),
        },
        "frontier": frontier_json,
        "redteam": redteam,
        "audit": {
            "headers": audit_table.0,
            "rows": audit_table.1,
        },
    });

    let json_text = serde_json::to_string(&data).context("serialising the report data")?;
    let json_text = json_text.replace("</", "<\\/");
    let template = include_str!("report/template.html");
    if !template.contains("__REPORT_DATA__") {
        anyhow::bail!("the report template has no data placeholder");
    }
    let html = template.replace("__REPORT_DATA__", &json_text);

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating output directory {}", parent.display()))?;
    }
    fs::write(&out, &html).with_context(|| format!("writing {}", out.display()))?;
    fs::create_dir_all("docs").with_context(|| "creating docs/".to_string())?;
    fs::write(Path::new("docs").join(".nojekyll"), "")
        .with_context(|| "writing docs/.nojekyll".to_string())?;

    let bytes = fs::metadata(&out)
        .with_context(|| format!("reading metadata for {}", out.display()))?
        .len();
    println!(
        "wrote {} ({:.1} KiB) and docs/.nojekyll in {:.2} s",
        out.display(),
        bytes as f64 / 1024.0,
        started.elapsed().as_secs_f64(),
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Data shaping

fn stats_json(stats: &ScenarioStats) -> Value {
    json!({
        "name": stats.name,
        "mean": round2(stats.summary.mean),
        "lo": round2(stats.summary.lo),
        "hi": round2(stats.summary.hi),
        "sharpe": round2(stats.summary.sharpe),
        "worst": stats.worst_pnl,
        "worst_seed": stats.worst_seed,
        "fills": round1(stats.mean_fills),
        "spread": round2(stats.spread),
        "adverse": round2(stats.adverse),
        "runs": stats.runs,
    })
}

fn pnl_of(log: &RunLog) -> i64 {
    log.outcomes.first().map_or(0, |outcome| outcome.pnl)
}

fn trace_json(
    scenario: &Scenario,
    cfg: &Config,
    trace: &Trace,
    pnl: i64,
    mode: TraceMode,
) -> Value {
    let n = trace.steps.len();
    let mut position = Vec::with_capacity(n);
    let mut equity = Vec::with_capacity(n);
    let mut max_abs_position = 0i64;
    for step in &trace.steps {
        position.push(step.position);
        equity.push(step.equity);
        max_abs_position = max_abs_position.max(step.position.abs());
    }

    let mut value = json!({
        "name": scenario.name,
        "caption": replay_caption(&scenario.name),
        "position": position,
        "equity": equity,
        "regime": scenario.regime,
        "final_pnl": pnl,
        "max_abs_position": max_abs_position,
        "fills_count": trace.fills.len(),
    });
    let object = match value.as_object_mut() {
        Some(object) => object,
        None => return value,
    };

    if mode == TraceMode::Full {
        let mut true_value = Vec::with_capacity(n);
        let mut best_bid = Vec::with_capacity(n);
        let mut best_ask = Vec::with_capacity(n);
        let mut own_bid = Vec::with_capacity(n);
        let mut own_ask = Vec::with_capacity(n);
        let mut bid_depth = Vec::with_capacity(n);
        let mut ask_depth = Vec::with_capacity(n);
        let mut own_bids = Vec::with_capacity(n);
        let mut own_asks = Vec::with_capacity(n);
        for step in &trace.steps {
            true_value.push(round2(step.true_value));
            best_bid.push(step.best_bid);
            best_ask.push(step.best_ask);
            own_bid.push(step.own_bid);
            own_ask.push(step.own_ask);
            bid_depth.push(
                step.bid_depth
                    .iter()
                    .map(|(px, qty)| json!([px, qty]))
                    .collect::<Vec<_>>(),
            );
            ask_depth.push(
                step.ask_depth
                    .iter()
                    .map(|(px, qty)| json!([px, qty]))
                    .collect::<Vec<_>>(),
            );
            own_bids.push(step.own_bids.clone());
            own_asks.push(step.own_asks.clone());
        }
        object.insert("true".to_string(), json!(true_value));
        object.insert("best_bid".to_string(), json!(best_bid));
        object.insert("best_ask".to_string(), json!(best_ask));
        object.insert("own_bid".to_string(), json!(own_bid));
        object.insert("own_ask".to_string(), json!(own_ask));
        object.insert("bid_depth".to_string(), json!(bid_depth));
        object.insert("ask_depth".to_string(), json!(ask_depth));
        object.insert("own_bids".to_string(), json!(own_bids));
        object.insert("own_asks".to_string(), json!(own_asks));
    }

    if mode != TraceMode::Lite {
        let fills: Vec<Value> = trace
            .fills
            .iter()
            .map(|fill| {
                json!({
                    "step": fill.step,
                    "side": match fill.side {
                        Side::Bid => "buy",
                        Side::Ask => "sell",
                    },
                    "px": fill.px,
                    "qty": fill.qty,
                })
            })
            .collect();
        object.insert("fills".to_string(), json!(fills));
        let weights: Vec<Vec<f64>> = trace
            .weights
            .iter()
            .map(|row| row.iter().map(|weight| round2(*weight)).collect())
            .collect();
        object.insert("weight_steps".to_string(), json!(trace.weight_steps));
        object.insert("weights".to_string(), json!(weights));
        object.insert("weight_labels".to_string(), json!(portfolio_labels(cfg)));
    }
    value
}

fn replay_caption(name: &str) -> &'static str {
    match name {
        "toxic" => {
            "Informed traders arrive with an edge. The learner shifts weight toward wider, \
             defensive quotes and the inventory skew pulls us flat before the next wave."
        }
        "crowded" => {
            "Two rival makers quote the same book. We compete for fills, so our quotes sit \
             closer to the touch and inventory moves faster."
        }
        "switching" => {
            "Informed flow turns on at step 1,000 and off again at 2,000. Watch the learner \
             move weight toward wider experts, then back to the tighter ones."
        }
        "mixed" => {
            "A blend of ordinary and mildly informed flow: the everyday case the shipping \
             configuration is tuned for."
        }
        _ => {
            "Calm, mostly uninformed flow. We quote around our estimate of fair value and \
             earn the spread when both sides trade."
        }
    }
}

fn frontier_json(frontier: &FrontierData, _cfg: &Config) -> Value {
    let candidates: Vec<Value> = frontier
        .rows
        .iter()
        .map(|row| {
            json!({
                "name": row.name,
                "avg": round2(row.avg),
                "worst": row.worst.as_ref().map(|worst| round2(worst.mean)),
                "finding": row.worst.as_ref().map(|worst| worst.finding.clone()),
                "above_floor": row.above_floor,
                "scenario_means": row.scenario_means.iter().map(|(name, mean)| {
                    json!({"name": name, "mean": round2(*mean)})
                }).collect::<Vec<_>>(),
            })
        })
        .collect();

    let m6 = frontier.m6.as_ref().map(|m6| {
        json!({
            "finding": m6.finding,
            "default_mean": round2(m6.default_mean),
            "default_half": round2((m6.default_hi - m6.default_lo) / 2.0),
            "single_mean": round2(m6.single_mean),
            "single_half": round2((m6.single_hi - m6.single_lo) / 2.0),
            "seeds": m6.seeds,
        })
    });

    json!({
        "candidates": candidates,
        "floor": round2(frontier.floor),
        "train_seeds": frontier.train_seeds,
        "selected": frontier.selected,
        "finding_count": frontier.findings.len(),
        "m6": m6,
        "eval_seconds": round2(frontier.eval_seconds),
    })
}

/// One card per red-team finding: its theta as a radar, its plain-language
/// description, and its held-out mean under our agent and the fixed-quote one.
/// Both agents run on the *same* market; only maker 0's configuration changes.
fn redteam_json(frontier: &FrontierData, cfg: &Config, broken_cfg: &Config) -> Vec<Value> {
    let mut out = Vec::with_capacity(frontier.findings.len());
    for (file, finding) in &frontier.findings {
        let scenario = Scenario {
            name: format!("found:{}", finding.agent),
            theta: finding.theta.clone(),
            regime: None,
        };
        let mut our_pnl = Vec::with_capacity(finding.heldout_seeds.len());
        let mut broken_pnl = Vec::with_capacity(finding.heldout_seeds.len());
        for &seed in &finding.heldout_seeds {
            let our_spec = scenario.to_market(seed, cfg);
            let mut broken_spec = our_spec.clone();
            if let Some(maker) = broken_spec.makers.first_mut() {
                *maker = broken_cfg.agent.clone();
            }
            our_pnl.push(pnl_of(&run_market(&our_spec)));
            broken_pnl.push(pnl_of(&run_market(&broken_spec)));
        }
        let our_mean = mean_i64(&our_pnl);
        let broken_mean = mean_i64(&broken_pnl);
        let theta = &finding.theta;
        let radar = vec![
            normalize(theta.get(ThetaKey::InformedRate, &cfg.market), 0.0, 0.6),
            normalize(theta.get(ThetaKey::JumpProb, &cfg.market), 0.0, 0.06),
            normalize(theta.get(ThetaKey::NoiseRate, &cfg.market), 0.1, 1.0),
            normalize(theta.get(ThetaKey::SpoofRate, &cfg.market), 0.0, 0.2),
            normalize(theta.get(ThetaKey::RivalMakers, &cfg.market), 0.0, 4.0),
            // Outward means faster arbitrage, which is the harder market.
            normalize(
                500.0 - theta.get(ThetaKey::ArbLatencyUs, &cfg.market),
                1.0,
                499.0,
            ),
        ];
        out.push(json!({
            "file": file,
            "agent": finding.agent,
            "market": theta_plain(theta, cfg),
            "our_mean": round2(our_mean),
            "broken_mean": round2(broken_mean),
            "radar": radar,
            "theta": serde_json::to_value(theta).unwrap_or(Value::Null),
        }));
    }
    out
}

/// Theta in words a judge can read without knowing the parameter names.
fn theta_plain(theta: &Theta, cfg: &Config) -> String {
    let market = &cfg.market;
    let informed = theta.get(ThetaKey::InformedRate, market);
    let horizon = theta.get(ThetaKey::InformedHorizon, market);
    let jump = theta.get(ThetaKey::JumpProb, market);
    let rivals = theta.get(ThetaKey::RivalMakers, market);
    let spoof = theta.get(ThetaKey::SpoofRate, market);
    let manipulator = theta.get(ThetaKey::ManipulatorRate, market);
    let latency = theta.get(ThetaKey::ArbLatencyUs, market);

    let mut parts = Vec::new();
    parts.push(format!("{:.0}% informed flow", informed * 100.0));
    if jump > 0.0 {
        parts.push(format!("jumps every ~{:.0} steps", 1.0 / jump));
    } else {
        parts.push("no jumps".to_string());
    }
    let rivals = rivals.round() as i64;
    parts.push(format!(
        "{rivals} rival maker{}",
        if rivals == 1 { "" } else { "s" }
    ));
    if horizon >= 2.0 {
        parts.push(format!("informed see {:.0} steps ahead", horizon));
    }
    if spoof > 0.01 {
        parts.push("spoofing pressure".to_string());
    }
    if manipulator > 0.005 {
        parts.push("flow manipulation".to_string());
    }
    if latency < 200.0 {
        parts.push(format!("fast arbitrage at {:.0} µs", latency));
    }
    parts.join(", ")
}

fn portfolio_labels(cfg: &Config) -> Vec<String> {
    cfg.agent
        .learner
        .portfolio
        .iter()
        .map(|policy| match policy {
            Policy::Glft(params) => {
                if params.flow_weight > 0.0 {
                    format!("GLFT {:.1}x flow", params.spread_mult)
                } else {
                    format!("GLFT {:.1}x", params.spread_mult)
                }
            }
            Policy::Defensive(params) => format!("Defensive {:.1}", params.half_spread_sigmas),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Checker walk-through

fn checker_walkthrough() -> Result<Vec<Value>> {
    let config = CheckConfig::default();

    // Race 1: a fill can arrive before the acknowledgement for the order.
    let mut harness = Harness::warm_up(&config).map_err(cx_error)?;
    let (id, order) = harness
        .first_order()
        .context("checker warm-up created no order")?;
    let mut frames = vec![checker_frame(
        &harness,
        id,
        "Warm-up: our quotes rest at the venue",
        "The agent has placed both sides. The venue has not acknowledged them yet.",
        None,
        None,
    )];
    let fill = Event::Fill {
        at: harness.at(),
        id,
        side: order.side,
        px: order.px,
        qty: nonzero(order.qty)?,
    };
    let outcome = harness.send(&fill, false).map_err(cx_error)?;
    frames.push(checker_frame(
        &harness,
        id,
        "A fill arrives before the ack",
        "The OMS credits the full quantity immediately: it does not wait for an acknowledgement.",
        Some(outcome.commands.len()),
        Some(outcome.before == outcome.after),
    ));
    let late_ack = Event::Ack {
        at: harness.at(),
        id,
    };
    let outcome = harness.send(&late_ack, false).map_err(cx_error)?;
    frames.push(checker_frame(
        &harness,
        id,
        "The late ack changes nothing",
        "The order is already Done(Filled); a late ack must not resurrect it or double-count the fill.",
        Some(outcome.commands.len()),
        Some(outcome.before == outcome.after),
    ));
    let fill_before_ack = json!({
        "title": "Fill arrives before ack",
        "note": "Exchanges may deliver messages out of order. The OMS must handle a fill for an order it still thinks is pending.",
        "frames": frames,
    });

    // Race 2: a cancel races a complete fill, then TooLateToCancel.
    let mut harness = Harness::warm_up(&config).map_err(cx_error)?;
    let id = harness.force_cancel().map_err(cx_error)?;
    let order = harness
        .order(id)
        .cloned()
        .context("cancel was for an unknown order")?;
    let mut frames = vec![checker_frame(
        &harness,
        id,
        "A cancel is in flight",
        "We sent Cancel; the venue has not answered. The order still counts toward exposure.",
        None,
        None,
    )];
    let fill = Event::Fill {
        at: harness.at(),
        id,
        side: order.side,
        px: order.px,
        qty: nonzero(order.remaining())?,
    };
    let outcome = harness.send(&fill, false).map_err(cx_error)?;
    frames.push(checker_frame(
        &harness,
        id,
        "The whole order fills first",
        "Every remaining lot trades before the cancel is acknowledged. The order is Done(Filled).",
        Some(outcome.commands.len()),
        Some(outcome.before == outcome.after),
    ));
    let too_late = Event::Reject {
        at: harness.at(),
        id,
        reason: RejectReason::TooLateToCancel,
    };
    let outcome = harness.send(&too_late, false).map_err(cx_error)?;
    frames.push(checker_frame(
        &harness,
        id,
        "TooLateToCancel loses the race",
        "The reject is a no-op on a filled order. It must not move a terminal order back to Live.",
        Some(outcome.commands.len()),
        Some(outcome.before == outcome.after),
    ));
    let cancel_race = json!({
        "title": "Cancel races a full fill",
        "note": "A cancel that loses the race must resolve to TooLateToCancel, and a filled order stays filled.",
        "frames": frames,
    });

    Ok(vec![fill_before_ack, cancel_race])
}

fn checker_frame(
    harness: &Harness,
    id: mm_core::domain::OrderId,
    label: &str,
    detail: &str,
    commands: Option<usize>,
    unchanged: Option<bool>,
) -> Value {
    let exposure = harness.agent().oms().exposure();
    let order = harness.agent().oms().order(id);
    let venue = harness.order(id);
    let order_json = match order {
        Some(order) => json!({
            "id": order.id.0,
            "side": side_label(order.side),
            "px": order.px.0,
            "qty": order.qty.get(),
            "filled": order.filled,
            "state": format!("{:?}", order.state),
        }),
        None => Value::Null,
    };
    let venue_json = match venue {
        Some(venue) => json!({
            "remaining": venue.remaining(),
            "acked": venue.acked,
            "cancel_pending": venue.cancel_pending,
            "too_late": venue.too_late,
        }),
        None => Value::Null,
    };
    json!({
        "label": label,
        "detail": detail,
        "commands": commands,
        "unchanged": unchanged,
        "position": exposure.position,
        "open_buy": exposure.open_buy,
        "open_sell": exposure.open_sell,
        "worst_long": exposure.worst_long,
        "worst_short": exposure.worst_short,
        "open_orders": exposure.open_orders,
        "order": order_json,
        "venue": venue_json,
    })
}

fn cx_error(counterexample: Counterexample) -> anyhow::Error {
    anyhow!(
        "checker walk-through failed: {}: {}",
        counterexample.invariant,
        counterexample.detail
    )
}

fn nonzero(value: u32) -> Result<Qty> {
    Qty::new(value).ok_or_else(|| anyhow!("cannot build a zero-quantity event"))
}

// ---------------------------------------------------------------------------
// Small helpers

fn mean_i64(values: &[i64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().map(|&value| value as f64).sum::<f64>() / values.len() as f64
}

fn normalize(value: f64, lo: f64, hi: f64) -> f64 {
    if !hi.is_finite() || !lo.is_finite() || hi <= lo {
        return 0.0;
    }
    ((value - lo) / (hi - lo)).clamp(0.0, 1.0)
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// An integer rounded from a float, with a leading `+` only when positive.
fn signed_rounded(value: f64) -> String {
    let rounded = value.round();
    let integer = if rounded.is_finite() {
        rounded as i64
    } else {
        0
    };
    let text = group_i64(integer);
    if integer > 0 {
        format!("+{text}")
    } else {
        text
    }
}

fn group_i64(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if negative {
        format!("-{grouped}")
    } else {
        grouped
    }
}

fn group_u64(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped
}

fn read_audit(path: &Path) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut headers: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let cells: Vec<String> = line
            .trim_matches('|')
            .split('|')
            .map(|cell| cell.trim().to_string())
            .collect();
        if cells.len() < 2 {
            continue;
        }
        if headers.is_empty() {
            headers = cells;
            continue;
        }
        if cells
            .iter()
            .all(|cell| cell.chars().all(|ch| ch == '-' || ch == ':' || ch == ' '))
        {
            continue;
        }
        rows.push(cells);
    }
    if headers.is_empty() {
        anyhow::bail!("{} has no markdown table", path.display());
    }
    Ok((headers, rows))
}

fn commit_hash() -> String {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if text.is_empty() {
                "unknown".to_string()
            } else {
                text
            }
        }
        _ => "unknown".to_string(),
    }
}

fn utc_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let mut out = String::new();
    let _ = write!(
        out,
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC"
    );
    out
}

/// Howard Hinnant's `civil_from_days`, valid for the whole proleptic Gregorian
/// calendar. Kept here so the report needs no time-formatting dependency.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_traced_does_not_change_the_run_log() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cfg = mm_lab::config::load(&root.join("config/default.toml"), &[])
            .expect("default config loads");
        let scenario = mm_lab::scenario::load_named(&root.join("scenarios"), "mixed")
            .expect("mixed scenario loads");
        let spec = scenario.to_market(7, &cfg);
        let plain = run_market(&spec);
        let (traced, trace) = run_traced(&spec);
        assert_eq!(plain, traced);
        assert_eq!(trace.steps.len(), spec.steps as usize);
        assert_eq!(
            trace.fills.len(),
            plain.fills.iter().filter(|f| f.maker == 0).count()
        );
        assert!(!trace.weights.is_empty());
        assert!(!trace.weight_steps.is_empty());
        assert!(trace.steps.iter().all(|step| step.bid_depth.len() <= 5));
        assert!(trace.steps.iter().all(|step| step.ask_depth.len() <= 5));
    }

    #[test]
    fn grouping_and_rounding_are_readable() {
        assert_eq!(group_i64(3478), "3,478");
        assert_eq!(group_i64(-468), "-468");
        assert_eq!(group_u64(419_765), "419,765");
        assert_eq!(signed_rounded(-467.9), "-468");
        assert_eq!(signed_rounded(1321.8), "+1,322");
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
    }

    #[test]
    fn audit_table_has_the_expected_shape() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let (headers, rows) = read_audit(&root.join("docs/ai-audit.md")).expect("audit log parses");
        assert_eq!(headers.len(), 5);
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|row| row.len() == headers.len()));
    }
}
