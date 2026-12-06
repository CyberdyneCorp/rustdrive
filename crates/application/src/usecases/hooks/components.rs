//! Hook components: `POST /v1/hooks` (validated through `HookRunner::validate`, stored as
//! version n + 1 of its name), `GET /v1/hooks`, `GET /v1/hooks/{id}` (decision C19).
//!
//! Every hook administration use case needs `rustdrive:admin` and `drive.admin.hooks`
//! ([`authorize`]); a refusal is 403 and an audited `authz.denied`. A component's bytes are
//! validated by the hooks role before anything is stored: an invalid component is 422
//! `invalid_component` naming the mismatch, and no hooks role is 503. An upload writes the
//! hidden, audited `hook.uploaded`.

use std::collections::HashSet;

use bytes::Bytes;
use rustdrive_domain::{
    EventKind, HookComponent, HookComponentId, HookName, NewEvent, Permission, Scope,
};
use sha2::{Digest, Sha256};

use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::page::{Page, PageRequest};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// A stored component version and whether a binding uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentView {
    pub component: HookComponent,
    /// `false`: staged; `true`: some binding names this version.
    pub bound: bool,
}

/// Validates `wasm` and stores it as the next version of `name`.
///
/// `name` is a [`HookName`] (400 otherwise); the component is at most
/// `hooks.max_component_bytes` (413). Validation runs on the hooks role.
pub async fn upload_component(
    s: &Services,
    ctx: &RequestContext,
    name: &str,
    wasm: Bytes,
) -> Result<ComponentView, AppError> {
    authorize(s, ctx, "hooks.upload").await?;
    let name = HookName::parse(name)?;
    let max = s.settings.hooks.max_component_bytes;
    if wasm.len() as u64 > max {
        return Err(AppError::new(
            ErrorCode::PayloadTooLarge,
            format!("a hook component is at most {max} bytes"),
        ));
    }
    let info = s.hooks.validate(&wasm).await?;
    let mut tx = s.uow.begin().await?;
    let component = HookComponent {
        id: HookComponentId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        version: tx.hook_components().next_version(ctx.tenant, &name).await?,
        name,
        sha256: sha256_hex(&wasm),
        wit_version: info.wit_version,
        size: wasm.len() as u64,
        created_by: ctx.subject.clone(),
        created_at: s.clock.now(),
    };
    tx.hook_components().insert(&component, &wasm).await?;
    let event = component_event(EventKind::HookUploaded, &component, ctx)
        .field("sha256", component.sha256.as_str())
        .field("size", component.size);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(ComponentView {
        component,
        bound: false,
    })
}

/// The tenant's component versions, by name then version.
pub async fn list_components(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<ComponentView>, AppError> {
    authorize(s, ctx, "hooks.list").await?;
    let mut tx = s.uow.begin().await?;
    let components = tx.hook_components().list(ctx.tenant, page).await?;
    let bound = bound_components(tx.as_mut(), ctx).await?;
    Ok(components.map(|component| ComponentView {
        bound: bound.contains(&component.id),
        component,
    }))
}

/// One component version; 404 when the tenant has none with that ID.
pub async fn get_component(
    s: &Services,
    ctx: &RequestContext,
    id: HookComponentId,
) -> Result<ComponentView, AppError> {
    authorize(s, ctx, "hooks.get").await?;
    let mut tx = s.uow.begin().await?;
    let component = find(tx.as_mut(), ctx, id).await?;
    let bound = bound_components(tx.as_mut(), ctx).await?;
    Ok(ComponentView {
        bound: bound.contains(&id),
        component,
    })
}

/// `rustdrive:admin` and `drive.admin.hooks`, for every hook administration use case.
pub(crate) async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_permission_for(s, ctx, Permission::AdminHooks, Some(operation)).await
}

/// The component `id` of the caller's tenant, or 404.
pub(crate) async fn find(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: HookComponentId,
) -> Result<HookComponent, AppError> {
    tx.hook_components()
        .get(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}

/// An audited lifecycle event naming `component` (its ID, name and version).
pub(crate) fn component_event(
    kind: EventKind,
    component: &HookComponent,
    ctx: &RequestContext,
) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
        .field("component", component.id.to_string())
        .field("name", component.name.as_str())
        .field("version", component.version)
}

/// Bindings per page while collecting the bound components.
const BINDING_PAGE: u16 = 500;

/// The components some binding of the tenant names. Bindings are few (an admin creates each),
/// so the whole list is read.
async fn bound_components(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
) -> Result<HashSet<HookComponentId>, AppError> {
    let mut bound = HashSet::new();
    let mut page = PageRequest::first(BINDING_PAGE);
    loop {
        let bindings = tx.hook_bindings().list(ctx.tenant, &page).await?;
        bound.extend(bindings.items.iter().map(|b| b.component));
        match bindings.next {
            Some(next) => page = PageRequest::after(next, BINDING_PAGE),
            None => return Ok(bound),
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use rustdrive_domain::{EventKind, HookTrigger, Node};

    use super::*;
    use crate::error::ProblemExtra;
    use crate::fakes::FakeWorld;
    use crate::ports::hook_runner::NoHooksRole;
    use crate::usecases::hooks::bindings::{NewBinding, create_binding};

    /// The admin `root` with the shared drive `Ops`.
    pub(crate) struct Fixture {
        pub world: FakeWorld,
        pub admin: RequestContext,
        pub ops: Node,
    }

    pub(crate) async fn fixture() -> Fixture {
        let world = FakeWorld::new();
        crate::usecases::upload::testing::provision_keys(&world).await;
        let (_, ops) = world.shared_drive("Ops", "root").await;
        Fixture {
            admin: world.admin_ctx("root"),
            ops,
            world,
        }
    }

    impl Fixture {
        /// Uploads `name`'s next version.
        pub(crate) async fn upload(&self, name: &str) -> HookComponent {
            let wasm = Bytes::from(format!("\0asm {name}"));
            let view = upload_component(&self.world.services, &self.admin, name, wasm).await;
            view.unwrap().component
        }

        /// An enabled pre-commit binding of `component` with no filter.
        pub(crate) fn new_binding(component: &HookComponent) -> NewBinding {
            NewBinding {
                component: component.id,
                trigger: HookTrigger::PreCommit,
                filter: rustdrive_domain::HookFilter::default(),
                priority: 0,
                enabled: true,
                fail_open: false,
            }
        }

        /// A member holding the admin scope but not `drive.admin.hooks`.
        pub(crate) fn scoped_member(&self) -> RequestContext {
            let mut ctx = self.world.ctx("alice");
            ctx.scopes.insert(Scope::Admin);
            ctx
        }

        pub(crate) async fn stored_components(&self) -> usize {
            let state = self.world.uow.state().await;
            state.hook_components.components.len()
        }
    }

    #[tokio::test]
    async fn uploads_are_validated_versioned_hashed_and_audited() {
        let f = fixture().await;
        let first = f.upload("exif_extractor").await;
        let second = f.upload("exif_extractor").await;
        let other = f.upload("pdf_text").await;
        assert_eq!((first.version, second.version, other.version), (1, 2, 1));
        assert_eq!(first.sha256, sha256_hex(b"\0asm exif_extractor"));
        assert_eq!(first.sha256.len(), 64);
        assert_eq!(first.wit_version, "0.1.0");
        assert_eq!(first.size, 19);
        let state = f.world.uow.state().await;
        let (_, wasm) = &state.hook_components.components[&(f.world.tenant(), first.id)];
        assert_eq!(wasm, "\0asm exif_extractor");

        let uploaded = f.world.uow.events_of(EventKind::HookUploaded).await;
        assert_eq!(uploaded.len(), 3);
        let event = &uploaded[1];
        assert!(event.audited, "uploads are audited");
        assert_eq!(event.actor.as_ref().unwrap().as_str(), "root");
        assert_eq!(event.payload["component"], second.id.to_string());
        assert_eq!(event.payload["name"], "exif_extractor");
        assert_eq!(event.payload["version"], 2);
        assert_eq!(event.payload["sha256"], second.sha256);
    }

    #[tokio::test]
    async fn an_invalid_component_is_422_with_its_mismatch_and_nothing_is_stored() {
        let f = fixture().await;
        f.world.hooks.invalid_with("missing export `pre-commit`");
        let wasm = Bytes::from_static(b"\0asm");
        let err = upload_component(&f.world.services, &f.admin, "probe", wasm)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidComponent);
        assert_eq!(
            err.extra(),
            Some(&ProblemExtra::Mismatch(
                "missing export `pre-commit`".into()
            ))
        );
        assert_eq!(f.stored_components().await, 0);
        let uploaded = f.world.uow.events_of(EventKind::HookUploaded).await;
        assert_eq!(uploaded.len(), 0);
    }

    #[tokio::test]
    async fn without_a_hooks_role_uploads_are_503_and_store_nothing() {
        let f = fixture().await;
        let mut services = f.world.services.clone();
        services.hooks = std::sync::Arc::new(NoHooksRole);
        let wasm = Bytes::from_static(b"\0asm");
        let err = upload_component(&services, &f.admin, "probe", wasm).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
        assert_eq!(f.stored_components().await, 0);
    }

    #[tokio::test]
    async fn uploads_need_the_permission_a_valid_name_and_a_bounded_size() {
        let f = fixture().await;
        let s = &f.world.services;
        let wasm = || Bytes::from_static(b"\0asm");
        let member = f.scoped_member();
        let denied = upload_component(s, &member, "probe", wasm()).await;
        assert_eq!(denied.unwrap_err().code(), ErrorCode::Forbidden);
        let denials = f.world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 1, "the refusal is audited");
        assert_eq!(denials[0].payload["operation"], "hooks.upload");
        let unscoped = upload_component(s, &f.world.ctx("alice"), "probe", wasm()).await;
        assert_eq!(unscoped.unwrap_err().code(), ErrorCode::InsufficientScope);

        let bad_name = upload_component(s, &f.admin, "exif-extractor", wasm()).await;
        assert_eq!(bad_name.unwrap_err().code(), ErrorCode::InvalidRequest);
        let mut small = s.clone();
        small.settings.hooks.max_component_bytes = 3;
        let large = upload_component(&small, &f.admin, "probe", wasm()).await;
        assert_eq!(large.unwrap_err().code(), ErrorCode::PayloadTooLarge);
        assert_eq!(f.stored_components().await, 0);
    }

    #[tokio::test]
    async fn components_list_by_name_and_version_and_show_whether_they_are_bound() {
        let f = fixture().await;
        let s = &f.world.services;
        let pdf = f.upload("pdf_text").await;
        let exif1 = f.upload("exif_extractor").await;
        let exif2 = f.upload("exif_extractor").await;
        create_binding(s, &f.admin, Fixture::new_binding(&exif2))
            .await
            .unwrap();

        let first = list_components(s, &f.admin, &PageRequest::first(2))
            .await
            .unwrap();
        let ids: Vec<_> = first.items.iter().map(|v| v.component.id).collect();
        assert_eq!(ids, [exif1.id, exif2.id]);
        let bound: Vec<_> = first.items.iter().map(|v| v.bound).collect();
        assert_eq!(bound, [false, true]);
        let rest = PageRequest::after(first.next.unwrap(), 2);
        let rest = list_components(s, &f.admin, &rest).await.unwrap();
        assert_eq!(rest.items.len(), 1);
        assert_eq!(rest.items[0].component.id, pdf.id);
        assert!(rest.next.is_none());

        assert!(get_component(s, &f.admin, exif2.id).await.unwrap().bound);
        assert!(!get_component(s, &f.admin, pdf.id).await.unwrap().bound);
        let unknown = HookComponentId::from_uuid(uuid::Uuid::from_u128(77));
        let missing = get_component(s, &f.admin, unknown).await;
        assert_eq!(missing.unwrap_err().code(), ErrorCode::NotFound);
        let member = f.scoped_member();
        let denied = list_components(s, &member, &PageRequest::first(10)).await;
        assert_eq!(denied.unwrap_err().code(), ErrorCode::Forbidden);
    }
}
