//! `mm frontier`: the average-vs-worst-case frontier over candidate configs.
//!
//! For every candidate in `config/candidates/` this command computes
//!
//! * the average PnL across the seven hand-written scenarios on TRAIN seeds,
//! * the worst held-out mean across every finding in `scenarios/found/`
//!   (each finding's theta replayed with that finding's own held-out seeds),
//!
//! prints the table, and writes `reports/frontier.md`, `reports/frontier.svg`,
//! a frontier section in `reports/bench.md`, and the M6 and no-tape-fallback
//! evidence the spec asks us to defend.
//!
//! Searching is a separate, explicit step (`mm frontier --search`); a plain
//! `mm frontier` only replays what is already on disk, so it stays well under
//! the three-minute budget. Findings are keyed by candidate name and theta
//! hash, so re-running the search overwrites the same files.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use mm_core::policy::{GlftParams, Policy};
use mm_lab::config::{Config, load};
use mm_lab::harness::pnl_all;
use mm_lab::redteam::{Finding, broken_agent_config, load_finding, search, write_finding};
use mm_lab::report::{bootstrap_ci, markdown_table, summarize};
use mm_lab::theta::Scenario;
use toml::Table;

use crate::common::{FOUND_DIR, REPORT_DIR, load_scenarios, report_path};

/// Directory of `*.toml` candidate configs (override lists).
const CANDIDATE_DIR: &str = "config/candidates";
/// Sidecar recording red-team search wall times from the last `--search` run.
const TIMINGS_FILE: &str = "frontier-timings.json";
/// Bootstrap resamples for every interval in this report.
const BOOTSTRAP_RESAMPLES: u32 = 2_000;
/// Fixed bootstrap seed, so intervals are reproducible.
const BOOTSTRAP_SEED: u64 = 7;
/// `single_glft` special case: the spec's "GLFT plus toxicity" baseline.
const SINGLE_GLFT: GlftParams = GlftParams {
    gamma: 0.1,
    spread_mult: 1.6,
    flow_weight: 0.0,
    toxicity_weight: 1.0,
    jump_widen_sigmas: 2.0,
    size: 1,
};

/// One candidate config expressed as an override list.
struct Candidate {
    name: String,
    overrides: Vec<String>,
}

/// Worst held-out mean over all found findings for one candidate.
#[derive(Clone)]
pub struct WorstCase {
    pub mean: f64,
    /// `scenarios/found/<file>` that produced the worst mean.
    pub finding: String,
}

/// One row of the frontier table.
pub struct Row {
    pub name: String,
    /// Mean over the per-scenario train means.
    pub avg: f64,
    /// Per-scenario mean PnL on train seeds, in `load_scenarios` order.
    pub scenario_means: Vec<(String, f64)>,
    /// `None` when `scenarios/found/` is empty.
    pub worst: Option<WorstCase>,
    pub above_floor: bool,
    pub overrides: Vec<String>,
}

/// Cross-mode comparison for the no-tape fallback (spec sections 9 and 16).
pub struct FallbackRow {
    pub scenario: String,
    pub tape_mean: f64,
    pub tape_half: f64,
    pub own_mean: f64,
    pub own_half: f64,
}

/// What the M6 check needs: one finding replayed under two portfolios.
pub struct M6 {
    pub finding: String,
    pub default_mean: f64,
    pub default_lo: f64,
    pub default_hi: f64,
    pub single_mean: f64,
    pub single_lo: f64,
    pub single_hi: f64,
    pub seeds: usize,
    pub theta: mm_lab::theta::Theta,
}

/// Everything both `mm frontier` and `mm report` need from the frontier pass.
pub struct FrontierData {
    pub rows: Vec<Row>,
    pub findings: Vec<(String, Finding)>,
    pub scenarios: Vec<Scenario>,
    pub floor: f64,
    pub train_seeds: u64,
    pub eval_seconds: f64,
    pub m6: Option<M6>,
    pub fallback: Vec<FallbackRow>,
    /// The candidate `winner` selects, if any.
    pub selected: Option<String>,
}

/// Entry point from `main`.
pub fn run(
    config_path: &Path,
    base_sets: &[String],
    search_first: bool,
    train_seeds: u64,
    floor: f64,
) -> Result<()> {
    if train_seeds == 0 {
        bail!("--train-seeds must be at least 1");
    }
    if !floor.is_finite() {
        bail!("--floor must be finite");
    }
    let started = Instant::now();

    let candidates = load_candidates(Path::new(CANDIDATE_DIR))?;
    fs::create_dir_all(REPORT_DIR).with_context(|| format!("creating {REPORT_DIR}/"))?;

    let mut search_times: Vec<(String, f64)> = Vec::new();
    let mut search_total = 0.0;

    if search_first {
        for candidate in &candidates {
            let cfg = build_config(config_path, base_sets, candidate)?;
            let timer = Instant::now();
            let finding = search(&cfg, &candidate.name);
            let seconds = timer.elapsed().as_secs_f64();
            let path = write_finding(Path::new(FOUND_DIR), &finding)
                .with_context(|| format!("writing finding for {:?}", candidate.name))?;
            search_times.push((candidate.name.clone(), seconds));
            search_total += seconds;
            println!(
                "redteam {:<15} {:>7.2} s  search {:>9.1}  held-out {:>9.1}  -> {}",
                candidate.name,
                seconds,
                finding.search_mean,
                finding.heldout_mean,
                path.display()
            );
        }
        println!("redteam total: {search_total:.2} s");
        write_timings(&search_times, search_total)?;
    } else if let Some((times, total)) = read_timings()? {
        search_times = times;
        search_total = total;
    }

    let data = compute_frontier(config_path, base_sets, train_seeds, floor)?;
    let rows = &data.rows;
    let elapsed = data.eval_seconds;
    let total_elapsed = started.elapsed().as_secs_f64();
    let markdown = render_markdown(
        rows,
        floor,
        train_seeds,
        &search_times,
        search_total,
        elapsed,
        data.m6.as_ref(),
        &data.fallback,
        data.scenarios.len(),
        data.findings.len(),
    );
    let frontier_md = report_path("frontier.md");
    fs::write(&frontier_md, &markdown)
        .with_context(|| format!("writing {}", frontier_md.display()))?;

    let svg = render_svg(
        rows,
        floor,
        winner(rows, floor).map(|row| row.name.as_str()),
    );
    let svg_path = report_path("frontier.svg");
    fs::write(&svg_path, &svg).with_context(|| format!("writing {}", svg_path.display()))?;

    append_bench_section(&render_bench_section(rows, floor))?;

    let table = frontier_table(rows, floor);
    println!();
    print!("{table}");
    println!();
    match winner(rows, floor) {
        Some(row) => println!(
            "winner: {} (avg {:.1}, worst held-out {:.1}, floor {:.0})",
            row.name,
            row.avg,
            row.worst.as_ref().map_or(f64::NAN, |w| w.mean),
            floor
        ),
        None => println!("winner: none (no candidate is at or above floor {floor:.0})"),
    }
    println!(
        "wall: eval {elapsed:.2} s, total {total_elapsed:.2} s ({} candidates, {} findings, \
         {train_seeds} train seeds/scenario)",
        rows.len(),
        data.findings.len()
    );
    println!("wrote {}", frontier_md.display());
    println!("wrote {}", svg_path.display());
    Ok(())
}

/// Compute the frontier exactly as `mm frontier` reports it, without writing
/// any files. `mm report` calls this so the HTML page cannot drift from the
/// frontier report: both paths share this function.
pub fn compute_frontier(
    config_path: &Path,
    base_sets: &[String],
    train_seeds: u64,
    floor: f64,
) -> Result<FrontierData> {
    if train_seeds == 0 {
        bail!("train_seeds must be at least 1");
    }
    if !floor.is_finite() {
        bail!("floor must be finite");
    }
    let candidates = load_candidates(Path::new(CANDIDATE_DIR))?;
    let scenarios = load_scenarios()?;
    let findings = load_findings(Path::new(FOUND_DIR))?;

    let eval_started = Instant::now();
    let seed_list: Vec<u64> = (0..train_seeds).collect();
    let mut rows = Vec::with_capacity(candidates.len());
    let mut built: Vec<(String, Config)> = Vec::with_capacity(candidates.len());

    for candidate in &candidates {
        let cfg = build_config(config_path, base_sets, candidate)?;
        let scenario_means = scenario_means(&cfg, &scenarios, &seed_list);
        let avg = mean_of(&scenario_means);
        let worst = worst_case(&cfg, &findings);
        let above_floor = worst.as_ref().is_some_and(|w| w.mean >= floor);
        built.push((candidate.name.clone(), cfg));
        rows.push(Row {
            name: candidate.name.clone(),
            avg,
            scenario_means,
            worst,
            above_floor,
            overrides: candidate.overrides.clone(),
        });
        println!(
            "eval    {:<15} avg {:>9.1}  worst {:>9.1}{}",
            candidate.name,
            avg,
            rows.last()
                .and_then(|row| row.worst.as_ref())
                .map_or(f64::NAN, |worst| worst.mean),
            if above_floor { "" } else { "  (below floor)" }
        );
    }

    let m6 = m6_check(&built, &findings)?;
    let fallback = fallback_table(&built, &scenarios, &seed_list)?;
    let selected = winner(&rows, floor).map(|row| row.name.clone());
    Ok(FrontierData {
        rows,
        findings,
        scenarios,
        floor,
        train_seeds,
        eval_seconds: eval_started.elapsed().as_secs_f64(),
        m6,
        fallback,
        selected,
    })
}

// ---------------------------------------------------------------------------
// Loading

/// Load every `*.toml` candidate in `dir`, sorted by file name.
fn load_candidates(dir: &Path) -> Result<Vec<Candidate>> {
    let entries = fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("toml") && path.is_file() {
            paths.push(path);
        }
    }
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    if paths.is_empty() {
        bail!("no candidate configs in {}", dir.display());
    }

    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| anyhow!("candidate path is not valid UTF-8: {}", path.display()))?
            .to_string();
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading candidate {}", path.display()))?;
        let table: Table = toml::from_str(&text)
            .with_context(|| format!("parsing candidate {}", path.display()))?;
        for key in table.keys() {
            if key != "overrides" {
                bail!(
                    "candidate {name}: unknown key {key:?} (only `overrides = [...]` is allowed)"
                );
            }
        }
        let values = table
            .get("overrides")
            .and_then(|value| value.as_array())
            .ok_or_else(|| anyhow!("candidate {name}: missing `overrides = [...]`"))?;
        let mut overrides = Vec::with_capacity(values.len());
        for value in values {
            let text = value.as_str().ok_or_else(|| {
                anyhow!("candidate {name}: every `overrides` entry must be a string")
            })?;
            overrides.push(text.to_string());
        }
        out.push(Candidate { name, overrides });
    }
    Ok(out)
}

/// Load the base config, apply the candidate overrides, then apply the
/// name-keyed special cases (`broken`, `single_glft`).
fn build_config(base: &Path, base_sets: &[String], candidate: &Candidate) -> Result<Config> {
    let mut sets = base_sets.to_vec();
    sets.extend(candidate.overrides.iter().cloned());
    let mut cfg =
        load(base, &sets).with_context(|| format!("loading candidate {:?}", candidate.name))?;
    match candidate.name.as_str() {
        "broken" => cfg = broken_agent_config(&cfg),
        "single_glft" => cfg.agent.learner.portfolio = vec![Policy::Glft(SINGLE_GLFT)],
        _ => {}
    }
    Ok(cfg)
}

/// Every `*.json` finding in `dir`, sorted by file name, paired with its name.
fn load_findings(dir: &Path) -> Result<Vec<(String, Finding)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("json") && path.is_file() {
            paths.push(path);
        }
    }
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("<invalid path>")
            .to_string();
        let finding =
            load_finding(&path).with_context(|| format!("reloading finding {}", path.display()))?;
        out.push((name, finding));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Measurement

/// The scenario a finding's theta is replayed as.
fn found_scenario(finding: &Finding) -> Scenario {
    Scenario {
        name: format!("found:{}", finding.agent),
        theta: finding.theta.clone(),
        regime: None,
    }
}

/// Mean over the per-scenario means. An empty input has average `0.0`.
fn mean_of(means: &[(String, f64)]) -> f64 {
    if means.is_empty() {
        return 0.0;
    }
    means.iter().map(|(_, mean)| *mean).sum::<f64>() / means.len() as f64
}

/// Arithmetic mean of integer PnL, reduced sequentially in input order.
fn mean(pnl: &[i64]) -> f64 {
    if pnl.is_empty() {
        return 0.0;
    }
    pnl.iter().map(|&x| x as f64).sum::<f64>() / pnl.len() as f64
}

/// Mean PnL per hand-written scenario over `seeds`, in scenario order.
fn scenario_means(cfg: &Config, scenarios: &[Scenario], seeds: &[u64]) -> Vec<(String, f64)> {
    let mut jobs = Vec::with_capacity(scenarios.len().saturating_mul(seeds.len()));
    for scenario in scenarios {
        for &seed in seeds {
            jobs.push((scenario.clone(), seed));
        }
    }
    let pnl = pnl_all(cfg, &jobs);
    let width = seeds.len();

    let mut out = Vec::with_capacity(scenarios.len());
    for (index, scenario) in scenarios.iter().enumerate() {
        let start = index.saturating_mul(width);
        let end = start.saturating_add(width).min(pnl.len());
        out.push((scenario.name.clone(), mean(&pnl[start..end])));
    }
    out
}

/// Worst held-out mean over every finding, replayed with each finding's own
/// held-out seeds. Ties keep the first (file-name order) finding.
///
/// Findings with an identical theta *and* an identical held-out seed list are
/// replayed once: two such findings must produce the same mean under the same
/// config, because a run is a pure function of (theta, seed, config). The
/// red-team searches share one RNG seed, so duplicate winners are common and
/// this removes a large part of the most expensive phase.
fn worst_case(cfg: &Config, findings: &[(String, Finding)]) -> Option<WorstCase> {
    if findings.is_empty() {
        return None;
    }

    // (serialized theta, held-out seeds, representative finding index)
    let mut groups: Vec<(String, Vec<u64>, usize)> = Vec::new();
    let mut group_of: Vec<usize> = Vec::with_capacity(findings.len());
    for (index, (_, finding)) in findings.iter().enumerate() {
        let key = serde_json::to_string(&finding.theta).unwrap_or_default();
        let group = groups
            .iter()
            .position(|(theta, seeds, _)| *theta == key && *seeds == finding.heldout_seeds);
        let group = match group {
            Some(index) => index,
            None => {
                groups.push((key, finding.heldout_seeds.clone(), index));
                groups.len() - 1
            }
        };
        group_of.push(group);
    }

    let mut jobs = Vec::new();
    for (_, seeds, representative) in &groups {
        let finding = &findings[*representative].1;
        for &seed in seeds {
            jobs.push((found_scenario(finding), seed));
        }
    }
    let pnl = pnl_all(cfg, &jobs);

    // Mean per unique group, sequentially in key order.
    let mut means = Vec::with_capacity(groups.len());
    let mut offset: usize = 0;
    for (_, seeds, _) in &groups {
        let end = offset.saturating_add(seeds.len()).min(pnl.len());
        means.push(mean(&pnl[offset.min(pnl.len())..end]));
        offset = end;
    }

    let mut worst: Option<WorstCase> = None;
    for ((name, _), group) in findings.iter().zip(&group_of) {
        let value = means.get(*group).copied().unwrap_or(0.0);
        if worst.as_ref().is_none_or(|current| value < current.mean) {
            worst = Some(WorstCase {
                mean: value,
                finding: name.clone(),
            });
        }
    }
    worst
}

/// Replay one finding under `cfg`.
fn replay(finding: &Finding, cfg: &Config) -> Vec<i64> {
    let jobs: Vec<(Scenario, u64)> = finding
        .heldout_seeds
        .iter()
        .map(|&seed| (found_scenario(finding), seed))
        .collect();
    pnl_all(cfg, &jobs)
}

/// First config with `name`, if it was built.
fn config_named<'a>(built: &'a [(String, Config)], name: &str) -> Result<&'a Config> {
    built
        .iter()
        .find(|(candidate, _)| candidate == name)
        .map(|(_, cfg)| cfg)
        .ok_or_else(|| anyhow!("candidate {name:?} is missing from {CANDIDATE_DIR}/"))
}

/// M6: replay the worst `single_glft` finding under the Hedge portfolio
/// (`default`) and under the single-GLFT portfolio.
fn m6_check(built: &[(String, Config)], findings: &[(String, Finding)]) -> Result<Option<M6>> {
    let default_cfg = config_named(built, "default")?;
    let single_cfg = config_named(built, "single_glft")?;

    // The finding that is worst for the single-GLFT agent, so the test is not
    // cherry-picked on the candidate we want to win.
    let mut worst: Option<(&Finding, String, f64)> = None;
    for (name, finding) in findings {
        if finding.agent != "single_glft" {
            continue;
        }
        let value = mean(&replay(finding, single_cfg));
        if worst
            .as_ref()
            .is_none_or(|(_, _, current)| value < *current)
        {
            worst = Some((finding, name.clone(), value));
        }
    }
    let Some((finding, name, _)) = worst else {
        return Ok(None);
    };

    let single_pnl = replay(finding, single_cfg);
    let default_pnl = replay(finding, default_cfg);
    let (single_mean, single_lo, single_hi) =
        bootstrap_ci(&single_pnl, BOOTSTRAP_RESAMPLES, BOOTSTRAP_SEED);
    let (default_mean, default_lo, default_hi) =
        bootstrap_ci(&default_pnl, BOOTSTRAP_RESAMPLES, BOOTSTRAP_SEED);
    Ok(Some(M6 {
        finding: name,
        default_mean,
        default_lo,
        default_hi,
        single_mean,
        single_lo,
        single_hi,
        seeds: finding.heldout_seeds.len(),
        theta: finding.theta.clone(),
    }))
}

/// Per-scenario PnL summary for one config/mode.
fn scenario_summaries(
    cfg: &Config,
    scenarios: &[Scenario],
    seeds: &[u64],
) -> Vec<(String, f64, f64, f64)> {
    let mut jobs = Vec::with_capacity(scenarios.len().saturating_mul(seeds.len()));
    for scenario in scenarios {
        for &seed in seeds {
            jobs.push((scenario.clone(), seed));
        }
    }
    let pnl = pnl_all(cfg, &jobs);
    let width = seeds.len();
    let mut out = Vec::with_capacity(scenarios.len());
    for (index, scenario) in scenarios.iter().enumerate() {
        let start = index.saturating_mul(width);
        let end = start.saturating_add(width).min(pnl.len());
        let summary = summarize(&pnl[start..end], BOOTSTRAP_SEED);
        out.push((scenario.name.clone(), summary.mean, summary.lo, summary.hi));
    }
    out
}

/// The no-tape fallback (spec sections 9 and 16): the same seven scenarios on
/// train seeds with the learner scoring experts on the public tape vs only on
/// our own fills.
fn fallback_table(
    built: &[(String, Config)],
    scenarios: &[Scenario],
    seeds: &[u64],
) -> Result<Vec<FallbackRow>> {
    let tape_cfg = config_named(built, "default")?;
    let mut own_cfg = tape_cfg.clone();
    own_cfg.agent.learner.use_tape = false;

    let tape = scenario_summaries(tape_cfg, scenarios, seeds);
    let own = scenario_summaries(&own_cfg, scenarios, seeds);
    let mut rows = Vec::with_capacity(tape.len());
    for (index, (name, tape_mean, tape_lo, tape_hi)) in tape.iter().enumerate() {
        let (_, own_mean, own_lo, own_hi) = own
            .get(index)
            .cloned()
            .unwrap_or_else(|| (name.clone(), 0.0, 0.0, 0.0));
        rows.push(FallbackRow {
            scenario: name.clone(),
            tape_mean: *tape_mean,
            tape_half: (tape_hi - tape_lo) / 2.0,
            own_mean,
            own_half: (own_hi - own_lo) / 2.0,
        });
    }
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Selection

/// Pick the config with the best average among those at or above the floor
/// (spec section 8.5). Ties break on name so the choice is deterministic.
fn winner(rows: &[Row], floor: f64) -> Option<&Row> {
    let mut best: Option<&Row> = None;
    for row in rows {
        let Some(worst) = &row.worst else {
            continue;
        };
        if worst.mean < floor {
            continue;
        }
        let better = best.is_none_or(|current| {
            row.avg
                .total_cmp(&current.avg)
                .then_with(|| current.name.cmp(&row.name))
                .is_gt()
        });
        if better {
            best = Some(row);
        }
    }
    best
}

// ---------------------------------------------------------------------------
// Rendering

fn frontier_table(rows: &[Row], _floor: f64) -> String {
    let headers = [
        "Candidate",
        "Avg PnL (train, 7 scenarios)",
        "Worst held-out mean",
        "Worst finding",
        "Above floor",
    ];
    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            vec![
                row.name.clone(),
                format!("{:.1}", row.avg),
                row.worst
                    .as_ref()
                    .map_or("n/a".to_string(), |w| format!("{:.1}", w.mean)),
                row.worst
                    .as_ref()
                    .map_or("n/a".to_string(), |w| w.finding.clone()),
                if row.worst.is_none() {
                    "n/a".to_string()
                } else if row.above_floor {
                    "yes".to_string()
                } else {
                    "no".to_string()
                },
            ]
        })
        .collect();
    markdown_table(&headers, &table_rows)
}

fn fmt_mean_half(mean: f64, lo: f64, hi: f64) -> String {
    format!("{mean:.1} ± {:.1}", (hi - lo) / 2.0)
}

/// The frontier section appended to `reports/bench.md`.
fn render_bench_section(rows: &[Row], floor: f64) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## Frontier");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Average PnL across the seven hand-written scenarios on train seeds \
         versus the worst held-out mean over every finding in `scenarios/found/`. \
         Floor: `{floor:.0}` ticks. Full method, M6 and no-tape-fallback evidence: \
         `reports/frontier.md`; scatter: `reports/frontier.svg`."
    );
    let _ = writeln!(out);
    out.push_str(&frontier_table(rows, floor));
    let _ = writeln!(out);
    match winner(rows, floor) {
        Some(row) => {
            let worst = row.worst.as_ref().map_or(f64::NAN, |w| w.mean);
            let _ = writeln!(
                out,
                "**Selected:** `{}` — best average among candidates at or above \
                 the floor (avg {:.1}, worst held-out {:.1}).",
                row.name, row.avg, worst
            );
        }
        None => {
            let _ = writeln!(
                out,
                "**Selected:** none — no candidate reaches the floor of {floor:.0}."
            );
        }
    }
    out
}

/// Append (or replace) the frontier section in `reports/bench.md`, leaving the
/// existing bench output untouched.
fn append_bench_section(section: &str) -> Result<()> {
    let path = report_path("bench.md");
    let Ok(existing) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let head = match existing.split_once("\n## Frontier") {
        Some((head, _)) => head.to_string(),
        None => existing,
    };
    let mut out = head;
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    out.push_str(section);
    fs::write(&path, out).with_context(|| format!("writing {}", path.display()))
}

#[allow(clippy::too_many_arguments)]
fn render_markdown(
    rows: &[Row],
    floor: f64,
    train_seeds: u64,
    search_times: &[(String, f64)],
    search_total: f64,
    elapsed: f64,
    m6: Option<&M6>,
    fallback: &[FallbackRow],
    scenario_count: usize,
    finding_count: usize,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Frontier report");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "The frontier makes the average-vs-worst-case trade-off explicit and \
         measured (spec sections 2, 8.5 and 16). Each candidate config is scored \
         twice: an **average** over the seven hand-written scenarios on TRAIN \
         seeds `0..{train_seeds}` (never a held-out seed), and a **worst case** \
         over every red-team finding in `scenarios/found/`, replayed with that \
         finding's own held-out seeds. Selection never looks at held-out seeds \
         except through this worst-case constraint, so it is not tuned to them."
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "`mm frontier` loads `config/default.toml`, applies each candidate's \
         `overrides` from `config/candidates/<name>.toml`, and reuses the findings \
         already on disk; `mm frontier --search` is the separate red-team step that \
         finds them (budget 40 from `[redteam]`). The table covers {scenario_count} \
         candidates and {finding_count} findings."
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "## Frontier");
    let _ = writeln!(out);
    out.push_str(&frontier_table(rows, floor));
    let _ = writeln!(out);

    let _ = writeln!(out, "## Floor and selection");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "We propose a floor of **{floor:.0} ticks**. One PnL unit is one tick x \
         one lot; at the 20-lot position cap, -1,000 is a 50-tick adverse move held \
         to the end of a run. It is also one fifth of the risk gate's \
         `max_drawdown` (5,000) and above the deliberately broken agent's worst \
         case (see the table), so it separates 'survives the worst market the red \
         team has found' from 'does not' without being unreachable. The floor is a \
         risk appetite, not a fitted number: it is fixed in advance and passed to \
         `mm frontier --floor`."
    );
    let _ = writeln!(out);
    match winner(rows, floor) {
        Some(row) => {
            let worst = row.worst.as_ref().map_or(f64::NAN, |w| w.mean);
            let _ = writeln!(
                out,
                "**Selected: `{}`** — the best average ({:.1}) among the candidates \
                 whose worst held-out mean ({:.1}) is at or above the floor. {}",
                row.name,
                row.avg,
                worst,
                selection_note(row, rows, floor)
            );
        }
        None => {
            let _ = writeln!(
                out,
                "**Selected: none.** No candidate's worst held-out mean reaches \
                 {floor:.0}; the frontier says the current portfolio is not \
                 defensible at this risk appetite and the next step is a wider \
                 candidate or a lower floor agreed by the owner."
            );
        }
    }
    if let (Some(low), Some(default)) = (
        rows.iter().find(|row| row.name == "low_position"),
        rows.iter().find(|row| row.name == "default"),
    ) && let (Some(low_worst), Some(default_worst)) = (&low.worst, &default.worst)
    {
        let _ = writeln!(
            out,
            "The frontier is not a formality: `low_position` gives up {:.1} of \
             average PnL for a {:.1} better worst case than `default`, while the \
             winner improves both. That is the trade-off the spec asks us to \
             state instead of hiding.",
            default.avg - low.avg,
            low_worst.mean - default_worst.mean
        );
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "## Per-scenario train means");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Mean PnL per scenario on train seeds `0..{train_seeds}`, in scenario \
         order. The frontier's average is the plain mean of these seven numbers."
    );
    let _ = writeln!(out);
    let mut headers: Vec<String> = vec!["Candidate".to_string()];
    if let Some(first) = rows.first() {
        for (name, _) in &first.scenario_means {
            headers.push(name.clone());
        }
    }
    headers.push("Avg".to_string());
    let header_refs: Vec<&str> = headers.iter().map(String::as_str).collect();
    let table_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let mut cells = vec![row.name.clone()];
            for (_, value) in &row.scenario_means {
                cells.push(format!("{value:.1}"));
            }
            cells.push(format!("{:.1}", row.avg));
            cells
        })
        .collect();
    out.push_str(&markdown_table(&header_refs, &table_rows));
    let _ = writeln!(out);

    let _ = writeln!(
        out,
        "## M6: Hedge beats single GLFT on GLFT's own worst finding"
    );
    let _ = writeln!(out);
    match m6 {
        Some(m6) => {
            let _ = writeln!(
                out,
                "The finding `{}` (the worst of the `single_glft` candidate's \
                 findings under the single-GLFT portfolio) is replayed with its {} \
                 held-out seeds against two portfolios. Intervals are percentile \
                 bootstraps (2,000 resamples, fixed seed {}).",
                m6.finding, m6.seeds, BOOTSTRAP_SEED
            );
            let _ = writeln!(out);
            let headers = ["Agent", "Portfolio", "Held-out mean (95% CI)"];
            let table_rows = vec![
                vec![
                    "default".to_string(),
                    "Hedge over 9 experts".to_string(),
                    fmt_mean_half(m6.default_mean, m6.default_lo, m6.default_hi),
                ],
                vec![
                    "single_glft".to_string(),
                    "one GLFT + toxicity".to_string(),
                    fmt_mean_half(m6.single_mean, m6.single_lo, m6.single_hi),
                ],
            ];
            out.push_str(&markdown_table(&headers, &table_rows));
            let _ = writeln!(out);
            let delta = m6.default_mean - m6.single_mean;
            let verdict = if delta > 0.0 {
                "Hedge beats single GLFT: **PASS**."
            } else {
                "Hedge does not beat single GLFT on this finding: **FAIL**."
            };
            let _ = writeln!(
                out,
                "Difference (Hedge - single GLFT): **{:+.1} ticks**. {} The \
                 theta is reproduced below so the check is replayable without the \
                 search.",
                delta, verdict
            );
            let _ = writeln!(out);
            let _ = writeln!(out, "```json");
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string(&m6.theta).unwrap_or_else(|_| "{}".to_string())
            );
            let _ = writeln!(out, "```");
        }
        None => {
            let _ = writeln!(
                out,
                "No `single_glft` finding is on disk. Run `mm frontier --search` \
                 first."
            );
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "## No-tape fallback (spec sections 9 and 16)");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "If the tournament publishes no usable tape, the learner scores experts \
         on our own fills only (`agent.learner.use_tape=false`). The same seven \
         scenarios on train seeds `0..{train_seeds}` with the shipping default:"
    );
    let _ = writeln!(out);
    let headers = [
        "Scenario",
        "Tape (95% CI)",
        "Own fills only (95% CI)",
        "Change",
    ];
    let table_rows: Vec<Vec<String>> = fallback
        .iter()
        .map(|row| {
            vec![
                row.scenario.clone(),
                format!("{:.1} ± {:.1}", row.tape_mean, row.tape_half),
                format!("{:.1} ± {:.1}", row.own_mean, row.own_half),
                format!("{:+.1}", row.own_mean - row.tape_mean),
            ]
        })
        .collect();
    out.push_str(&markdown_table(&headers, &table_rows));
    let _ = writeln!(out);
    let tape_avg = if fallback.is_empty() {
        0.0
    } else {
        fallback.iter().map(|row| row.tape_mean).sum::<f64>() / fallback.len() as f64
    };
    let own_avg = if fallback.is_empty() {
        0.0
    } else {
        fallback.iter().map(|row| row.own_mean).sum::<f64>() / fallback.len() as f64
    };
    let _ = writeln!(
        out,
        "Average over scenarios: tape **{tape_avg:.1}**, own fills only \
         **{own_avg:.1}** ({:+.1}). The fallback is weaker (it cannot score the \
         experts it is not following, so it latches more slowly) but it keeps the \
         agent working; that is the honest limit we defend.",
        own_avg - tape_avg
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "## Candidate definitions");
    let _ = writeln!(out);
    for row in rows {
        let _ = writeln!(
            out,
            "- `{}`: {}",
            row.name,
            describe_overrides(&row.name, &row.overrides)
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Except for `broken`, every candidate keeps the first GLFT portfolio \
         entry identical to the default (spread_mult 1.6, flow_weight 0.0). The \
         simulator derives rival makers from that entry, so this keeps the rival \
         population identical across candidates and the comparison isolates our \
         own agent. `broken` deliberately changes it, which is part of why its \
         market behaves differently."
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "## Timings");
    let _ = writeln!(out);
    if search_times.is_empty() {
        let _ = writeln!(
            out,
            "No search timings recorded (findings reused from disk). Run \
             `mm frontier --search` to refresh them."
        );
    } else {
        let _ = writeln!(out, "| Red-team run | Wall time (s) |");
        let _ = writeln!(out, "| --- | ---: |");
        for (name, seconds) in search_times {
            let _ = writeln!(out, "| {name} | {seconds:.2} |");
        }
        let _ = writeln!(out, "| **total** | **{search_total:.2}** |");
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "`mm frontier` wall time for this report: **{elapsed:.2} s** with no \
         search. The phase is CPU-bound and dominated by replaying every \
         found theta against every candidate, so it grows with \
         candidates x findings x held-out seeds."
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "## Reproduce");
    let _ = writeln!(out);
    let _ = writeln!(out, "```text");
    let _ = writeln!(
        out,
        "mm frontier --search        # red-team every candidate (minutes)"
    );
    let _ = writeln!(
        out,
        "mm frontier                  # this report (replay only)"
    );
    let _ = writeln!(out, "cargo test --release --locked -p mm-cli");
    let _ = writeln!(out, "```");
    out
}

/// One clause explaining why the winner beats the alternatives, including any
/// candidate with a higher average that the floor removed.
fn selection_note(winner: &Row, rows: &[Row], floor: f64) -> String {
    let mut best_failing: Option<&Row> = None;
    for row in rows {
        if row.name == winner.name {
            continue;
        }
        let Some(worst) = &row.worst else {
            continue;
        };
        if worst.mean >= floor || row.avg <= winner.avg {
            continue;
        }
        if best_failing.is_none_or(|current| row.avg > current.avg) {
            best_failing = Some(row);
        }
    }
    let below: Vec<&str> = rows
        .iter()
        .filter(|row| row.worst.as_ref().is_some_and(|w| w.mean < floor))
        .map(|row| row.name.as_str())
        .collect();

    let mut note = String::new();
    match best_failing {
        Some(row) => {
            let _ = write!(
                note,
                "The floor costs {:.1} average PnL: `{}` averages {:.1} but its \
                 worst held-out mean ({:.1}) misses it. ",
                winner.avg - row.avg,
                row.name,
                row.avg,
                row.worst.as_ref().map_or(f64::NAN, |w| w.mean)
            );
        }
        None => {
            note.push_str(
                "No candidate with a higher average misses the floor, so the \
                 floor costs no average PnL in this candidate set. ",
            );
        }
    }
    if let Some(default) = rows.iter().find(|row| row.name == "default")
        && default.name != winner.name
    {
        let worst_delta = match (&winner.worst, &default.worst) {
            (Some(w), Some(d)) => w.mean - d.mean,
            _ => f64::NAN,
        };
        let _ = write!(
            note,
            "Against the shipping `default`, `{}` is {:+.1} average and \
                 {:+.1} worst-case. ",
            winner.name,
            winner.avg - default.avg,
            worst_delta
        );
    }
    if !below.is_empty() {
        let _ = write!(note, "Below the floor: {}.", below.join(", "));
    }
    note
}

/// Human-readable summary of a candidate's override list, including the two
/// name-keyed special cases.
fn describe_overrides(name: &str, overrides: &[String]) -> String {
    match name {
        "broken" => {
            return "special case: `broken_agent_config` — one fixed-width GLFT, \
                    no toxicity/flow/jump response, near-zero inventory skew"
                .to_string();
        }
        "single_glft" => {
            return "special case: one GLFT + toxicity expert (the spec's baseline), \
                    no Hedge"
                .to_string();
        }
        _ => {}
    }
    if overrides.is_empty() {
        return "no overrides (default.toml as shipped)".to_string();
    }
    let mut out = String::new();
    for (index, spec) in overrides.iter().enumerate() {
        if index > 0 {
            out.push_str("; ");
        }
        // The portfolio override is very long; name the change instead.
        if let Some((key, _)) = spec.split_once('=')
            && key.trim() == "agent.learner.portfolio"
        {
            out.push_str("`agent.learner.portfolio` replaced (see the .toml)");
            continue;
        }
        out.push('`');
        out.push_str(spec);
        out.push('`');
    }
    out
}

// ---------------------------------------------------------------------------
// SVG (written by hand, no plotting dependency)

/// Scatter of average PnL (y) against worst held-out mean (x), with the floor
/// as a vertical line. Points are labelled with the candidate name.
fn render_svg(rows: &[Row], floor: f64, winner_name: Option<&str>) -> String {
    const WIDTH: f64 = 940.0;
    const HEIGHT: f64 = 580.0;
    const LEFT: f64 = 110.0;
    const RIGHT: f64 = 40.0;
    const TOP: f64 = 70.0;
    const BOTTOM: f64 = 112.0;
    let plot_w = WIDTH - LEFT - RIGHT;
    let plot_h = HEIGHT - TOP - BOTTOM;

    let points: Vec<&Row> = rows.iter().filter(|row| row.worst.is_some()).collect();
    let mut x_min = floor;
    let mut x_max = floor;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for row in &points {
        if let Some(worst) = &row.worst {
            x_min = x_min.min(worst.mean);
            x_max = x_max.max(worst.mean);
        }
        y_min = y_min.min(row.avg);
        y_max = y_max.max(row.avg);
    }
    if !y_min.is_finite() {
        y_min = 0.0;
    }
    if !y_max.is_finite() {
        y_max = 1.0;
    }
    let x_pad = ((x_max - x_min) * 0.08).max(50.0);
    let y_pad = ((y_max - y_min) * 0.10).max(50.0);
    let x_lo = x_min - x_pad;
    let x_hi = x_max + x_pad;
    let y_lo = y_min - y_pad;
    let y_hi = y_max + y_pad;
    let x_span = (x_hi - x_lo).max(1.0);
    let y_span = (y_hi - y_lo).max(1.0);

    let x_of = |value: f64| LEFT + (value - x_lo) / x_span * plot_w;
    let y_of = |value: f64| TOP + (y_hi - value) / y_span * plot_h;

    let mut svg = String::new();
    let _ = writeln!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}" font-family="Helvetica, Arial, sans-serif">"##
    );
    let _ = writeln!(
        svg,
        r##"<rect width="{WIDTH}" height="{HEIGHT}" fill="#ffffff"/>"##
    );
    let _ = writeln!(
        svg,
        r##"<text x="{LEFT}" y="34" font-size="20" font-weight="bold" fill="#1f2937">Yubi frontier: average vs worst held-out market</text>"##
    );
    let _ = writeln!(
        svg,
        r##"<text x="{LEFT}" y="54" font-size="12" fill="#6b7280">x = worst held-out mean over every found scenario; y = mean over 7 hand-written scenarios on train seeds. Points right of the floor clear it.</text>"##
    );

    // Plot frame.
    let _ = writeln!(
        svg,
        r##"<rect x="{LEFT}" y="{TOP}" width="{plot_w}" height="{plot_h}" fill="#fafafa" stroke="#d1d5db"/>"##
    );

    // Y grid and labels.
    for step in 0..=4 {
        let value = y_lo + (y_hi - y_lo) * f64::from(step) / 4.0;
        let y = y_of(value);
        let _ = writeln!(
            svg,
            r##"<line x1="{LEFT}" y1="{y:.2}" x2="{:.2}" y2="{y:.2}" stroke="#e5e7eb"/>"##,
            LEFT + plot_w
        );
        let _ = writeln!(
            svg,
            r##"<text x="{:.2}" y="{:.2}" font-size="11" fill="#6b7280" text-anchor="end">{value:.0}</text>"##,
            LEFT - 8.0,
            y + 4.0
        );
    }
    // X grid and labels.
    for step in 0..=4 {
        let value = x_lo + (x_hi - x_lo) * f64::from(step) / 4.0;
        let x = x_of(value);
        let _ = writeln!(
            svg,
            r##"<line x1="{x:.2}" y1="{TOP}" x2="{x:.2}" y2="{:.2}" stroke="#e5e7eb"/>"##,
            TOP + plot_h
        );
        let _ = writeln!(
            svg,
            r##"<text x="{x:.2}" y="{:.2}" font-size="11" fill="#6b7280" text-anchor="middle">{value:.0}</text>"##,
            TOP + plot_h + 20.0
        );
    }

    // Axis titles.
    let _ = writeln!(
        svg,
        r##"<text x="{:.2}" y="{:.2}" font-size="13" fill="#374151" text-anchor="middle">Worst held-out mean PnL (ticks x lots)</text>"##,
        LEFT + plot_w / 2.0,
        HEIGHT - 20.0
    );
    let _ = writeln!(
        svg,
        r##"<text x="26" y="{:.2}" font-size="13" fill="#374151" text-anchor="middle" transform="rotate(-90 26 {:.2})">Average PnL, 7 scenarios, train seeds</text>"##,
        TOP + plot_h / 2.0,
        TOP + plot_h / 2.0
    );

    // Floor line and label.
    let floor_x = x_of(floor);
    let _ = writeln!(
        svg,
        r##"<line x1="{floor_x:.2}" y1="{TOP}" x2="{floor_x:.2}" y2="{:.2}" stroke="#dc2626" stroke-width="2" stroke-dasharray="7 5"/>"##,
        TOP + plot_h
    );
    let _ = writeln!(
        svg,
        r##"<text x="{:.2}" y="{:.2}" font-size="12" font-weight="bold" fill="#dc2626">floor = {floor:.0}</text>"##,
        floor_x + 6.0,
        TOP + 16.0
    );

    // Points, then labels with a small greedy overlap-avoidance pass.
    struct LabelBox {
        left: f64,
        right: f64,
        top: f64,
        bottom: f64,
    }
    let mut placed: Vec<LabelBox> = Vec::new();
    for row in &points {
        let Some(worst) = &row.worst else {
            continue;
        };
        let x = x_of(worst.mean);
        let y = y_of(row.avg);
        let is_winner = winner_name == Some(row.name.as_str());
        let (fill, radius) = if is_winner {
            ("#ea580c", 7.0)
        } else {
            ("#2563eb", 5.0)
        };
        let _ = writeln!(
            svg,
            r##"<circle cx="{x:.2}" cy="{y:.2}" r="{radius}" fill="{fill}" stroke="#ffffff" stroke-width="1.5"><title>{0}: avg {1:.1}, worst {2:.1}</title></circle>"##,
            row.name, row.avg, worst.mean
        );
    }
    for row in &points {
        let Some(worst) = &row.worst else {
            continue;
        };
        let x = x_of(worst.mean);
        let y = y_of(row.avg);
        let width = row.name.chars().count() as f64 * 6.8;
        let offsets = [
            (10.0, -8.0),
            (10.0, 16.0),
            (-width - 10.0, -8.0),
            (-width - 10.0, 16.0),
            (10.0, -26.0),
            (10.0, 34.0),
            (-width - 10.0, -26.0),
            (-width - 10.0, 34.0),
        ];
        let mut chosen = (10.0, 16.0);
        for (dx, dy) in offsets {
            let left = x + dx;
            let top = y + dy - 10.0;
            let bottom = y + dy + 3.0;
            let inside = left >= LEFT + 2.0
                && left + width <= LEFT + plot_w - 2.0
                && top >= TOP + 2.0
                && bottom <= TOP + plot_h - 2.0;
            let overlaps = placed.iter().any(|box_| {
                left < box_.right
                    && left + width > box_.left
                    && top < box_.bottom
                    && bottom > box_.top
            });
            if inside && !overlaps {
                chosen = (dx, dy);
                break;
            }
        }
        placed.push(LabelBox {
            left: x + chosen.0,
            right: x + chosen.0 + width,
            top: y + chosen.1 - 10.0,
            bottom: y + chosen.1 + 3.0,
        });
        let _ = writeln!(
            svg,
            r##"<text x="{:.2}" y="{:.2}" font-size="12" fill="#111827" text-anchor="start">{}</text>"##,
            x + chosen.0,
            y + chosen.1,
            row.name
        );
    }

    // Legend, below the x tick labels and above the x-axis title.
    let legend_y = HEIGHT - 58.0;
    let _ = writeln!(
        svg,
        r##"<circle cx="{:.2}" cy="{legend_y:.2}" r="5" fill="#ea580c"/><text x="{:.2}" y="{:.2}" font-size="12" fill="#374151">selected</text>"##,
        LEFT + 8.0,
        LEFT + 18.0,
        legend_y + 4.0
    );
    let _ = writeln!(
        svg,
        r##"<circle cx="{:.2}" cy="{legend_y:.2}" r="5" fill="#2563eb"/><text x="{:.2}" y="{:.2}" font-size="12" fill="#374151">other candidate</text>"##,
        LEFT + 100.0,
        LEFT + 110.0,
        legend_y + 4.0
    );
    let _ = writeln!(
        svg,
        r##"<line x1="{:.2}" y1="{legend_y:.2}" x2="{:.2}" y2="{legend_y:.2}" stroke="#dc2626" stroke-width="2" stroke-dasharray="7 5"/><text x="{:.2}" y="{:.2}" font-size="12" fill="#374151">floor</text>"##,
        LEFT + 250.0,
        LEFT + 280.0,
        LEFT + 288.0,
        legend_y + 4.0
    );

    let _ = writeln!(svg, "</svg>");
    svg
}

// ---------------------------------------------------------------------------
// Timings sidecar

/// `(per-candidate wall times, total wall time)`.
type SearchTimings = (Vec<(String, f64)>, f64);

fn write_timings(times: &[(String, f64)], total: f64) -> Result<()> {
    let mut per_candidate = serde_json::Map::new();
    for (name, seconds) in times {
        per_candidate.insert(name.clone(), serde_json::json!(seconds));
    }
    let value = serde_json::json!({
        "total_seconds": total,
        "candidates": per_candidate,
    });
    let path = report_path(TIMINGS_FILE);
    let text = serde_json::to_string_pretty(&value)? + "\n";
    fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
}

fn read_timings() -> Result<Option<SearchTimings>> {
    let path = report_path(TIMINGS_FILE);
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(None);
    };
    let value: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let total = value
        .get("total_seconds")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    let mut times = Vec::new();
    if let Some(map) = value.get("candidates").and_then(|v| v.as_object()) {
        for (name, seconds) in map {
            if let Some(seconds) = seconds.as_f64() {
                times.push((name.clone(), seconds));
            }
        }
    }
    // serde_json maps preserve insertion order only with a feature flag; sort
    // by name so the report is stable regardless.
    times.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Some((times, total)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, avg: f64, worst: Option<f64>) -> Row {
        Row {
            name: name.to_string(),
            avg,
            scenario_means: Vec::new(),
            worst: worst.map(|mean| WorstCase {
                mean,
                finding: format!("{name}-deadbeef.json"),
            }),
            above_floor: false,
            overrides: Vec::new(),
        }
    }

    #[test]
    fn winner_is_the_best_average_at_or_above_the_floor() {
        let rows = vec![
            row("high", 2_000.0, Some(-1_500.0)),
            row("safe", 1_100.0, Some(-600.0)),
            row("safer", 900.0, Some(-100.0)),
        ];
        let selected = winner(&rows, -1_000.0);
        assert_eq!(selected.map(|r| r.name.as_str()), Some("safe"));
    }

    #[test]
    fn winner_ignores_candidates_without_findings_and_breaks_ties_by_name() {
        let rows = vec![
            row("no_finding", 9_999.0, None),
            row("b", 1_000.0, Some(0.0)),
            row("a", 1_000.0, Some(0.0)),
        ];
        let selected = winner(&rows, -1_000.0);
        assert_eq!(selected.map(|r| r.name.as_str()), Some("a"));
    }

    #[test]
    fn winner_is_none_when_every_candidate_misses_the_floor() {
        let rows = vec![
            row("a", 1_000.0, Some(-5_000.0)),
            row("b", 900.0, Some(-2_000.0)),
        ];
        assert!(winner(&rows, -1_000.0).is_none());
    }

    #[test]
    fn mean_of_is_the_plain_mean_of_scenario_means() {
        let means = vec![
            ("a".to_string(), 100.0),
            ("b".to_string(), 200.0),
            ("c".to_string(), 300.0),
        ];
        assert!((mean_of(&means) - 200.0).abs() < 1e-9);
        assert!((mean_of(&[]) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn portfolio_override_is_summarised_not_dumped() {
        let text = describe_overrides(
            "tighter",
            &[
                "agent.quote.min_quote_ticks=3".to_string(),
                "agent.learner.portfolio=[{kind=\"glft\"}]".to_string(),
            ],
        );
        assert!(text.contains("min_quote_ticks=3"));
        assert!(text.contains("see the .toml"));
    }

    #[test]
    fn svg_contains_every_labelled_point_and_the_floor() {
        let data = [
            ("broken", 404.9, -1460.5),
            ("default", 1153.5, -859.4),
            ("low_position", 1117.9, -684.8),
            ("single_glft", 354.9, -1199.5),
            ("tighter", 851.5, -965.0),
            ("toxicity_long", 1174.1, -710.9),
            ("wider", 1313.0, -604.8),
        ];
        let rows: Vec<Row> = data
            .iter()
            .map(|(name, avg, worst)| row(name, *avg, Some(*worst)))
            .collect();
        let svg = render_svg(&rows, -1_000.0, Some("wider"));
        for (name, _, _) in data {
            assert!(
                svg.contains(&format!(">{name}</text>")),
                "missing {name} label"
            );
        }
        assert!(svg.contains("floor = -1000"));
        assert!(svg.contains("</svg>"));
    }
}
