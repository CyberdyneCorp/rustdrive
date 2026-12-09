//! Per-file-version IPFS pin records (`ipfs_pins`, phase 6 C2). Reached through
//! [`crate::uow::Tx::ipfs_pins`]; the Postgres adapter is W2-IPFS-PIN's.

use async_trait::async_trait;
use rustdrive_domain::{Cid, IpfsPin, NodeId, PinId, TenantId, VersionId};

use crate::error::AppError;

#[async_trait]
pub trait IpfsPinRepo: Send {
    /// Inserts a record. A second live record for the same file version is `conflict`.
    async fn insert(&mut self, pin: &IpfsPin) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: PinId) -> Result<Option<IpfsPin>, AppError>;

    /// [`Self::get`], locking the row until the transaction ends (the pin and unpin jobs).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: PinId,
    ) -> Result<Option<IpfsPin>, AppError>;

    /// The live record of one file version, locked (pin and unpin requests).
    async fn live_for_version(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<Option<IpfsPin>, AppError>;

    /// The file's records, newest first: the live ones and the latest ended one per version
    /// (storage state).
    async fn for_file(&mut self, tenant: TenantId, node: NodeId) -> Result<Vec<IpfsPin>, AppError>;

    /// Replaces the mutable fields (CID, state, reason, remote state and request ID,
    /// `updated_at`). Returns whether the row exists.
    async fn update(&mut self, pin: &IpfsPin) -> Result<bool, AppError>;

    /// `pinning` and `pinned` records of the tenant naming `cid`, other than `except`: the
    /// node's pin is released only when this is zero (C2). `unpinning` records do not count:
    /// each releases the CID for itself, so concurrent unpins never all keep it.
    async fn count_live_with_cid(
        &mut self,
        tenant: TenantId,
        cid: &Cid,
        except: PinId,
    ) -> Result<u64, AppError>;

    /// Up to `limit` live records whose version no longer exists, across tenants (the
    /// `ipfs.orphan_sweep` singleton): `pinning` and `pinned` ones first, then `unpinning`
    /// ones, each group oldest first (`created_at`, then ID), so rows stuck in `unpinning`
    /// never hide newer orphans.
    async fn orphans(&mut self, limit: u32) -> Result<Vec<IpfsPin>, AppError>;
}
