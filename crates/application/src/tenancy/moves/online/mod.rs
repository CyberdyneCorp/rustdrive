//! The online tenant move (phase 9, decisions L1–L17): the steps that stream a tenant to its
//! destination with logical replication before a short fence, on top of the fenced move's
//! state machine ([`super`]).
//!
//! ```text
//! planned → preparing → syncing → catching_up → quiescing → fencing → draining → final_sync
//!        → verifying → cutting_over → post_verifying → cleanup_pending → done
//! ```
//!
//! Each step lives in its own file, filled by the phase-9 wave-2 stream that owns it
//! (`openspec/changes/phase-9-online-tenant-move/streams.md` section 2.5): `sync`
//! (`preparing`, `syncing`), `catchup` (`catching_up`), `quiesce` (`quiescing`), `final_sync`
//! (the fence budget and `final_sync`) and `tests` (W2-ONLINE), `post_verify`
//! (`post_verifying`, W2-VERIFY). The rows travel through
//! [`TenantReplicator`](crate::ports::tenant_replicator::TenantReplicator).

mod catchup;
mod final_sync;
mod post_verify;
mod quiesce;
mod sync;
#[cfg(test)]
mod tests;
