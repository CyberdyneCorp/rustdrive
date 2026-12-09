use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use rustdrive_domain::{Cid, IpfsPin, NodeId, PinId, PinState, TenantId, VersionId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::IpfsPinRepo;

#[derive(Debug, Clone, Default)]
pub struct IpfsPinTable {
    pub pins: BTreeMap<(TenantId, PinId), IpfsPin>,
}

#[async_trait]
impl IpfsPinRepo for FakeTx {
    async fn insert(&mut self, pin: &IpfsPin) -> Result<(), AppError> {
        let table = &mut self.state().ipfs_pins.pins;
        let duplicate = table.values().any(|p| {
            p.state.is_live()
                && pin.state.is_live()
                && (p.tenant, p.node, p.version) == (pin.tenant, pin.node, pin.version)
        });
        if duplicate {
            return Err(AppError::conflict(
                "the file version already has a live pin",
            ));
        }
        table.insert((pin.tenant, pin.id), pin.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: PinId) -> Result<Option<IpfsPin>, AppError> {
        Ok(self.state().ipfs_pins.pins.get(&(tenant, id)).cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: PinId,
    ) -> Result<Option<IpfsPin>, AppError> {
        IpfsPinRepo::get(self, tenant, id).await
    }

    async fn live_for_version(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        version: VersionId,
    ) -> Result<Option<IpfsPin>, AppError> {
        let table = &self.state().ipfs_pins.pins;
        Ok(table
            .values()
            .find(|p| {
                p.tenant == tenant && p.node == node && p.version == version && p.state.is_live()
            })
            .cloned())
    }

    async fn for_file(&mut self, tenant: TenantId, node: NodeId) -> Result<Vec<IpfsPin>, AppError> {
        let mut pins: Vec<IpfsPin> = self
            .state()
            .ipfs_pins
            .pins
            .values()
            .filter(|p| p.tenant == tenant && p.node == node)
            .cloned()
            .collect();
        pins.sort_by_key(|p| std::cmp::Reverse((p.created_at, p.id)));
        // Every live record, and the newest ended one of each version without a live one.
        let mut shown: BTreeSet<VersionId> = pins
            .iter()
            .filter(|p| p.state.is_live())
            .map(|p| p.version)
            .collect();
        pins.retain(|p| p.state.is_live() || shown.insert(p.version));
        Ok(pins)
    }

    async fn update(&mut self, pin: &IpfsPin) -> Result<bool, AppError> {
        let table = &mut self.state().ipfs_pins.pins;
        match table.get_mut(&(pin.tenant, pin.id)) {
            Some(row) => {
                *row = pin.clone();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn count_live_with_cid(
        &mut self,
        tenant: TenantId,
        cid: &Cid,
        except: PinId,
    ) -> Result<u64, AppError> {
        let table = &self.state().ipfs_pins.pins;
        let count = table
            .values()
            .filter(|p| p.tenant == tenant && p.id != except)
            .filter(|p| matches!(p.state, PinState::Pinning | PinState::Pinned))
            .filter(|p| p.cid.as_ref() == Some(cid))
            .count();
        Ok(count as u64)
    }

    async fn orphans(&mut self, limit: u32) -> Result<Vec<IpfsPin>, AppError> {
        let state = self.state();
        let mut orphans: Vec<IpfsPin> = state
            .ipfs_pins
            .pins
            .values()
            .filter(|p| p.state.is_live() && !state.versions.versions.contains_key(&p.version))
            .cloned()
            .collect();
        orphans.sort_by_key(|p| (p.state == PinState::Unpinning, p.created_at, p.id));
        orphans.truncate(limit as usize);
        Ok(orphans)
    }
}
