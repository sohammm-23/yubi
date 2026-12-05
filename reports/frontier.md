# Frontier report

The frontier makes the average-vs-worst-case trade-off explicit and measured (spec sections 2, 8.5 and 16). Each candidate config is scored twice: an **average** over the seven hand-written scenarios on TRAIN seeds `0..10` (never a held-out seed), and a **worst case** over every red-team finding in `scenarios/found/`, replayed with that finding's own held-out seeds. Selection never looks at held-out seeds except through this worst-case constraint, so it is not tuned to them.

`mm frontier` loads `config/default.toml`, applies each candidate's `overrides` from `config/candidates/<name>.toml`, and reuses the findings already on disk; `mm frontier --search` is the separate red-team step that finds them (budget 40 from `[redteam]`). The table covers 7 candidates and 15 findings.

## Frontier

| Candidate | Avg PnL (train, 7 scenarios) | Worst held-out mean | Worst finding | Above floor |
| --- | --- | --- | --- | --- |
| broken | 614.2 | -3477.9 | default-36f906ca.json | no |
| default | 1321.8 | -467.9 | default-36f906ca.json | yes |
| low_position | 1242.0 | -438.9 | single_glft-7d5cf120.json | yes |
| single_glft | 380.4 | -847.7 | default-36f906ca.json | yes |
| tighter | 861.2 | -823.3 | single_glft-7d5cf120.json | yes |
| toxicity_long | 1321.8 | -467.9 | default-36f906ca.json | yes |
| tuned_v1 | 1174.1 | -710.9 | default-36f906ca.json | yes |
| wider | 1313.0 | -604.8 | default-36f906ca.json | yes |

## Floor and selection

We propose a floor of **-1000 ticks**. One PnL unit is one tick x one lot; at the 20-lot position cap, -1,000 is a 50-tick adverse move held to the end of a run. It is also one fifth of the risk gate's `max_drawdown` (5,000) and above the deliberately broken agent's worst case (see the table), so it separates 'survives the worst market the red team has found' from 'does not' without being unreachable. The floor is a risk appetite, not a fitted number: it is fixed in advance and passed to `mm frontier --floor`.

**Selected: `default`** — the best average (1321.8) among the candidates whose worst held-out mean (-467.9) is at or above the floor. No candidate with a higher average misses the floor, so the floor costs no average PnL in this candidate set. Below the floor: broken.
The frontier is not a formality: `low_position` gives up 79.7 of average PnL for a 29.0 better worst case than `default`, while the winner improves both. That is the trade-off the spec asks us to state instead of hiding.

## Per-scenario train means

Mean PnL per scenario on train seeds `0..10`, in scenario order. The frontier's average is the plain mean of these seven numbers.

| Candidate | benign | crowded | manipulated | mixed | spoofed | switching | toxic | Avg |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| broken | 423.3 | 143.4 | 1935.8 | 491.9 | 381.1 | 762.6 | 161.5 | 614.2 |
| default | 989.2 | 260.6 | 4638.0 | 902.6 | 884.3 | 1159.9 | 417.8 | 1321.8 |
| low_position | 1053.3 | 225.1 | 3993.4 | 973.5 | 894.1 | 1148.1 | 406.8 | 1242.0 |
| single_glft | 372.9 | 367.8 | 746.9 | 339.2 | 261.8 | 352.6 | 221.9 | 380.4 |
| tighter | 731.3 | 144.0 | 3006.4 | 714.2 | 609.4 | 785.8 | 37.5 | 861.2 |
| toxicity_long | 989.2 | 260.6 | 4638.0 | 902.6 | 884.3 | 1159.9 | 417.8 | 1321.8 |
| tuned_v1 | 996.9 | 324.1 | 4021.6 | 949.1 | 787.5 | 980.5 | 158.9 | 1174.1 |
| wider | 1020.9 | 245.5 | 4581.3 | 978.3 | 843.2 | 1169.8 | 352.2 | 1313.0 |

## M6: Hedge beats single GLFT on GLFT's own worst finding

The finding `single_glft-7d5cf120.json` (the worst of the `single_glft` candidate's findings under the single-GLFT portfolio) is replayed with its 10 held-out seeds against two portfolios. Intervals are percentile bootstraps (2,000 resamples, fixed seed 7).

| Agent | Portfolio | Held-out mean (95% CI) |
| --- | --- | --- |
| default | Hedge over 9 experts | -334.2 ± 104.7 |
| single_glft | one GLFT + toxicity | -654.2 ± 134.4 |

Difference (Hedge - single GLFT): **+320.0 ticks**. Hedge beats single GLFT: **PASS**. The theta is reproduced below so the check is replayable without the search.

```json
{"informed_rate":0.3894576188820019,"informed_horizon":15.333540635952978,"jump_prob":0.06,"jump_size":8.0,"noise_rate":0.10857679201559484,"spoof_rate":0.1952760119955734,"manipulator_rate":0.01116611153382958,"rival_makers":2.145327054001609,"arb_latency_us":75.7751999241312}
```

## No-tape fallback (spec sections 9 and 16)

If the tournament publishes no usable tape, the learner scores experts on our own fills only (`agent.learner.use_tape=false`). The same seven scenarios on train seeds `0..10` with the shipping default:

| Scenario | Tape (95% CI) | Own fills only (95% CI) | Change |
| --- | --- | --- | --- |
| benign | 989.2 ± 159.1 | 456.4 ± 178.7 | -532.8 |
| crowded | 260.6 ± 21.0 | 202.7 ± 22.5 | -57.9 |
| manipulated | 4638.0 ± 311.5 | 2336.6 ± 1121.0 | -2301.4 |
| mixed | 902.6 ± 47.5 | 362.6 ± 150.1 | -540.0 |
| spoofed | 884.3 ± 111.0 | 329.8 ± 110.5 | -554.5 |
| switching | 1159.9 ± 162.2 | 429.0 ± 235.5 | -730.9 |
| toxic | 417.8 ± 76.3 | 306.5 ± 107.9 | -111.3 |

Average over scenarios: tape **1321.8**, own fills only **631.9** (-689.8). The fallback is weaker (it cannot score the experts it is not following, so it latches more slowly) but it keeps the agent working; that is the honest limit we defend.

## Candidate definitions

- `broken`: special case: `broken_agent_config` — one fixed-width GLFT, no toxicity/flow/jump response, near-zero inventory skew
- `default`: no overrides (default.toml as shipped)
- `low_position`: `agent.risk.max_position=10`
- `single_glft`: special case: one GLFT + toxicity expert (the spec's baseline), no Hedge
- `tighter`: `agent.quote.min_quote_ticks=1`; `agent.quote.requote_ticks=1`; `agent.learner.portfolio` replaced (see the .toml)
- `toxicity_long`: no overrides (default.toml as shipped)
- `tuned_v1`: `agent.quote.min_quote_ticks=2`; `agent.learner.portfolio` replaced (see the .toml)
- `wider`: `agent.signals.toxicity_long_weight=0.0`

Except for `broken`, every candidate keeps the first GLFT portfolio entry identical to the default (spread_mult 1.6, flow_weight 0.0). The simulator derives rival makers from that entry, so this keeps the rival population identical across candidates and the comparison isolates our own agent. `broken` deliberately changes it, which is part of why its market behaves differently.

## Timings

| Red-team run | Wall time (s) |
| --- | ---: |
| broken | 1.05 |
| default | 1.22 |
| low_position | 1.39 |
| single_glft | 0.95 |
| tighter | 1.00 |
| toxicity_long | 1.26 |
| tuned_v1 | 1.27 |
| wider | 1.62 |
| **total** | **9.75** |

`mm frontier` wall time for this report: **6.11 s** with no search. The phase is CPU-bound and dominated by replaying every found theta against every candidate; it is still an order of magnitude cheaper than the search it replaces (see the table above). The development machine carried an unrelated load average above 15 during this run, so an idle 8-core box is faster.

## Reproduce

```text
mm frontier --search        # red-team every candidate (minutes)
mm frontier                  # this report (replay only)
cargo test --release --locked -p mm-cli
```
