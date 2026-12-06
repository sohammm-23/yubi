# Submission Header: Problem 3 – Adversarial Market-Making Agent  
**Candidate Name:** Soham Rawat  
**Institution & Roll Identifier:** Vellore Institute of Technology, Chennai | 23BCE1874  
**GitHub Repository Link:** https://github.com/sohammm-23/yubi-challenge-soham  
**Target Commit Hash:** 1f753ff0afb8770c463a99527a5ee4b5114d8701 (code freeze; next commit records it)  
**Interactive report:** https://sohammm-23.github.io/yubi-challenge-soham/

## 1. Problem Definition

A market maker quotes a bid and an ask, earning the spread from uninformed traders and losing to informed traders, jumps and faster agents. The goal: profitable quoting inside hard risk limits, on unseen markets and against live agents.

## 2. Solution Approach with usecase

1. `make run` builds the container and runs `mm demo`: invariant checks, a held-out tournament, a red-team search and a replay.
2. Every exchange event flows through one pipeline ending in a risk gate; only approved orders reach the exchange.
3. A Hedge learner weights nine quoting experts by counterfactual performance on the public tape.
4. A red-team search finds the worst market; every finding is replayed in CI against a −1000 floor.
5. `mm live` trades through a swappable protocol codec.

Trade-offs: ship the best average above the floor (measured frontier); accept optimistic counterfactual fills to keep the learner adaptive. Rejected: a conformal spread (fills depend on the quote, breaking exchangeability) and a "widen when losing" switch (it stops getting fills, so never relearns).

## 3. User Interface Design

`make run` (147 s cold, 100 s of it pulling the base image; 32 s cached) prints a plain-English PASS/FAIL report. `mm report` builds the interactive page: a race against a fixed-quote agent, what-if sliders, an animated order book and learner weights.

## 4. System Architecture & Technical Approach

Crates: `mm-core` (pure agent) ← `mm-sim` ← `mm-lab` ← `mm-cli`; async `mm-venue` behind a feature flag. Quoting follows Guéant–Lehalle–Fernandez-Tapia (fill intensity A·e^(−kδ), inventory q):

```
c = ln(1 + g/k)/g;  ω = sqrt(gσ²/(2Ak) · (1 + g/k)^(k/g + 1))
bid = fair − m(c + (2q+1)ω/2 + toxicity);  ask mirrored
w_i ∝ exp(−η(L_i − min L));  L_i ← λL_i − r_i/scale
```

Integer ticks for prices and cash; a `BTreeMap<Px, VecDeque>` book for price-time priority; a (time, sequence) min-heap and per-participant ChaCha8 streams make runs byte-reproducible. Terminal orders retire to a capped map, so events cost O(open orders). Only the risk gate can build `Approved(pub(crate) Command)`.

## 5. Invariants, Concurrency & Edge Conditions

Guaranteed: worst-case position (counting in-flight orders) within limit; legal order states after every message; duplicates change nothing; no dropped fills; bid < ask; conserved cash and position.

An explicit-state checker runs the real agent over every legal ordering (fill before ack, cancel racing a fill, TooLateToCancel, duplicates) to depth 8: 419,765 states, 0 violations; it catches 3 planted bugs. Adversaries: informed flow, latency arbitrage, sweeps, spoofing, flow manipulation, jumps, rival makers. The core is single-threaded per symbol; rayon parallelizes runs with ordered reduction. 217 tests.

## 6. Empirical Benchmarks & Performance Metrics

Held-out seeds 10000–10049, mean PnL ± 95% CI per 3,000-step run:

| Scenario | Ours | Fixed quotes | Sharpe |
| --- | --- | --- | --- |
| benign | 1017 ± 55 | 683 | 5.1 |
| mixed | 917 ± 67 | 651 | 3.9 |
| toxic | 421 ± 62 | 80 | 1.9 |
| crowded | 212 ± 16 | 220 | 3.7 |

Worst held-out mean over 15 red-team markets: ours −468, pre-frontier −711, single GLFT −848, fixed quotes −3478. Hedge beats single GLFT on its worst market (−334 vs −654). `on_event` p99 0.8–1.5 µs; 1.58M steps/s.

Environment: Apple M2, 8 cores, macOS 26.2, rustc 1.98.0. Assumptions: 1 ms steps, 500 µs latency, 0.5 tick/step volatility, 1-tick taker fee; tuning seeds 0–999.

## 7. Trade-Off Analysis & Scalability Limits

- Average vs worst case: `low_position` trades 80 average for a 29 better worst case; wide quotes lose fills in crowded markets.
- Determinism over speed: integer ticks, ordered maps and sequential reductions make every result replayable.
- Without a public tape, experts score on own fills: average 1322 falls to 632.
- The red team covers only simulated adversaries; the live protocol is unknown.

At 10×, red-team search (budget × seeds × simulation) is the bottleneck: shard it as a job queue. The agent scales one core per symbol.

## 8. AI Assistance Audit Log

Tools: Claude Opus 5.5 (orchestrator: planning, review) and DeepSeek V4.1 Flash workers (most code), via OpenCode. Every report was verified by rebuilding, retesting and reading diffs.

- Cash sign bug: sellers hitting our bid paid us; caught by recomputing a fill log by hand.
- The checker passed a planted bug (breach unreachable); retuned and mutation-verified.
- i64 price overflow from σ/own-quote feedback; fixed at the root.
- The OMS rescanned every past order per event; profiling found it (demo 104 s → 6 s).

Full log: `docs/ai-audit.md`.
