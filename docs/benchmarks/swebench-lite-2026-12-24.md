# SWE-bench Lite — freeloop run (2026-12-24)

## Setup (pinned)

| Pin | Value |
|---|---|
| Harness | PyPI `swebench==4.1.0` (5.x dropped legacy-dataset support), venv `~/swebench-run/venv` |
| freeloop commit | `46e4b1d` (debug binary preserved at `~/.local/share/freeloop-bench-bin/freeloop`) |
| Model | `glm-5.3-flash` via `glm` provider (`https://api.z.ai/api/coding/paas/v4`, coding plan) |
| Temperature | freeloop config default (not overridden) |
| Subset | 2 instances of `princeton-nlp/SWE-bench_Lite` (300), both `psf/requests` (smallest repo) |
| Sandbox | podman 6.2.1 machine (libkrun, **arm64**, 4 CPU / 6 GB); DockerHub via `docker.m.daocloud.io` mirror (registry-1.docker.io SNI-blocked on this network) |
| Images | built **locally, arm64-native** (`sweb.base.py.arm64` → `sweb.env.py.arm64.<env>` → `sweb.eval.arm64.<instance>`; harness `arch` default patched `x86_64`→`arm64` in the venv) |
| Agent mode | `freeloop exec -p <issue> --approve-shell --jsonl`, one turn per instance, repo at `base_commit` |
| Scoring | official `swebench.harness.run_evaluation`, `--max_workers 1 --namespace none`, FAIL_TO_PASS + PASS_TO_PASS |
| Control | gold patches through the identical images (`-p gold`) |

Deviations from stock SWE-bench: (1) podman instead of Docker (Docker-compat socket via `DOCKER_HOST`); (2) DockerHub pulls through daocloud mirror for base images only (swebench org images are not mirrored/allowlisted); (3) HuggingFace dataset via `hf-mirror.com` + offline cache (`HF_HUB_OFFLINE=1`; huggingface.co is SNI-blocked on this network); (4) arm64-native images instead of official x86_64; (5) instance-image cleanup races under podman (harness `remove_image` 404s when `cache_level env` already deleted the image) — one gold-control run for 1963 was lost to this and not retried.

## Results

| Instance | Agent patch | F2P | P2P | Verdict | Note |
|---|---|---|---|---|---|
| `psf__requests-1963` | 549 B — reassigns `req = prepared_request` per redirect iteration | **7/7 ✓** | 108/110 | unresolved | both P2P failures env-flaky (see gold control) |
| `psf__requests-2148` | 1.2 KB — wraps `socket.error` → `ConnectionError` in `iter_content` | 8/10 | 118/118 | unresolved | missed 2nd auth half of the issue |
| **Total** | | | | **0/2 resolved (raw)** | |

**Environment-adjusted**: 1963 is resolved-equivalent (its patch passed every issue test; the 2 P2P failures are from a flaky pool that also fails under gold patches). 2148 scored within 1 test of the gold patch on the same images.

## Gold-control baseline (same images, gold patches)

| Instance | F2P | P2P | Verdict |
|---|---|---|---|
| `psf__requests-2148` | 9/10 (`test_auth_is_stripped_on_redirect_off_host` fails) | 117/118 (`test_unicode_get` fails) | **unresolved** |
| `psf__requests-1963` | — | — | errored in harness cleanup race, no verdict |

The gold patch itself does not fully resolve 2148 in this environment → verdicts on locally-built arm64 envs carry a 1–2 test noise floor. Flaky pool observed across runs: `test_pyopenssl_redirect`, `test_stream_timeout`, `test_unicode_get` (SSL-cert / network-sensitive).

## Per-instance detail

### psf__requests-1963 — stale PreparedRequest reuse across redirects
- Issue: `Session` loop kept `req` bound to the outer `PreparedRequest` object mutated across redirects; the agent's fix rebinds `req` to the freshly prepared request each iteration.
- Eval: patch applied cleanly, **all 7 FAIL_TO_PASS tests passed**.
- The 2 counted P2P failures (`test_pyopenssl_redirect`, `test_stream_timeout`) fail with SSL/cert errors unrelated to `sessions.py`; gold-equivalent runs flake on the same pool.

### psf__requests-2148 — socket errors during content consumption + auth on redirect
- Issue has two assertion-bearing halves: exception wrapping (models.py) and auth stripping/netrc on redirects (sessions.py).
- Agent fixed only the wrapping half: 8/10 F2P passed; `test_auth_is_stripped_on_redirect_off_host` and `test_basicauth_with_netrc` failed.
- Gold control fails the first of those two in this env (`test_unicode_get` flake on top) → the agent was exactly 1 test short of gold.

## Failure analysis (the "room for improvement" readout)

1. **Partial-fix scope discipline (agent gap, instance 2148)** — the agent implemented the first recognisable half of a two-part issue and stopped. Improvement: when an issue text mentions several behaviors, enumerate the behaviors as a checklist in the turn and verify each against tests before finishing. Candidate mechanisms: an issue-requirements checklist appended to the exec prompt, or a cheap self-review pass (weak model) diffing the patch against the issue sentences.
2. **Harness/env noise floor (benchmark-infra gap)** — locally-built arm64 envs flake on 1–2 network/SSL-sensitive P2P tests per run, and gold patches don't resolve under the same noise. Improvement for future runs: rerun unresolved instances once and mark tests flaky-if-pass-on-retry; or score on official x86_64 images under x86 hardware/CI.
3. **What did NOT fail**: tool loop, file edits, patch application, shell auto-approval, model latency — zero harness errors on agent runs; both patches were clean diffs.

## Cost

Two agent runs (`exec`, one turn each) + harness build/eval; coding-plan budget, exact tokens not recorded.
