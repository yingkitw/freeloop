# Benchmark summary (rolling)

One row per run. Details in the linked file.

| Date | Commit | Benchmark | Subset | Raw score | Env-adjusted | Notes |
|---|---|---|---|---|---|---|
| 2026-12-24 | `46e4b1d` | SWE-bench Lite | 2 (psf/requests) | 0/2 resolved | 1 resolved-equivalent, 1 within-1-test-of-gold | local arm64 podman env; ~1-2 flaky P2P/run — see [swebench-lite-2026-12-24.md](swebench-lite-2026-12-24.md) |
| 2026-12-24 | `46e4b1d` | Aider Polyglot (mini) | 12 (py/rust/go × 4) | **9/12 (75%)** | — | custom runner (aider protocol); python 4/4, rust 3/4, go 2/4 — see [aider-polyglot-2026-12-24.md](aider-polyglot-2026-12-24.md) |
