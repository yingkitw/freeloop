# Formal verification

freeloop uses **two complementary formal methods** on security- and UX-critical code:

| Layer | Tool | What it proves |
|-------|------|----------------|
| Bounded exhaustive proofs | [formalmethods](https://crates.io/crates/formalmethods) (`proof::verify`) | Pure functions over a small symbolic alphabet: `truncate_bytes`, `escape_controls`, `strip_ansi`, redact shape; MCP `filter_tools` / `format_tool_list` |
| Property-based testing | [proptest](https://docs.rs/proptest/) | Same invariants on larger random inputs; path sandbox (`validate_work_path`, `validate_read_path`) on tempdirs |

Sources live under `src/verify/` (`formal_proofs.rs`, `properties.rs`).

## Run locally

```bash
# Proof harnesses + property tests (CI-friendly, no extra toolchain)
cargo test verify::
```

`formalmethods` exhaustively explores finite nondeterminism declared in each harness (string length ≤ 3 over `BMC_ALPHA`, `max` as `u8`). Panics inside a harness count as `Violated`. Path resolution proofs use proptest + deterministic path tests in `config/mod.rs` (real filesystem).

## Documented invariants

1. **`truncate_bytes`** — result is always a UTF-8 char-boundary prefix of the input, byte length ≤ `max` (or full string when shorter).
2. **`escape_controls`** — output contains no `char::is_control()` bytes (terminal injection / forged rows).
3. **`strip_ansi`** — output never contains U+001B (ESC).
4. **`metadata_host_denied`** — every host in `DENIED_METADATA_HOSTS` is denied, including bracketed IPv6 form (unit test in `properties.rs`).
5. **`redact_secrets`** — well-formed `sk-…` tokens with ≥8 body chars do not appear verbatim after redaction (proptest); tagged marker length when present (formal proof). Placeholders are tagged (`[REDACTED:<fnv32-of-value>]`) so write tools can restore the real value on disk without exposing it to the model.
6. **`validate_work_path` / `validate_read_path`** — resolved paths stay under workdir or declared extra read roots (proptest on nested files).
7. **`filter_tools` / `format_tool_list`** — filtered MCP tools stay a subset of the input; allow/deny lists hold; non-empty catalog listing is byte-bounded and includes the schema hint (formal proof).
8. **write-policy composition** — concatenating global rules before project rules means a project overlay can never weaken a global verdict: for every path, `eval(global ++ project, p) == eval(global, p)` whenever the global list alone produces a verdict (formal proof over exhaustive rule-list/path domain, `proof_policy_project_never_weakens_global_deny`).
9. **write-policy determinism** — `eval_write_policy` is a pure function of (rules, path): repeated evaluation always agrees (`proof_policy_eval_is_deterministic`).
10. **`stamp_model_label`** — the wire model label is an *idempotent projection*: `stamp(stamp(x, m1), m2) == stamp(x, m2)` for non-empty `m2` — restamping replaces rather than stacks, so repeated per-request stamps across weak→primary escalation, `/model` switches and fallback retries never grow the system prompt (proptest, `prop_stamp_model_label_is_an_idempotent_projection`); marker-free models append exactly one marker after the untouched base; an empty model is the identity. Proptest rather than a BMC proof: the 9-char marker makes an exhaustive adversarial string domain infeasible at useful lengths.
11. **`append_digest_to_system`** — the rolling digest is an *idempotent projection* over the wire system prompt: injecting the same digest twice yields the same string (never stacks — the digest is rebuilt fresh per request), the base prompt is preserved as a prefix, and non-empty digests land under the `[earlier conversation digest]` header (proptest, `prop_append_digest_to_system_is_an_idempotent_projection`).

When adding a new invariant, extend this list, add a `proof::verify` harness where the function is pure, and add a proptest where I/O is required.

## Layer 3 — mutation testing (cargo-mutants)

Proofs and properties state the invariant; mutation testing checks the test suite would *notice its absence*. Scope runs to the files backing the invariants above — never the whole crate:

```bash
cargo mutants -j 4 \
  --file 'src/tools/mod.rs' --file 'src/tools/shell.rs' --file 'src/tools/redact.rs' \
  --file 'src/policy.rs' --file 'src/mcp/mod.rs' --file 'src/config/mod.rs' --file 'src/chat.rs'
```

Run 2026-12-30: 325 mutants in 18m — 20 caught, 305 unviable (FnValue mutations on constructors without a `Default` derive: does not compile, no signal — expected noise for this code style), **0 missed**. Before the boundary/golden kills below, a partial run showed ~36% survival on `chat.rs` (5/14 missed): the `is_false` skip-serializing contract, the `fmt_elapsed` minute boundary (a vacuous test pinned `59_950`, which renders identically under `<` and `<=`), and the `is_tool_block` truth table. Killing tests added: exact-minimum token lengths in `redact.rs` (11/12 bearer, 7/8 `sk-`), golden FNV tag pin (`tagged("sk-abcdefgh") == "[REDACTED:290ffed2]"`), per-keyword env-secret arms + non-secret negative, CSI final-byte endpoints `@`/`~`, malformed-OSC swallow pin, `pending` serialize/omit/round-trip contract.

Judge runs by *missed* count on viable mutants, not by kill totals. Predict survivors by reading the scoped functions before results land — a run without a compared prediction list is wasted compute (distilled into the global `mutation-testing` skill).