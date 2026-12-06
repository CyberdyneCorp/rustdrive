//! Hook bindings: `GET`/`POST /v1/hook-bindings`, `PATCH`/`DELETE /v1/hook-bindings/{id}`;
//! rebinding to another version of the same name (decision C19).
//!
//! Every operation needs `rustdrive:admin` and `drive.admin.hooks`. A filter folder must be a
//! folder the admin can read (404 otherwise, as for any unreadable node). Rebinding is a change
//! of the component to another version of the same name, the rollback path; another name is
//! 422 `invalid_component`. Creating, changing and deleting a binding write the hidden, audited
//! `hook_binding.created`, `hook_binding.updated` (with `changes`, so enabling, disabling and
//! rebinding each leave one audit entry) and `hook_binding.deleted`, each naming the binding,
//! the component and its version.

use rustdrive_domain::{
    Access, EventKind, HookBinding, HookBindingId, HookComponent, HookComponentId, HookFilter,
    HookTrigger, NewEvent, NodeKind,
};
use serde_json::{Map, Value, json};

use super::components::{authorize, component_event, find};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// `POST /v1/hook-bindings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBinding {
    pub component: HookComponentId,
    pub trigger: HookTrigger,
    pub filter: HookFilter,
    pub priority: i32,
    pub enabled: bool,
    pub fail_open: bool,
}

/// `PATCH /v1/hook-bindings/{id}`: only the fields present change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingChanges {
    /// Another version of the bound component's name.
    pub component: Option<HookComponentId>,
    pub filter: Option<HookFilter>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
    pub fail_open: Option<bool>,
}

/// Binds a component version of the tenant to a trigger.
pub async fn create_binding(
    s: &Services,
    ctx: &RequestContext,
    new: NewBinding,
) -> Result<HookBinding, AppError> {
    authorize(s, ctx, "hook_bindings.create").await?;
    if !new.trigger.is_bindable() {
        return Err(AppError::invalid(
            "a binding's trigger is pre_commit or post_commit",
        ));
    }
    check_filter(s, ctx, &new.filter).await?;
    let mut tx = s.uow.begin().await?;
    ensure_folder(tx.as_mut(), ctx, &new.filter).await?;
    let component = find(tx.as_mut(), ctx, new.component).await?;
    let now = s.clock.now();
    let binding = HookBinding {
        id: HookBindingId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        component: component.id,
        trigger: new.trigger,
        filter: new.filter,
        priority: new.priority,
        enabled: new.enabled,
        fail_open: new.fail_open,
        created_at: now,
        updated_at: now,
    };
    tx.hook_bindings().insert(&binding).await?;
    let event = binding_event(EventKind::HookBindingCreated, &binding, &component, ctx)
        .field("enabled", binding.enabled)
        .field("failOpen", binding.fail_open)
        .field("priority", binding.priority)
        .field("filter", filter_json(&binding.filter));
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(binding)
}

/// The tenant's bindings, by trigger (pre-commit first), priority, then ID.
pub async fn list_bindings(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<HookBinding>, AppError> {
    authorize(s, ctx, "hook_bindings.list").await?;
    let mut tx = s.uow.begin().await?;
    tx.hook_bindings().list(ctx.tenant, page).await
}

/// Applies `changes` to binding `id` (404 when the tenant has none). A request that changes
/// nothing writes nothing.
pub async fn update_binding(
    s: &Services,
    ctx: &RequestContext,
    id: HookBindingId,
    changes: BindingChanges,
) -> Result<HookBinding, AppError> {
    authorize(s, ctx, "hook_bindings.update").await?;
    if let Some(filter) = &changes.filter {
        check_filter(s, ctx, filter).await?;
    }
    let mut tx = s.uow.begin().await?;
    let before = tx
        .hook_bindings()
        .get_for_update(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let mut after = apply(&before, changes);
    let component = rebind_target(tx.as_mut(), ctx, &before, after.component).await?;
    let diff = changed_fields(&before, &after);
    if diff.is_empty() {
        return Ok(before);
    }
    if after.filter.folder != before.filter.folder {
        ensure_folder(tx.as_mut(), ctx, &after.filter).await?;
    }
    after.updated_at = s.clock.now();
    if !tx.hook_bindings().update(&after).await? {
        return Err(AppError::not_found());
    }
    let event = binding_event(EventKind::HookBindingUpdated, &after, &component, ctx)
        .field("enabled", after.enabled)
        .field("changes", Value::Object(diff));
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(after)
}

/// Removes binding `id`; the component version stays. 404 when the tenant has none.
pub async fn delete_binding(
    s: &Services,
    ctx: &RequestContext,
    id: HookBindingId,
) -> Result<(), AppError> {
    authorize(s, ctx, "hook_bindings.delete").await?;
    let mut tx = s.uow.begin().await?;
    let binding = tx
        .hook_bindings()
        .get_for_update(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let component = find(tx.as_mut(), ctx, binding.component).await?;
    if !tx.hook_bindings().delete(ctx.tenant, id).await? {
        return Err(AppError::not_found());
    }
    let event = binding_event(EventKind::HookBindingDeleted, &binding, &component, ctx);
    tx.events().append(&event).await?;
    tx.commit().await
}

/// Checks a filter before any transaction: its shape, sizes that fit the store, and that the
/// caller reads its folder (404 otherwise).
async fn check_filter(
    s: &Services,
    ctx: &RequestContext,
    filter: &HookFilter,
) -> Result<(), AppError> {
    filter.validate()?;
    let too_large = |size: Option<u64>| size.is_some_and(|v| i64::try_from(v).is_err());
    if too_large(filter.min_size) || too_large(filter.max_size) {
        return Err(AppError::invalid("a size bound is out of range"));
    }
    if let Some(folder) = filter.folder {
        access::authorize_node(s, ctx, folder, Access::Read).await?;
    }
    Ok(())
}

/// A filter's folder must be a folder.
async fn ensure_folder(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    filter: &HookFilter,
) -> Result<(), AppError> {
    let Some(folder) = filter.folder else {
        return Ok(());
    };
    let node = tx.tree().get(ctx.tenant, folder).await?;
    match node {
        Some(node) if node.kind == NodeKind::Folder => Ok(()),
        Some(_) => Err(AppError::invalid("a binding filter names a folder")),
        None => Err(AppError::not_found()),
    }
}

/// `before` with `changes` applied (`updated_at` unchanged).
fn apply(before: &HookBinding, changes: BindingChanges) -> HookBinding {
    HookBinding {
        component: changes.component.unwrap_or(before.component),
        filter: changes.filter.unwrap_or_else(|| before.filter.clone()),
        priority: changes.priority.unwrap_or(before.priority),
        enabled: changes.enabled.unwrap_or(before.enabled),
        fail_open: changes.fail_open.unwrap_or(before.fail_open),
        ..before.clone()
    }
}

/// The component `target` the binding will run: the bound one, or for a rebind another
/// version of the same name (422 `invalid_component` for another name, 404 when unknown).
async fn rebind_target(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    before: &HookBinding,
    target: HookComponentId,
) -> Result<HookComponent, AppError> {
    let current = find(tx, ctx, before.component).await?;
    if target == current.id {
        return Ok(current);
    }
    let next = find(tx, ctx, target).await?;
    if next.name != current.name {
        return Err(AppError::invalid_component(format!(
            "a binding of `{}` can only be rebound to another version of `{}`, not to `{}`",
            current.name.as_str(),
            current.name.as_str(),
            next.name.as_str(),
        )));
    }
    Ok(next)
}

/// What changed between `before` and `after`, as `{field: {old, new}}`.
fn changed_fields(before: &HookBinding, after: &HookBinding) -> Map<String, Value> {
    let pairs = [
        ("enabled", json!(before.enabled), json!(after.enabled)),
        (
            "componentId",
            json!(before.component.to_string()),
            json!(after.component.to_string()),
        ),
        (
            "filter",
            filter_json(&before.filter),
            filter_json(&after.filter),
        ),
        ("priority", json!(before.priority), json!(after.priority)),
        ("failOpen", json!(before.fail_open), json!(after.fail_open)),
    ];
    pairs
        .into_iter()
        .filter(|(_, old, new)| old != new)
        .map(|(field, old, new)| (field.to_owned(), json!({"old": old, "new": new})))
        .collect()
}

/// A filter as recorded in events.
fn filter_json(filter: &HookFilter) -> Value {
    json!({
        "folderId": filter.folder.map(|f| f.to_string()),
        "mimeTypes": filter.mime_types,
        "minSize": filter.min_size,
        "maxSize": filter.max_size,
    })
}

fn binding_event(
    kind: EventKind,
    binding: &HookBinding,
    component: &HookComponent,
    ctx: &RequestContext,
) -> NewEvent {
    component_event(kind, component, ctx)
        .field("binding", binding.id.to_string())
        .field("trigger", binding.trigger.as_str())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use rustdrive_domain::{HookComponentId, NodeId};

    use super::*;
    use crate::error::ErrorCode;
    use crate::ports::{ComponentInfo, HookHost, HookRun, HookRunner, RunReport};
    use crate::usecases::hooks::components::tests::{Fixture, fixture};
    use crate::usecases::upload::testing::upload_bytes;
    use crate::usecases::upload::{SimpleUpload, simple_upload, target_from};

    /// Accepts every run and records which component version ran.
    #[derive(Debug, Default)]
    struct Recorder(Mutex<Vec<HookComponentId>>);

    #[async_trait]
    impl HookRunner for Recorder {
        async fn validate(&self, _wasm: &[u8]) -> Result<ComponentInfo, AppError> {
            Ok(crate::ports::hook_runner::supported_component())
        }

        async fn run(&self, run: HookRun, _host: &dyn HookHost) -> Result<RunReport, AppError> {
            self.0.lock().unwrap().push(run.component);
            Ok(RunReport::no_op(run.trigger))
        }
    }

    async fn upload_through(s: &Services, ctx: &RequestContext, parent: NodeId, name: &str) {
        let cmd = SimpleUpload {
            target: target_from(Some(parent), Some(name.into()), None).unwrap(),
            mime_type: "text/plain".into(),
            body: Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(b"x"))])),
        };
        simple_upload(s, ctx, cmd).await.unwrap();
    }

    fn changes_of(event: &rustdrive_domain::Event) -> Vec<&str> {
        let changes = event.payload["changes"].as_object().unwrap();
        changes.keys().map(String::as_str).collect()
    }

    #[tokio::test]
    async fn bindings_are_created_listed_and_audited_with_their_component_version() {
        let f = fixture().await;
        let s = &f.world.services;
        let scan = f.upload("scan").await;
        let mut new = Fixture::new_binding(&scan);
        new.filter = HookFilter {
            folder: Some(f.ops.id),
            mime_types: vec!["application/pdf".into()],
            min_size: Some(1),
            max_size: Some(10),
        };
        new.priority = 5;
        let binding = create_binding(s, &f.admin, new.clone()).await.unwrap();
        assert_eq!((binding.component, binding.priority), (scan.id, 5));
        assert_eq!(binding.filter, new.filter);
        let post = NewBinding {
            trigger: HookTrigger::PostCommit,
            priority: -1,
            ..Fixture::new_binding(&scan)
        };
        let post = create_binding(s, &f.admin, post).await.unwrap();

        let page = list_bindings(s, &f.admin, &PageRequest::first(10)).await;
        let ids: Vec<_> = page.unwrap().items.iter().map(|b| b.id).collect();
        assert_eq!(ids, [binding.id, post.id], "pre-commit first");

        let created = f.world.uow.events_of(EventKind::HookBindingCreated).await;
        let event = &created[0];
        assert!(event.audited);
        assert_eq!(event.actor.as_ref().unwrap().as_str(), "root");
        assert_eq!(event.payload["binding"], binding.id.to_string());
        assert_eq!(event.payload["component"], scan.id.to_string());
        assert_eq!(event.payload["name"], "scan");
        assert_eq!(event.payload["version"], 1);
        assert_eq!(event.payload["trigger"], "pre_commit");
        assert_eq!(event.payload["enabled"], true);
        assert_eq!(event.payload["filter"]["folderId"], f.ops.id.to_string());
    }

    #[tokio::test]
    async fn filters_and_components_are_checked() {
        let f = fixture().await;
        let s = &f.world.services;
        let scan = f.upload("scan").await;
        let (_, bobs) = f.world.personal_drive("bob").await;
        let with_folder = |folder| NewBinding {
            filter: HookFilter {
                folder: Some(folder),
                ..HookFilter::default()
            },
            ..Fixture::new_binding(&scan)
        };
        let unreadable = create_binding(s, &f.admin, with_folder(bobs.id)).await;
        assert_eq!(unreadable.unwrap_err().code(), ErrorCode::NotFound);
        let file = upload_bytes(&f.world, &f.admin, f.ops.id, "a.txt", b"a").await;
        let not_folder = create_binding(s, &f.admin, with_folder(file.node.id)).await;
        assert_eq!(not_folder.unwrap_err().code(), ErrorCode::InvalidRequest);
        let reversed = NewBinding {
            filter: HookFilter {
                min_size: Some(2),
                max_size: Some(1),
                ..HookFilter::default()
            },
            ..Fixture::new_binding(&scan)
        };
        let reversed = create_binding(s, &f.admin, reversed).await;
        assert_eq!(reversed.unwrap_err().code(), ErrorCode::InvalidRequest);
        let unknown = NewBinding {
            component: HookComponentId::from_uuid(uuid::Uuid::from_u128(9)),
            ..Fixture::new_binding(&scan)
        };
        let unknown = create_binding(s, &f.admin, unknown).await;
        assert_eq!(unknown.unwrap_err().code(), ErrorCode::NotFound);
        let test = NewBinding {
            trigger: HookTrigger::Test,
            ..Fixture::new_binding(&scan)
        };
        let test = create_binding(s, &f.admin, test).await;
        assert_eq!(test.unwrap_err().code(), ErrorCode::InvalidRequest);
        let member = f.scoped_member();
        let denied = create_binding(s, &member, Fixture::new_binding(&scan)).await;
        assert_eq!(denied.unwrap_err().code(), ErrorCode::Forbidden);
        assert_eq!(f.world.uow.state().await.hook_bindings.bindings.len(), 0);
    }

    #[tokio::test]
    async fn enabling_disabling_and_rebinding_each_write_one_audited_update() {
        let f = fixture().await;
        let s = &f.world.services;
        let v1 = f.upload("scan").await;
        let v2 = f.upload("scan").await;
        let disabled = NewBinding {
            enabled: false,
            ..Fixture::new_binding(&v1)
        };
        let binding = create_binding(s, &f.admin, disabled).await.unwrap();
        let enable = BindingChanges {
            enabled: Some(true),
            ..BindingChanges::default()
        };
        let enabled = update_binding(s, &f.admin, binding.id, enable.clone()).await;
        assert!(enabled.unwrap().enabled);
        let disable = BindingChanges {
            enabled: Some(false),
            ..BindingChanges::default()
        };
        update_binding(s, &f.admin, binding.id, disable)
            .await
            .unwrap();
        let rebind = BindingChanges {
            component: Some(v2.id),
            ..BindingChanges::default()
        };
        let rebound = update_binding(s, &f.admin, binding.id, rebind).await;
        assert_eq!(rebound.unwrap().component, v2.id);

        let updates = f.world.uow.events_of(EventKind::HookBindingUpdated).await;
        assert_eq!(updates.len(), 3);
        assert!(updates.iter().all(|e| e.audited));
        assert_eq!(changes_of(&updates[0]), ["enabled"]);
        assert_eq!(updates[0].payload["changes"]["enabled"]["new"], true);
        assert_eq!(updates[0].payload["version"], 1);
        assert_eq!(updates[0].actor.as_ref().unwrap().as_str(), "root");
        assert_eq!(changes_of(&updates[1]), ["enabled"]);
        assert_eq!(updates[1].payload["changes"]["enabled"]["new"], false);
        assert_eq!(changes_of(&updates[2]), ["componentId"]);
        assert_eq!(updates[2].payload["version"], 2, "the version now bound");
        assert_eq!(updates[2].payload["binding"], binding.id.to_string());

        // Asking for what is already true writes nothing.
        let disable_again = BindingChanges {
            enabled: Some(false),
            ..BindingChanges::default()
        };
        update_binding(s, &f.admin, binding.id, disable_again)
            .await
            .unwrap();
        let updates = f.world.uow.events_of(EventKind::HookBindingUpdated).await;
        assert_eq!(updates.len(), 3);
    }

    #[tokio::test]
    async fn rebinding_version_three_to_two_makes_later_uploads_run_two() {
        let f = fixture().await;
        let [_, v2, v3] = [
            f.upload("scan").await,
            f.upload("scan").await,
            f.upload("scan").await,
        ];
        let binding = create_binding(&f.world.services, &f.admin, Fixture::new_binding(&v3))
            .await
            .unwrap();
        let recorder = Arc::new(Recorder::default());
        let mut s = f.world.services.clone();
        s.hooks = recorder.clone();
        upload_through(&s, &f.admin, f.ops.id, "a.txt").await;
        let rollback = BindingChanges {
            component: Some(v2.id),
            ..BindingChanges::default()
        };
        update_binding(&s, &f.admin, binding.id, rollback)
            .await
            .unwrap();
        upload_through(&s, &f.admin, f.ops.id, "b.txt").await;
        assert_eq!(*recorder.0.lock().unwrap(), [v3.id, v2.id]);
    }

    #[tokio::test]
    async fn rebinding_to_another_name_is_422_and_changes_nothing() {
        let f = fixture().await;
        let s = &f.world.services;
        let scan = f.upload("scan").await;
        let other = f.upload("other").await;
        let binding = create_binding(s, &f.admin, Fixture::new_binding(&scan))
            .await
            .unwrap();
        let rebind = BindingChanges {
            component: Some(other.id),
            enabled: Some(false),
            ..BindingChanges::default()
        };
        let err = update_binding(s, &f.admin, binding.id, rebind).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidComponent);
        let unknown = BindingChanges {
            component: Some(HookComponentId::from_uuid(uuid::Uuid::from_u128(9))),
            ..BindingChanges::default()
        };
        let err = update_binding(s, &f.admin, binding.id, unknown).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
        let state = f.world.uow.state().await;
        assert_eq!(
            state.hook_bindings.bindings[&(f.world.tenant(), binding.id)],
            binding
        );
        drop(state);
        assert_eq!(
            f.world
                .uow
                .events_of(EventKind::HookBindingUpdated)
                .await
                .len(),
            0
        );
    }

    #[tokio::test]
    async fn deleting_a_binding_is_audited_and_keeps_the_component() {
        let f = fixture().await;
        let s = &f.world.services;
        let scan = f.upload("scan").await;
        let binding = create_binding(s, &f.admin, Fixture::new_binding(&scan))
            .await
            .unwrap();
        delete_binding(s, &f.admin, binding.id).await.unwrap();
        let again = delete_binding(s, &f.admin, binding.id).await;
        assert_eq!(again.unwrap_err().code(), ErrorCode::NotFound);
        let missing = update_binding(s, &f.admin, binding.id, BindingChanges::default()).await;
        assert_eq!(missing.unwrap_err().code(), ErrorCode::NotFound);
        let deleted = f.world.uow.events_of(EventKind::HookBindingDeleted).await;
        assert_eq!(deleted.len(), 1);
        assert!(deleted[0].audited);
        assert_eq!(deleted[0].payload["binding"], binding.id.to_string());
        assert_eq!(deleted[0].payload["version"], 1);
        assert_eq!(f.stored_components().await, 1);
    }
}
