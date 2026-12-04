//! Domain model: entities, value objects and policies. No I/O.
//!
//! Populated from phase 1 on. This crate must not depend on any adapter or interface crate.

/// Deliberate clippy warning (needless_return) to prove the CI clippy job fails. Do not merge.
pub fn ci_proof() -> u8 {
    return 1;
}
