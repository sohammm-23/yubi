//! `mm bench`: held-out evaluation over every hand-written scenario and a
//! generated `reports/bench.md`.

use std::fmt::Write as _;
use std::fs;
use std::time::Instant;

use anyhow::{Context, Result};
use mm_lab::config::Config;

use crate::common::{
    HELDOUT_START, REPORT_DIR, environment_lines, evaluate, load_scenarios, report_path,
    stats_table,
};

/// Evaluate every hand-written scenario on held-out seeds and write the report.
pub fn run(cfg: &Config, seeds: u32) -> Result<()> {
    if seeds == 0 {
        anyhow::bail!("--seeds must be at least 1");
    }
    let scenarios = load_scenarios()?;
    let seed_list: Vec<u64> = (0..seeds)
        .map(|offset| HELDOUT_START.saturating_add(u64::from(offset)))
        .collect();

    let started = Instant::now();
    let stats = evaluate(cfg, &scenarios, &seed_list)?;
    let elapsed = started.elapsed();

    let total_runs = stats.iter().map(|s| s.runs).sum::<usize>();
    let total_steps = (total_runs as u64).saturating_mul(u64::from(cfg.market.steps));
    let seconds = elapsed.as_secs_f64();
    let steps_per_second = if seconds > 0.0 {
        total_steps as f64 / seconds
    } else {
        0.0
    };
    let timing = format!(
        "timing: {total_runs} runs, {seconds:.2} s wall, {steps_per_second:.0} simulated steps/s"
    );

    let table = stats_table(&stats);
    let mut markdown = String::new();
    writeln!(markdown, "# Bench report")?;
    writeln!(markdown)?;
    writeln!(
        markdown,
        "Held-out evaluation over all hand-written scenarios. Train seeds are \
         `0..=999`; held-out seeds start at `{HELDOUT_START}`. This run used \
         seeds `{}..={}`.",
        seed_list.first().copied().unwrap_or(0),
        seed_list.last().copied().unwrap_or(0),
    )?;
    writeln!(markdown)?;
    writeln!(markdown, "## Environment")?;
    writeln!(markdown)?;
    for line in environment_lines() {
        writeln!(markdown, "- {line}")?;
    }
    writeln!(markdown)?;
    writeln!(markdown, "## Held-out results")?;
    writeln!(markdown)?;
    writeln!(
        markdown,
        "Inventory residual is a residual: it is everything spread and adverse \
         selection do not explain."
    )?;
    writeln!(markdown)?;
    markdown.push_str(&table);
    writeln!(markdown)?;
    writeln!(markdown, "```")?;
    writeln!(markdown, "{timing}")?;
    writeln!(markdown, "```")?;

    fs::create_dir_all(REPORT_DIR).with_context(|| format!("creating {REPORT_DIR}/"))?;
    let path = report_path("bench.md");
    fs::write(&path, markdown).with_context(|| format!("writing {}", path.display()))?;

    println!("# Bench report");
    println!();
    println!(
        "held-out seeds {}..={} (train seeds are 0..=999)",
        seed_list.first().copied().unwrap_or(0),
        seed_list.last().copied().unwrap_or(0),
    );
    println!();
    print!("{table}");
    println!();
    for line in environment_lines() {
        println!("{line}");
    }
    println!("{timing}");
    println!();
    println!("wrote {}", path.display());
    Ok(())
}
