# AI audit log

Running log of mistakes made by AI tools during this build and how they were caught; feeds SUBMISSION section 8.

| Date | Component | What the AI got wrong | How it was caught | Fix |
| --- | --- | --- | --- | --- |
| 2026-12-05 | design | Proposed a conformal-prediction spread with an "holds against any adversary" guarantee. | A prototype ran the method in toxic flow: the losing-fill rate stayed around 39% at every target level because whether a quote fills depends on the quote itself, so exchangeability is broken and the guarantee does not apply. | Rejected the method; kept the GLFT-plus-toxicity spread and the red-team worst-case search instead. |
| 2026-12-05 | spec | Pinned `toml =1.2.3`, but crates.io lists the release as `1.2.3+spec-1.1.0`. | Checked the crates.io API; Cargo ignores build metadata when resolving `=1.2.3`, so the exact pin still resolves to `1.2.3+spec-1.1.0`. | Kept the `=1.2.3` pin and documented the build-metadata suffix. |
