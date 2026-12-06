# Adversarially certified market maker

Name: <NAME>
Roll number: <ROLL NUMBER>
Repository: https://github.com/sohammm-23/yubi
Interactive report: https://sohammm-23.github.io/yubi/
Commit: <FROZEN SHA>

## 1. Problem definition

Quote both sides of a limit order book, earn the spread on uninformed flow, and bound losses against informed flow, on unseen data and against live agents.

## 2. Solution approach

Three claims: (a) Risk limits hold under every message ordering: an explicit-state checker enumerates legal deliveries to depth 8 and runs the real agent on each. (b) Worst-case PnL is measured: a red-team search finds the parameters that lose most, and each finding becomes a permanent replay regression. (c) Hedge weights a portfolio of quoting policies by recent public-tape performance, adapting without retuning.

Rejected after a pre-build prototype: a conformal spread (fills depend on the quote, so exchangeability fails) and a "go wide when losing" switch (it stops getting fills, so it never relearns).

## 3. User interface

`make run` builds the image and runs `mm demo`: 147 s fully cold on an M2 (100 s of it downloading the base image), about 32 s with the base image cached. 

| Command | Purpose |
| --- | --- |
| `make run` | build image, run demo |
| `mm bench --seeds 50` | held-out report |
| `mm redteam` / `mm replay` | find / regress worst case |
| `mm live --url <url>` | live adapter (`--features live`) |

## 4. Architecture

Crates: `mm-core` ← `mm-sim` ← `mm-lab` ← `mm-cli`; `mm-venue` behind the `live` feature. `mm-core` has no I/O, clock, threads, or RNG.

Pipeline: event → OMS → signals → Hedge → `to_tick` → `reconcile` → risk gate → `Approved`.

```
c = (1/g) ln(1 + g/k);  omega = sqrt((g sigma^2 / (2Ak)) (1 + g/k)^(k/g + 1))
bid = fair - spread_mult (c + ((2q+1)/2) omega + toxicity adverse_bid)
loss_i = forget loss_i - r_i/scale;  w_i = exp(-eta (loss_i - min_j loss_j)) / Z
```

`Approved(pub(crate) Command)` can only be built by the risk gate; a `compile_fail` doctest proves it.

## 5. Invariants

The interleaving checker runs the shipping quote logic over 419,765 states to depth 8: 0 violations. Mutation testing confirms it catches 3 planted bugs (in-flight exposure, position instead of `worst_long`, wrong `TooLateToCancel` state). Property tests: the OMS never drops a fill, the gate only shrinks or drops, the book conserves cash and position with FIFO, bid < ask. Runs are deterministic across thread counts. 217 tests pass in 36 s.

## 6. Benchmarks

Held-out seeds 10000-10049, 50 runs each, mean PnL ± 95% CI (ticks x lots):

| Scenario | PnL | Worst run |
| --- | --- | --- |
| benign | 1017 ± 55 | 576 |
| mixed | 917 ± 67 | 345 |
| toxic | 421 ± 62 | -135 |
| crowded | 212 ± 16 | 4 |

Frontier (average on train seeds; worst held-out mean over 15 red-team findings):

| Config | Average | Worst |
| --- | --- | --- |
| shipping | 1322 | -468 |
| before frontier | 1174 | -711 |
| single GLFT | 380 | -848 |
| fixed quotes | 614 | -3478 |

Spread capture is +1.6 to 2.5 ticks per fill; adverse selection is near zero except in toxic. On single GLFT's own worst market, Hedge scores -334 vs -654. `on_event` p99 is 0.8-1.5 µs (budget 50 µs). Apple M2, 8 cores, macOS 26.2, rustc 1.98.0.

## 7. Trade-offs and 10x limits

The shipping config is the best average above a -1000 floor; `low_position` trades 80 average for a 29 better worst case, and wider quotes cost PnL in `crowded`. Counterfactual fills ignore queue position; without a public tape the average falls from 1322 to 632. The red team covers only expressible adversaries. `manipulated` earns most because the simulated manipulator pays the spread. The live protocol is unknown and `wss://` is unsupported.

At 10x, red-team cost grows with budget x seeds x simulation, so shard it as a job queue; the agent scales per symbol on its own core.

## 8. AI audit log

- Simulator cash sign: `apply_fill` paid us on seller hits; caught by hand-recomputing the fill log (+89,999 vs -29,987).
- A checker passed a planted bug because its limits made a breach unreachable; limits were retuned and three mutations verified.
- i64 price overflow: sigma/own-quote feedback pushed an ask to -1.68e18; fixed with clamps and an absolute price band.
- A 200/s message cap silently dropped almost every place (7 fills per run, 150 when raised).
- The OMS scanned every order ever placed on each event; profiling a slow demo found it (104 s to 6 s).

Full log: `docs/ai-audit.md`.
