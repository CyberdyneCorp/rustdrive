use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Credential, KeyId, SubjectId, TenantId, Timestamp};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{CredentialStore, StoredCredential};

#[derive(Debug, Clone, Default)]
pub struct CredentialTable {
    pub credentials: BTreeMap<KeyId, StoredCredential>,
}

#[async_trait]
impl CredentialStore for FakeTx {
    async fn insert(&mut self, stored: &StoredCredential) -> Result<(), AppError> {
        let table = &mut self.state().credentials.credentials;
        let key = stored.credential.key_id.clone();
        if table.contains_key(&key) {
            return Err(AppError::conflict("the key ID exists"));
        }
        table.insert(key, stored.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        key_id: &KeyId,
    ) -> Result<Option<Credential>, AppError> {
        let table = &self.state().credentials.credentials;
        Ok(table
            .get(key_id)
            .filter(|s| s.credential.tenant == tenant)
            .map(|s| s.credential.clone()))
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        page: &PageRequest,
    ) -> Result<Page<Credential>, AppError> {
        let mut mine: Vec<Credential> = self
            .state()
            .credentials
            .credentials
            .values()
            .map(|s| &s.credential)
            .filter(|c| c.tenant == tenant && &c.subject == subject)
            .cloned()
            .collect();
        mine.sort_by(|a, b| (b.created_at, &b.key_id).cmp(&(a.created_at, &a.key_id)));
        Ok(paginate(mine, page))
    }

    async fn find_active(
        &mut self,
        key_id: &KeyId,
        at: Timestamp,
    ) -> Result<Option<StoredCredential>, AppError> {
        let table = &self.state().credentials.credentials;
        Ok(table
            .get(key_id)
            .filter(|s| !s.credential.is_expired(at))
            .cloned())
    }

    async fn delete(&mut self, tenant: TenantId, key_id: &KeyId) -> Result<bool, AppError> {
        let table = &mut self.state().credentials.credentials;
        let owned = table
            .get(key_id)
            .is_some_and(|s| s.credential.tenant == tenant);
        if owned {
            table.remove(key_id);
        }
        Ok(owned)
    }

    async fn touch(&mut self, key_id: &KeyId, at: Timestamp) -> Result<bool, AppError> {
        let table = &mut self.state().credentials.credentials;
        let Some(stored) = table.get_mut(key_id) else {
            return Ok(false);
        };
        let last = &mut stored.credential.last_used_at;
        let stale = last.is_none_or(|t| t < at - time::Duration::MINUTE);
        if stale {
            *last = Some(at);
        }
        Ok(stale)
    }
}

#[cfg(test)]
mod tests {
    use crate::fakes::FakeWorld;
    use crate::ports::Clock;
    use crate::ports::credential_store::contract;

    #[tokio::test]
    async fn the_fake_passes_the_credential_store_contract() {
        let world = FakeWorld::new();
        contract::run(&*world.uow, world.tenant(), world.clock.now()).await;
    }
}
