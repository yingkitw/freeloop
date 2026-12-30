//! Formal verification harness: `formalmethods` bounded proofs + proptest.
//!
//! Security- and UX-critical pure functions are checked here against documented
//! invariants. Run `cargo test verify` (see `docs/verify.md`).

#[cfg(test)]
mod formal_proofs;

#[cfg(test)]
mod properties;
