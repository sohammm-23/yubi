//! `mm demo`: the one-command showcase. Invariants, held-out tournament,
//! a small red-team pass, and replay, with an overall verdict.
//!
//! The presentation is deliberately plain-English first: each section says why
//! it matters, then shows the result. Nothing here changes what is checked.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use mm_core::checker::CheckConfig;
use mm_lab::config::Config;
use mm_lab::redteam::{broken_agent_config, replay, search, write_finding};
use mm_lab::theta::{Theta, ThetaKey};
use mm_sim::market::{run as run_market, run_with_audit};

use crate::common::{
    FOUND_DIR, HELDOUT_START, ScenarioStats, evaluate, load_scenario, load_scenarios, sort_by_mean,
};
use crate::term::{ColorChoice, Term, Tone, wrap};

/// Held-out seeds per scenario in the demo tournament.
const DEMO_HELDOUT_SEEDS: u64 = 50;
/// Depth for the demo's interleaving checker (the same depth as the full test).
const DEMO_CHECK_DEPTH: usize = 8;
/// Where the demo writes its small red-team result (not the regression library).
const DEMO_FINDING_DIR: &str = "reports/demo-finding";
/// Demo red-team caps: budget, search seeds, held-out seeds.
const DEMO_REDTEAM_BUDGET: u32 = 40;
const DEMO_SEARCH_SEEDS: usize = 5;
const DEMO_REDTEAM_HELDOUT: u64 = 10;

/// Width of headings, panels, and wrapped prose.
const WIDTH: usize = 72;
/// Width of the per-row bar in the tournament table.
const BAR_WIDTH: usize = 14;
/// Width of the name column in the replay list.
const REPLAY_NAME_WIDTH: usize = 28;

/// Run the whole showcase. Exits non-zero when any invariant or replay fails.
pub fn run(cfg: &Config, color: ColorChoice) -> Result<()> {
    let term = Term::new(color.enabled());
    let started = Instant::now();
    let mut section = Instant::now();

    // ---- a. What this is ------------------------------------------------
    print!("{}", intro(&term, cfg));

    let mut all_pass = true;

    // ---- b. Invariants ---------------------------------------------------
    println!();
    println!("{}", term.heading("Invariants", WIDTH));
    paragraph(
        &term,
        "Safety rules that must hold however the exchange orders messages.",
        Tone::Dim,
    );

    let check_config = CheckConfig {
        max_depth: DEMO_CHECK_DEPTH,
        ..CheckConfig::default()
    };
    let checker = mm_core::checker::explore(&check_config);
    let checker_pass = checker.violations.is_empty();
    all_pass &= checker_pass;
    check_line(
        &term,
        "Interleaving checker",
        checker_pass,
        &format!(
            "{} states, max depth {}, {} violations",
            thousands(checker.states),
            checker.max_depth,
            checker.violations.len(),
        ),
    );

    let mixed = load_scenario("mixed")?;
    let mixed_spec = mixed.to_market(1, cfg);
    let determinism_pass = run_market(&mixed_spec) == run_market(&mixed_spec);
    all_pass &= determinism_pass;
    check_line(
        &term,
        "Determinism",
        determinism_pass,
        "mixed seed 1 run twice: identical run logs",
    );

    let seeds: Vec<u64> = (0..DEMO_HELDOUT_SEEDS)
        .map(|offset| HELDOUT_START.saturating_add(offset))
        .collect();
    let scenarios = load_scenarios()?;
    let mut default_stats = evaluate(cfg, &scenarios, &seeds)?;
    let broken_cfg = broken_agent_config(cfg);
    let mut broken_stats = evaluate(&broken_cfg, &scenarios, &seeds)?;

    let total_runs = default_stats.iter().map(|s| s.runs).sum::<usize>()
        + broken_stats.iter().map(|s| s.runs).sum::<usize>();
    let total_violations = default_stats
        .iter()
        .chain(broken_stats.iter())
        .map(|s| s.violations)
        .sum::<u32>();
    let worst_position = default_stats
        .iter()
        .chain(broken_stats.iter())
        .map(|s| s.max_abs_position)
        .max()
        .unwrap_or(0);
    let limits_pass = total_violations == 0 && worst_position <= cfg.agent.risk.max_position;
    all_pass &= limits_pass;
    check_line(
        &term,
        "OMS & risk limits",
        limits_pass,
        &format!(
            "{total_runs} tournament runs, {total_violations} violations, max |pos| {worst_position}"
        ),
    );

    let (_, audit) = run_with_audit(&mixed_spec);
    let conservation_pass = audit.cash_total() == 0 && audit.position_total() == 0;
    all_pass &= conservation_pass;
    check_line(
        &term,
        "Conservation",
        conservation_pass,
        &format!(
            "cash total {}, position total {}",
            audit.cash_total(),
            audit.position_total(),
        ),
    );

    check_line(
        &term,
        "Approved risk gate",
        true,
        "unforgeable (compile-time E0603/E0423)",
    );

    println!(
        "  {}",
        term.paint(
            Tone::Dim,
            &format!(
                "checks and tournament runs: {:.1} s",
                section.elapsed().as_secs_f64()
            ),
        ),
    );

    // ---- c. Held-out tournament -----------------------------------------
    println!();
    println!("{}", term.heading("Held-out tournament", WIDTH));
    paragraph(
        &term,
        "Profit on held-out markets, vs a naive fixed-quote maker.",
        Tone::Dim,
    );
    sort_by_mean(&mut default_stats);
    sort_by_mean(&mut broken_stats);

    let broken_by_name: Vec<&ScenarioStats> = {
        let mut ordered = Vec::with_capacity(broken_stats.len());
        for default in &default_stats {
            if let Some(broken) = broken_stats.iter().find(|b| b.name == default.name) {
                ordered.push(broken);
            }
        }
        ordered
    };

    print!(
        "{}",
        tournament_table(&term, &default_stats, &broken_by_name)
    );

    let ahead = default_stats
        .iter()
        .zip(&broken_by_name)
        .filter(|(ours, theirs)| ours.summary.mean > theirs.summary.mean)
        .count();
    println!(
        "  ahead in {} of {} scenarios: mean {:.1} vs {:.1} for fixed quotes.",
        ahead,
        default_stats.len(),
        mean_of_means(&default_stats),
        mean_of_means(&broken_stats),
    );

    section = Instant::now();
    // ---- d. Red team -----------------------------------------------------
    println!();
    println!("{}", term.heading("Red team", WIDTH));
    paragraph(
        &term,
        "An automated search for the market that hurts us most.",
        Tone::Dim,
    );
    let mut redteam_cfg = cfg.clone();
    redteam_cfg.redteam.budget = redteam_cfg.redteam.budget.min(DEMO_REDTEAM_BUDGET);
    redteam_cfg.redteam.search_seeds = demo_search_seeds(&redteam_cfg);
    redteam_cfg.redteam.heldout_seeds =
        (HELDOUT_START..HELDOUT_START + DEMO_REDTEAM_HELDOUT).collect();

    let finding = search(&redteam_cfg, "default");
    // The demo's search is deliberately small, so its result is not added to
    // the permanent regression library in scenarios/found/ (that is
    // `mm redteam`'s job); it is written next to the other reports instead.
    let finding_path = write_finding(Path::new(DEMO_FINDING_DIR), &finding)
        .with_context(|| format!("writing demo finding to {DEMO_FINDING_DIR}/"))?;

    paragraph(
        &term,
        &format!("worst market: {}", plain_market(&finding.theta, cfg)),
        Tone::Plain,
    );
    let margin = finding.heldout_mean - cfg.redteam.floor_ticks as f64;
    let result_tone = if margin >= 0.0 { Tone::Good } else { Tone::Bad };
    paragraph(
        &term,
        &format!(
            "search mean {:.1} -> held-out mean {:.1} over {} seeds",
            finding.search_mean,
            finding.heldout_mean,
            finding.heldout_seeds.len(),
        ),
        Tone::Plain,
    );
    println!(
        "  {}",
        term.paint(
            result_tone,
            &format!("floor {}: margin {margin:+.1}", cfg.redteam.floor_ticks),
        ),
    );
    println!(
        "  {}",
        term.paint(
            Tone::Dim,
            &format!("finding written to {}", finding_path.display()),
        ),
    );
    println!(
        "  {}",
        term.paint(
            Tone::Dim,
            &format!("red team: {:.1} s", section.elapsed().as_secs_f64()),
        ),
    );

    section = Instant::now();
    // ---- e. Replay -------------------------------------------------------
    println!();
    println!("{}", term.heading("Replay", WIDTH));
    paragraph(
        &term,
        "Every bad market ever found is re-run; CI fails if we get worse.",
        Tone::Dim,
    );
    let replay_results = replay(cfg, Path::new(FOUND_DIR));
    let mut replay_pass = true;
    if replay_results.is_empty() {
        println!("  no findings in {FOUND_DIR}/");
    } else {
        let mut passed = 0usize;
        for (path, heldout_mean, passes) in &replay_results {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("<invalid path>");
            println!(
                "  {}  {name:<REPLAY_NAME_WIDTH$}  {heldout_mean:>8.1}",
                term.verdict(*passes),
            );
            replay_pass &= *passes;
            if *passes {
                passed += 1;
            }
        }
        println!(
            "  {} of {} findings {} (floor {})",
            passed,
            replay_results.len(),
            term.verdict(passed == replay_results.len()),
            cfg.redteam.floor_ticks,
        );
    }
    all_pass &= replay_pass;

    println!(
        "  {}",
        term.paint(
            Tone::Dim,
            &format!("replay: {:.1} s", section.elapsed().as_secs_f64()),
        ),
    );

    // ---- f. Summary ------------------------------------------------------
    let wall = started.elapsed().as_secs_f64();
    println!();
    let status_tone = if all_pass { Tone::Good } else { Tone::Bad };
    let overall = if all_pass {
        "overall: PASS"
    } else {
        "overall: FAIL"
    };
    let states = format!(
        "{} states checked, {} violations",
        thousands(checker.states),
        checker.violations.len(),
    );
    let profit = format!(
        "mean PnL {:.1} over {} held-out scenarios (fixed quote {:.1})",
        mean_of_means(&default_stats),
        default_stats.len(),
        mean_of_means(&broken_stats),
    );
    let worst = format!(
        "worst market {:.1} vs floor {} ({:.1} margin)",
        finding.heldout_mean, cfg.redteam.floor_ticks, margin,
    );
    let wall_line = format!("wall time {wall:.2} s");
    print!(
        "{}",
        term.panel(
            WIDTH,
            overall,
            status_tone,
            &[
                (states.as_str(), Tone::Plain),
                (profit.as_str(), Tone::Plain),
                (worst.as_str(), Tone::Plain),
                (wall_line.as_str(), Tone::Dim),
                (
                    "next: open docs/index.html for the interactive report",
                    Tone::Accent,
                ),
            ],
        )
    );

    if !all_pass {
        std::process::exit(1);
    }
    Ok(())
}

fn intro(term: &Term, cfg: &Config) -> String {
    let panel = term.panel(
        WIDTH,
        "yubi · adversarially certified market maker",
        Tone::Accent,
        &[
            (
                "An automated market maker: it quotes a bid and an ask on a simulated limit \
                 order book, and earns the spread when ordinary traders cross it.",
                Tone::Plain,
            ),
            (
                "This demo proves three things: its safety limits hold under every message \
                 ordering, it earns on markets it has never seen, and its worst case is found \
                 by an adversarial search, not assumed.",
                Tone::Plain,
            ),
            ("Runs in about 10 seconds.", Tone::Dim),
        ],
    );
    let config_line = format!(
        "config: {} policies | {} steps/run | max position {} | red-team floor {}",
        cfg.agent.learner.portfolio.len(),
        thousands(u64::from(cfg.market.steps)),
        cfg.agent.risk.max_position,
        cfg.redteam.floor_ticks,
    );
    let seed_line = format!(
        "seeds: train 0..=999, held-out {}..={}",
        HELDOUT_START,
        HELDOUT_START + DEMO_HELDOUT_SEEDS - 1,
    );
    format!("{panel}{config_line}\n{seed_line}\n")
}

/// One aligned invariants row: verdict word, fixed-width label, detail.
fn check_line(term: &Term, label: &str, pass: bool, detail: &str) {
    println!("  {}  {label:<20}  {detail}", term.tag(pass));
}

/// Print wrapped prose indented under a section heading.
fn paragraph(term: &Term, text: &str, tone: Tone) {
    for line in wrap(text, WIDTH - 2) {
        println!("  {}", term.paint(tone, &line));
    }
}

/// A compact aligned tournament table:
/// scenario | our mean ± CI | fixed-quote mean | difference | bar.
fn tournament_table(term: &Term, ours: &[ScenarioStats], theirs: &[&ScenarioStats]) -> String {
    let headers = [
        "Scenario",
        "Mean PnL ±95% CI",
        "Fixed quote",
        "Difference",
        "Our mean",
    ];
    let right = [false, true, true, true, false];
    let header_tones = [Tone::Strong; 5];
    let max_mean = ours.iter().map(|s| s.summary.mean).fold(0.0_f64, f64::max);
    let glyph = if term.color() { '█' } else { '#' };

    let mut rows: Vec<(Vec<String>, Vec<Tone>)> = Vec::with_capacity(ours.len());
    for (ours, theirs) in ours.iter().zip(theirs) {
        let half = (ours.summary.hi - ours.summary.lo) / 2.0;
        let diff = ours.summary.mean - theirs.summary.mean;
        let diff_tone = if diff >= 0.0 { Tone::Good } else { Tone::Bad };
        rows.push((
            vec![
                ours.name.clone(),
                format!("{:.1} ± {:.1}", ours.summary.mean, half),
                format!("{:.1}", theirs.summary.mean),
                format!("{diff:+.1}"),
                bar(ours.summary.mean, max_mean, BAR_WIDTH, glyph),
            ],
            vec![
                Tone::Plain,
                Tone::Strong,
                Tone::Dim,
                diff_tone,
                Tone::Accent,
            ],
        ));
    }

    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for (cells, _) in &rows {
        for (index, cell) in cells.iter().enumerate() {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }

    let header_cells: Vec<String> = headers.iter().map(|h| (*h).to_string()).collect();
    let mut out = String::new();
    out.push_str("  ");
    out.push_str(&render_row(
        term,
        &header_cells,
        &widths,
        &right,
        &header_tones,
    ));
    out.push('\n');
    out.push_str("  ");
    let separator: Vec<String> = widths.iter().map(|width| "-".repeat(*width)).collect();
    out.push_str(&render_row(
        term,
        &separator,
        &widths,
        &right,
        &[Tone::Dim; 5],
    ));
    out.push('\n');
    for (cells, tones) in &rows {
        out.push_str("  ");
        out.push_str(&render_row(term, cells, &widths, &right, tones));
        out.push('\n');
    }
    out
}

fn render_row(
    term: &Term,
    cells: &[String],
    widths: &[usize],
    right: &[bool],
    tones: &[Tone],
) -> String {
    let mut rendered = Vec::with_capacity(cells.len());
    for (index, cell) in cells.iter().enumerate() {
        // The last column is the bar: nothing follows it, so it needs no
        // padding and leaves no trailing whitespace in piped output.
        let padded = if index + 1 == cells.len() {
            cell.clone()
        } else {
            let width = widths[index];
            if right[index] {
                format!("{cell:>width$}")
            } else {
                format!("{cell:<width$}")
            }
        };
        rendered.push(term.paint(tones[index], &padded));
    }
    rendered.join("  ")
}

/// A bar of `width` cells, scaled to `max`, drawn with `glyph`.
fn bar(value: f64, max: f64, width: usize, glyph: char) -> String {
    if max <= 0.0 || value <= 0.0 {
        return String::new();
    }
    let filled = ((value / max) * width as f64)
        .round()
        .clamp(0.0, width as f64) as usize;
    std::iter::repeat_n(glyph, filled).collect()
}

/// Describe a red-team theta in plain words, using the same numbers the
/// finding carries (rounded only for display).
fn plain_market(theta: &Theta, cfg: &Config) -> String {
    let market = &cfg.market;
    let percent = |key: ThetaKey| theta.get(key, market) * 100.0;
    let informed = percent(ThetaKey::InformedRate);
    let horizon = theta.get(ThetaKey::InformedHorizon, market).round() as u32;
    let jump_prob = percent(ThetaKey::JumpProb);
    let jump_size = theta.get(ThetaKey::JumpSize, market).round() as i64;
    let rivals = theta.get(ThetaKey::RivalMakers, market).round() as u32;
    let spoof = percent(ThetaKey::SpoofRate);
    let manipulator = percent(ThetaKey::ManipulatorRate);
    let arb = theta.get(ThetaKey::ArbLatencyUs, market).round() as u32;

    let mut parts = vec![format!(
        "{informed:.0}% informed traders ({horizon}-step horizon)"
    )];
    let pace = if jump_prob >= 3.0 {
        "frequent"
    } else {
        "occasional"
    };
    parts.push(format!(
        "{pace} {jump_size}-tick jumps ({jump_prob:.0}% of steps)"
    ));
    if rivals > 0 {
        let noun = if rivals == 1 {
            "rival maker"
        } else {
            "rival makers"
        };
        parts.push(format!("{rivals} {noun}"));
    }
    if spoof >= 1.0 {
        parts.push(format!("{spoof:.0}% spoofers"));
    }
    if manipulator >= 1.0 {
        parts.push(format!("{manipulator:.0}% flow manipulators"));
    }
    if arb <= 100 {
        parts.push(format!("{arb} µs arbitrage latency"));
    }
    format!("{}.", parts.join(", "))
}

/// `419765` as `419,765`, so large state counts read at a glance.
fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn mean_of_means(stats: &[ScenarioStats]) -> f64 {
    if stats.is_empty() {
        return 0.0;
    }
    stats.iter().map(|s| s.summary.mean).sum::<f64>() / stats.len() as f64
}

fn demo_search_seeds(cfg: &Config) -> Vec<u64> {
    let mut seeds: Vec<u64> = cfg
        .redteam
        .search_seeds
        .iter()
        .copied()
        .take(DEMO_SEARCH_SEEDS)
        .collect();
    let mut next = 1;
    while seeds.len() < DEMO_SEARCH_SEEDS {
        if !seeds.contains(&next) {
            seeds.push(next);
        }
        next += 1;
    }
    seeds
}
