# AI audit log

Running log of mistakes made by AI tools during this build and how they were caught; feeds SUBMISSION section 8.

| Date | Component | What the AI got wrong | How it was caught | Fix |
| --- | --- | --- | --- | --- |
| 2026-12-05 | design | Proposed a conformal-prediction spread with an "holds against any adversary" guarantee. | A prototype ran the method in toxic flow: the losing-fill rate stayed around 39% at every target level because whether a quote fills depends on the quote itself, so exchangeability is broken and the guarantee does not apply. | Rejected the method; kept the GLFT-plus-toxicity spread and the red-team worst-case search instead. |
| 2026-12-05 | spec | Pinned `toml =1.2.3`, but crates.io lists the release as `1.2.3+spec-1.1.0`. | Checked the crates.io API; Cargo ignores build metadata when resolving `=1.2.3`, so the exact pin still resolves to `1.2.3+spec-1.1.0`. | Kept the `=1.2.3` pin and documented the build-metadata suffix. |
| 2026-12-05 | config (skeleton worker) | `market.rival_makers` defaulted to 2, so every scenario that did not set it (mixed, toxic, switching, spoofed, manipulated) silently ran with two rival makers, blurring the "crowded" scenario | Orchestrator review of the scenario files against `to_market` defaults | Default set to 0; only `crowded` adds rivals |
| 2026-12-05 | domain (spec) | `Event::Fill` had no side, so "never drop a fill, even for an unknown order" was impossible: an unknown fill cannot move position the right way | Orchestrator, while writing the OMS task | Added `side` to `Event::Fill` before any consumer was written |
