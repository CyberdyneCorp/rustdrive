//! Dry runs: `POST /v1/hooks/{id}/test` runs pre-commit then post-commit over a sample with
//! an in-memory host and writes only a `hook_runs` row with trigger `test` (decision C19).
//!
//! W2-HOOK-ADMIN writes this module.
