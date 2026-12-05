# Adversarially certified market maker

Name: <NAME>
Roll number: <ROLL NUMBER>
Repository: https://github.com/sohammm-23/yubi
Commit: <FROZEN SHA>

## 1. Problem definition

Quote both sides of a limit order book, earn the spread on uninformed flow, and bound losses when part of the flow is informed. Judges score the agent on unseen data and against live opposing agents, so the policy cannot be tuned to the public tape.

## 2. Solution approach

Three claims: (a) Risk limits hold under every message ordering: an explicit-state checker enumerates legal deliveries to depth 8 and runs the real agent on each. (b) Worst-case PnL is measured: a red-team search finds the parameters that lose most, and each finding becomes a permanent replay regression. (c) Hedge weights a portfolio of quoting policies by recent public-tape performance, adapting without retuning.

Rejected alternatives, from a pre-build prototype (not this repo's measurements): a conformal spread, because quote fills break exchangeability (losing-fill rate near 39% at every target); and a "go wide when losing" switch, which stopped fills and could not relearn (mixed PnL 411 to 58).

## 3. User interface

`make run` builds the image and runs `mm demo`; wall time <MAKE RUN TIME>.

| Command | Purpose |
| --- | --- |
| `make run` | build image, run demo |
| `mm sim --scenario toxic --seed 1` | one deterministic run |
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

`Approved(pub(crate) Command)` has a private field, so only the risk gate can construct one; a `compile_fail` doctest proves forging from another crate fails with E0603.

## 5. Invariants

The shipping-config interleaving checker explores 270,773 states to depth 8 with 0 violations; mutation testing confirms it catches 3 planted bugs (in-flight exposure, position instead of `worst_long`, wrong `TooLateToCancel` terminal state). Property tests prove the OMS never drops a fill, the gate only shrinks/drops commands, the book conserves cash and position with FIFO, and bid < ask. Two runs and a 4-thread pool agree; the ledger is rebuilt from trades. 202 tests are green.

## 6. Benchmarks

<FRONTIER TABLE>

Tuning moved robust mean PnL from -0.8 to +376 ticks on train seeds, then to about +1,200 after requote hysteresis and own-quote exclusion. On untouched train seeds 200-219 the verified result is +1,202 robust, worst scenario +296 (crowded); spread capture +1.6 to +2.5 ticks per fill, adverse selection ≈ 0.

`mm bench-agent` p99 is <P99 FINAL> (about 44 µs measured before Wave 5) against a 50 µs budget. The simulator runs about 100k steps/s with the agent. Environment: <ENV: machine, OS, rustc 1.98.0>.

## 7. Trade-offs and 10x limits

Average versus worst case: <FRONTIER CHOICE>.

Counterfactual expert fills ignore queue position and own impact (optimistic). `agent.learner.use_tape = false` falls back to scoring experts on our own fills when no public tape exists. The red team covers only adversaries the simulator can express. The manipulated scenario's high PnL is a property of the simulated manipulator, which pays the spread. The live adapter uses a reference JSON protocol; the real one is unknown and `wss://` is unsupported.

At 10x, red-team search cost grows with budget × seeds × simulation cost, so shard it as a job queue; the agent scales per symbol on its own core.

## 8. AI audit log

- Simulator cash sign: `apply_fill` paid us on seller hits; caught by hand-recomputing the fill log (+89,999 vs -29,987).
- A checker passed a planted bug because its limits made a breach unreachable; limits were retuned and three mutations verified.
- i64 price overflow: sigma/own-quote feedback pushed an ask to -1.68e18; fixed with clamps and an absolute price band.
- A 200/s message cap silently dropped almost every place (7 fills per run, 150 when raised).
- `rival_makers` defaulted to 2, making five scenarios implicitly crowded; set to 0.

Full log: `docs/ai-audit.md`.
