# Bench report

Held-out evaluation over all hand-written scenarios. Train seeds are `0..=999`; held-out seeds start at `10000`. This run used seeds `10000..=10049`.

## Environment

- OS: macos aarch64
- ARCH: aarch64
- CPUs: 8
- rustc: rustc 1.98.0 (88d9e12ae 2026-08-18)

## Held-out results

Inventory residual is a residual: it is everything spread and adverse selection do not explain.

| Scenario | Mean PnL (95% CI) | Sharpe | Worst run | Mean max DD | Mean fills | Spread | Adverse | Fees | Inventory residual | Runs |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| benign | 1016.7 ± 54.8 [960.1, 1069.7] | 5.10 | 576 (seed 10048) | 119.3 | 395.0 | 1028.34 | -4.63 | 0.00 | -6.98 | 50 |
| crowded | 211.5 ± 16.2 [194.4, 226.7] | 3.66 | 4 (seed 10044) | 31.9 | 109.4 | 229.88 | -4.58 | 0.00 | -13.82 | 50 |
| manipulated | 4893.2 ± 139.2 [4752.5, 5030.8] | 9.76 | 3735 (seed 10026) | 171.7 | 1553.6 | 4920.74 | -8.68 | 0.00 | -18.90 | 50 |
| mixed | 916.9 ± 66.8 [849.4, 982.9] | 3.86 | 345 (seed 10017) | 142.2 | 369.6 | 942.54 | -11.54 | 0.00 | -14.12 | 50 |
| spoofed | 829.9 ± 62.5 [767.2, 892.2] | 3.70 | 312 (seed 10008) | 148.6 | 353.2 | 869.67 | -8.21 | 0.00 | -31.55 | 50 |
| switching | 943.3 ± 60.6 [884.8, 1005.9] | 4.16 | 467 (seed 10009) | 118.4 | 376.4 | 968.73 | -7.88 | 0.00 | -17.59 | 50 |
| toxic | 421.4 ± 62.0 [356.3, 480.4] | 1.86 | -135 (seed 10017) | 226.2 | 307.5 | 710.09 | -58.09 | 0.00 | -230.58 | 50 |

```
timing: 350 runs, 0.71 s wall, 1487428 simulated steps/s
```

## Frontier

Average PnL across the seven hand-written scenarios on train seeds versus the worst held-out mean over every finding in `scenarios/found/`. Floor: `-1000` ticks. Full method, M6 and no-tape-fallback evidence: `reports/frontier.md`; scatter: `reports/frontier.svg`.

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

**Selected:** `default` — best average among candidates at or above the floor (avg 1321.8, worst held-out -467.9).
