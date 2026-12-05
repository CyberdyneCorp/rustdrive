use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Annotation, AnnotationId, NodeId, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{AnnotationFilter, AnnotationRepo};

#[derive(Debug, Clone, Default)]
pub struct AnnotationTable {
    pub annotations: BTreeMap<(TenantId, NodeId, AnnotationId), Annotation>,
}

fn matches(filter: AnnotationFilter, a: &Annotation) -> bool {
    filter.version.is_none_or(|v| v == a.version)
        && filter
            .resolved
            .is_none_or(|resolved| resolved == a.resolution.is_some())
}

#[async_trait]
impl AnnotationRepo for FakeTx {
    async fn insert(&mut self, annotation: &Annotation) -> Result<(), AppError> {
        let key = (annotation.tenant, annotation.node, annotation.id);
        self.state()
            .annotations
            .annotations
            .insert(key, annotation.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: AnnotationId,
    ) -> Result<Option<Annotation>, AppError> {
        let key = (tenant, node, id);
        Ok(self.state().annotations.annotations.get(&key).cloned())
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        filter: AnnotationFilter,
        page: &PageRequest,
    ) -> Result<Page<Annotation>, AppError> {
        let mut found: Vec<Annotation> = self
            .state()
            .annotations
            .annotations
            .values()
            .filter(|a| a.tenant == tenant && a.node == node && matches(filter, a))
            .cloned()
            .collect();
        found.sort_by_key(|a| (a.created_at, a.id));
        Ok(paginate(found, page))
    }

    async fn update(&mut self, annotation: &Annotation) -> Result<bool, AppError> {
        let key = (annotation.tenant, annotation.node, annotation.id);
        let table = &mut self.state().annotations.annotations;
        let Some(stored) = table.get_mut(&key) else {
            return Ok(false);
        };
        stored.body.clone_from(&annotation.body);
        stored.edited_at = annotation.edited_at;
        stored.resolution.clone_from(&annotation.resolution);
        Ok(true)
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: AnnotationId,
    ) -> Result<bool, AppError> {
        let key = (tenant, node, id);
        Ok(self.state().annotations.annotations.remove(&key).is_some())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{Anchor, AnnotationBody, Resolution, SubjectId, VersionId};
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::uow::UnitOfWork;

    fn annotation(world: &FakeWorld, id: u128, version: u128) -> Annotation {
        Annotation {
            id: AnnotationId::from_uuid(Uuid::from_u128(id)),
            tenant: world.tenant(),
            node: NodeId::from_uuid(Uuid::from_u128(1)),
            version: VersionId::from_uuid(Uuid::from_u128(version)),
            anchor: Anchor::TextRange { start: 0, end: 4 },
            body: AnnotationBody::parse(json!({"text": "typo"})).unwrap(),
            author: SubjectId::new("alice"),
            created_at: time::OffsetDateTime::UNIX_EPOCH
                + time::Duration::seconds(i64::try_from(id).unwrap()),
            edited_at: None,
            resolution: None,
        }
    }

    #[tokio::test]
    async fn annotations_are_listed_oldest_first_with_filters() {
        let world = FakeWorld::new();
        let (a, b, c) = (
            annotation(&world, 3, 10),
            annotation(&world, 1, 10),
            annotation(&world, 2, 20),
        );
        let mut tx = world.uow.begin().await.unwrap();
        let repo = tx.annotations();
        for x in [&a, &b, &c] {
            repo.insert(x).await.unwrap();
        }
        let resolved = Annotation {
            resolution: Some(Resolution {
                by: SubjectId::new("bob"),
                at: a.created_at,
            }),
            body: AnnotationBody::parse(json!({"text": "fixed"})).unwrap(),
            ..a.clone()
        };
        assert!(repo.update(&resolved).await.unwrap());
        let ids = |page: Page<Annotation>| -> Vec<u128> {
            page.items
                .iter()
                .map(|x| x.id.as_uuid().as_u128())
                .collect()
        };
        let all = PageRequest::first(10);
        let t = world.tenant();
        let listed = repo.list(t, a.node, AnnotationFilter::default(), &all);
        assert_eq!(ids(listed.await.unwrap()), [1, 2, 3]);
        let v10 = AnnotationFilter {
            version: Some(a.version),
            ..AnnotationFilter::default()
        };
        assert_eq!(ids(repo.list(t, a.node, v10, &all).await.unwrap()), [1, 3]);
        let open = AnnotationFilter {
            resolved: Some(false),
            ..AnnotationFilter::default()
        };
        assert_eq!(ids(repo.list(t, a.node, open, &all).await.unwrap()), [1, 2]);
        let stored = repo.get(t, a.node, a.id).await.unwrap().unwrap();
        assert_eq!(stored.body.as_map()["text"], "fixed");
        assert!(repo.delete(t, a.node, a.id).await.unwrap());
        assert_eq!(repo.get(t, a.node, a.id).await.unwrap(), None);
        assert_eq!(
            repo.get(world.other_tenant(), b.node, b.id).await.unwrap(),
            None
        );
    }
}
