# Build progress

Orchestrator: Claude Opus 5.5. Workers: DeepSeek V4.1 Flash (`worker` agent), one task each.
Every worker report is checked by the orchestrator (build, tests, clippy, diff read against `docs/SPEC.md`) before it is marked done.
Freeze: **Sun 6 Dec 14:00 IST**. Hard deadline 17:00 IST.

Status key: ⏳ queued · 🔄 running · 🔍 in review · ↩️ sent back · ✅ accepted · ✂️ cut

## Timeline

| Wave | Window (IST) | Gate |
|---|---|---|
| 0. Foundation (M0) | Sat 18:00–19:30 | workspace builds, pins resolve, Docker build timed |
| 1 | 19:30–23:30 | book, OMS+risk, signals+GLFT, config/theta/scenarios |
| 2 | 23:30–03:30 | event loop+adversaries, interleaving checker, agent+learner, reports |
| 3 | 03:30–07:30 | harness+determinism, red team+replay, CLI demo/bench |
| 4 | 07:30–11:00 | tuning + frontier, fresh-clone `make run` < 3 min, venue codec |
| 5 | 11:00–14:00 | README, SUBMISSION.md (owner reviews), tag, freeze |

## Tasks

| # | Wave | Task | Worker | Status | Notes |
|---|---|---|---|---|---|
| T0a | 0 | Workspace skeleton: all crates, types, signatures, config | worker | 🔄 | |
| T0b | 0 | Dockerfile, Makefile, CI, symlinks, ai-audit.md | worker | ✅ | Images pinned by index digest; actions pinned by SHA. **Cold build 133 s, over the 90 s budget**: to profile after T0a |

## Log

- **Sat 17:53** Plan approved. Rust 1.98.0 installed. 13/13 pinned crate versions exist on crates.io (`toml` is published as `1.2.3+spec-1.1.0`; `=1.2.3` still matches). No `skeleton/` was provided, so T0a writes it from the spec. Docker Desktop started.
- **Sat 18:05** Wave 0 started (T0a, T0b in parallel).
