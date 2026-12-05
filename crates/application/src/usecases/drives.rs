//! Shared drives and membership, gated on `drive.create_shared` (task 3.3).
//!
//! Personal drives are created by [`super::tenancy`]. Shared drives are created by callers with
//! the `drive.create_shared` permission, who become their first organizer; organizers rename
//! the drive and manage its members. A shared drive always keeps at least one organizer.
//! Access goes through [`super::access`], so a drive the caller cannot read is 404 and one they
//! cannot manage is 403 (decision A15), and both write an `authz.denied` event (decision A5).

use rustdrive_domain::{
    Access, Drive, DriveId, DriveKind, DriveMember, DriveRole, DriveSlug, EventKind, NewEvent,
    NodeId, NodeName, Permission, Scope, SubjectId, TenantId,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::{enqueue, membership_change, new_drive, writes};
use crate::outbox::undo::{KeepDrive, RestoreMember};
use crate::ports::page::{Page, PageRequest};
use crate::uow::Tx;
use crate::usecases::tenancy::drive_created;
use crate::usecases::{Services, access};

/// A drive with the caller's access to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveView {
    pub drive: Drive,
    pub access: Access,
}

/// The longest subject ID accepted for a member.
const MAX_SUBJECT_BYTES: usize = 255;

/// Every drive the caller can read: their personal drive first, then shared drives by name.
pub async fn list_drives(s: &Services, ctx: &RequestContext) -> Result<Vec<DriveView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let readable = s.authz.readable_drives(ctx).await?;
    let ids: Vec<DriveId> = readable.iter().map(|(id, _)| *id).collect();
    let mut tx = s.uow.begin().await?;
    let drives = tx.drives().get_many(ctx.tenant, &ids).await?;
    drop(tx);
    let mut views: Vec<DriveView> = drives
        .into_iter()
        .filter_map(|drive| {
            let access = readable.iter().find(|(id, _)| *id == drive.id)?.1;
            Some(DriveView { drive, access })
        })
        .collect();
    views.sort_by(|a, b| sort_key(&a.drive).cmp(&sort_key(&b.drive)));
    Ok(views)
}

fn sort_key(drive: &Drive) -> (bool, &str, DriveId) {
    (drive.kind == DriveKind::Shared, &drive.name, drive.id)
}

/// One drive the caller can read.
pub async fn get_drive(
    s: &Services,
    ctx: &RequestContext,
    id: DriveId,
) -> Result<DriveView, AppError> {
    ctx.require_scope(Scope::Read)?;
    let access = access::authorize_drive(s, ctx, id, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let drive = tx.drives().get(ctx.tenant, id).await?;
    Ok(DriveView {
        drive: drive.ok_or_else(AppError::not_found)?,
        access,
    })
}

/// Creates shared drive `name` with the caller as its organizer and records `drive.created`.
///
/// Fails with `forbidden` without `drive.create_shared`, `invalid_request` for a name that is
/// not a valid folder name.
pub async fn create_shared_drive(
    s: &Services,
    ctx: &RequestContext,
    name: String,
) -> Result<DriveView, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::require_permission(s, ctx, Permission::CreateSharedDrive).await?;
    let name = NodeName::parse(name)?;
    let at = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let drive = Drive {
        id: DriveId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        kind: DriveKind::Shared,
        name: name.as_str().to_owned(),
        slug: free_slug(tx.as_mut(), ctx.tenant, name.as_str()).await?,
        root: NodeId::from_uuid(s.ids.next()),
        created_by: ctx.subject.clone(),
        created_at: at,
    };
    let organizer = DriveMember {
        tenant: ctx.tenant,
        drive: drive.id,
        subject: ctx.subject.clone(),
        role: DriveRole::Organizer,
        added_by: ctx.subject.clone(),
        added_at: at,
    };
    if !tx.drives().insert_if_absent(&drive).await? {
        return Err(AppError::internal("a new shared drive was not inserted"));
    }
    tx.drives().put_member(&organizer).await?;
    tx.events().append(&drive_created(&drive)).await?;
    let pending = enqueue(tx.as_mut(), writes(new_drive(&drive)?)).await?;
    tx.commit().await?;
    s.relationships
        .deliver(ctx.tenant, &pending, &KeepDrive)
        .await?;
    Ok(DriveView {
        drive,
        access: Access::Manage,
    })
}

/// The slug a new shared drive named `name` gets: derived from the name, with the first `-n`
/// suffix that is neither a drive slug nor a bucket alias, since both share the bucket
/// namespace (decision C6 of D-4a.6). A concurrent creation that takes it first makes the
/// insert fail with `conflict`; the client retries.
async fn free_slug(tx: &mut dyn Tx, tenant: TenantId, name: &str) -> Result<DriveSlug, AppError> {
    let base = DriveSlug::from_name(name);
    let mut taken = tx.drives().slugs_like(tenant, &base).await?;
    loop {
        let candidate = base.first_free(&taken);
        if tx.bucket_aliases().get(tenant, &candidate).await?.is_none() {
            return Ok(candidate);
        }
        taken.push(candidate);
    }
}

/// Renames a shared drive (organizers only) and records `drive.updated`. The slug stays.
pub async fn rename_drive(
    s: &Services,
    ctx: &RequestContext,
    id: DriveId,
    name: String,
) -> Result<DriveView, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_drive(s, ctx, id, Access::Manage).await?;
    let name = NodeName::parse(name)?;
    let (mut tx, mut drive) = begin_organizing(s, ctx, id).await?;
    if drive.name != name.as_str() {
        tx.drives().rename(ctx.tenant, id, name.as_str()).await?;
        let event = NewEvent::new(
            ctx.tenant,
            EventKind::DriveUpdated,
            Some(ctx.subject.clone()),
        )
        .drive(id)
        .change("name", drive.name.as_str(), name.as_str());
        tx.events().append(&event).await?;
        tx.commit().await?;
        name.as_str().clone_into(&mut drive.name);
    }
    Ok(DriveView {
        drive,
        access: Access::Manage,
    })
}

/// One page of a drive's members (empty for personal drives).
pub async fn list_members(
    s: &Services,
    ctx: &RequestContext,
    id: DriveId,
    page: &PageRequest,
) -> Result<Page<DriveMember>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_drive(s, ctx, id, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    tx.drives().members(ctx.tenant, id, page).await
}

/// Adds `subject` to a shared drive or changes their role (organizers only), and records
/// `drive.member_added`. Demoting the last organizer is a `conflict`.
pub async fn put_member(
    s: &Services,
    ctx: &RequestContext,
    id: DriveId,
    subject: SubjectId,
    role: DriveRole,
) -> Result<DriveMember, AppError> {
    ctx.require_scope(Scope::Write)?;
    validate_subject(&subject)?;
    access::authorize_drive(s, ctx, id, Access::Manage).await?;
    let (mut tx, drive) = begin_organizing(s, ctx, id).await?;
    let previous = tx.drives().member(ctx.tenant, id, &subject).await?;
    if let Some(existing) = previous.as_ref().filter(|m| m.role == role) {
        return Ok(existing.clone());
    }
    if previous.is_some() && role == DriveRole::Member {
        ensure_another_organizer(&mut *tx, ctx.tenant, id, &subject).await?;
    }
    let member = DriveMember {
        tenant: ctx.tenant,
        drive: id,
        subject,
        role,
        added_by: ctx.subject.clone(),
        added_at: s.clock.now(),
    };
    tx.drives().put_member(&member).await?;
    let mut event = member_event(ctx, EventKind::DriveMemberAdded, &member.subject, id)
        .field("role", role.as_str());
    if let Some(previous) = &previous {
        event = event.field("previous_role", previous.role.as_str());
    }
    tx.events().append(&event).await?;
    let before = previous.as_ref().map(|m| m.role);
    let ops = membership_change(&drive, &member.subject, before, Some(role))?;
    let pending = enqueue(tx.as_mut(), ops).await?;
    tx.commit().await?;
    let undo = RestoreMember {
        tenant: ctx.tenant,
        drive: id,
        subject: member.subject.clone(),
        previous,
        after: Some(member.clone()),
        actor: ctx.subject.clone(),
    };
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    Ok(member)
}

/// Removes `subject` from a shared drive (organizers only) and records
/// `drive.member_removed`. `not_found` if they are not a member; removing the last organizer is
/// a `conflict`.
pub async fn remove_member(
    s: &Services,
    ctx: &RequestContext,
    id: DriveId,
    subject: &SubjectId,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_drive(s, ctx, id, Access::Manage).await?;
    let (mut tx, drive) = begin_organizing(s, ctx, id).await?;
    let member = tx
        .drives()
        .member(ctx.tenant, id, subject)
        .await?
        .ok_or_else(AppError::not_found)?;
    if member.role == DriveRole::Organizer {
        ensure_another_organizer(&mut *tx, ctx.tenant, id, subject).await?;
    }
    tx.drives().remove_member(ctx.tenant, id, subject).await?;
    let event = member_event(ctx, EventKind::DriveMemberRemoved, subject, id)
        .field("role", member.role.as_str());
    tx.events().append(&event).await?;
    let ops = membership_change(&drive, subject, Some(member.role), None)?;
    let pending = enqueue(tx.as_mut(), ops).await?;
    tx.commit().await?;
    let undo = RestoreMember {
        tenant: ctx.tenant,
        drive: id,
        subject: subject.clone(),
        previous: Some(member),
        after: None,
        actor: ctx.subject.clone(),
    };
    s.relationships.deliver(ctx.tenant, &pending, &undo).await
}

/// Begins a membership or name change: locks the shared drive row, then re-checks under that
/// lock that the caller still organizes the drive.
///
/// The `AuthzPort` check the caller made first reads outside this transaction, so a concurrent
/// demotion or removal can commit between it and the lock. Every membership change takes the
/// same lock, so the role read here is current until commit. Losing the role meanwhile is 403
/// (still a member) or 404 (removed), with an `authz.denied` event like any other denial.
async fn begin_organizing(
    s: &Services,
    ctx: &RequestContext,
    id: DriveId,
) -> Result<(Box<dyn Tx>, Drive), AppError> {
    let mut tx = s.uow.begin().await?;
    let drive = locked_shared_drive(&mut *tx, ctx.tenant, id).await?;
    let role = tx
        .drives()
        .member(ctx.tenant, id, &ctx.subject)
        .await?
        .map(|m| m.role);
    if role == Some(DriveRole::Organizer) {
        return Ok((tx, drive));
    }
    // Release the lock before the denial is recorded in its own transaction.
    drop(tx);
    Err(access::deny_drive(s, ctx, id, role.is_some(), Access::Manage).await)
}

/// Locks the drive for a membership or name change; personal drives have neither.
async fn locked_shared_drive(
    tx: &mut dyn Tx,
    tenant: TenantId,
    id: DriveId,
) -> Result<Drive, AppError> {
    let drive = tx
        .drives()
        .get_for_update(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    if drive.kind != DriveKind::Shared {
        return Err(AppError::invalid(
            "personal drives have no members and keep their name",
        ));
    }
    Ok(drive)
}

/// Fails with `conflict` unless an organizer other than `except` remains.
async fn ensure_another_organizer(
    tx: &mut dyn Tx,
    tenant: TenantId,
    drive: DriveId,
    except: &SubjectId,
) -> Result<(), AppError> {
    if tx
        .drives()
        .has_other_organizer(tenant, drive, except)
        .await?
    {
        Ok(())
    } else {
        Err(AppError::conflict(
            "a shared drive needs at least one organizer",
        ))
    }
}

fn validate_subject(subject: &SubjectId) -> Result<(), AppError> {
    let s = subject.as_str();
    let valid = !s.is_empty() && s.len() <= MAX_SUBJECT_BYTES && s.trim() == s;
    if valid {
        Ok(())
    } else {
        Err(AppError::invalid(
            "a member subject is 1 to 255 bytes without surrounding whitespace",
        ))
    }
}

fn member_event(
    ctx: &RequestContext,
    kind: EventKind,
    subject: &SubjectId,
    drive: DriveId,
) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
        .drive(drive)
        .field("subject", subject.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{BucketAlias, Role};

    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;
    use crate::ports::Clock;
    use crate::uow::UnitOfWork;

    fn guest(world: &FakeWorld, subject: &str) -> RequestContext {
        let mut ctx = world.ctx(subject);
        ctx.roles = [Role::Guest].into();
        ctx.permissions.clear();
        ctx
    }

    async fn team(world: &FakeWorld, organizer: &str) -> Drive {
        let ctx = world.ctx(organizer);
        create_shared_drive(&world.services, &ctx, "Team".into())
            .await
            .unwrap()
            .drive
    }

    #[tokio::test]
    async fn creating_a_shared_drive_makes_the_caller_organizer() {
        let world = FakeWorld::new();
        let ctx = world.ctx("olga");

        let view = create_shared_drive(&world.services, &ctx, "Team".into())
            .await
            .unwrap();

        assert_eq!(view.access, Access::Manage);
        assert_eq!(view.drive.kind, DriveKind::Shared);
        let state = world.uow.state().await;
        assert_eq!(state.drives.drives[&view.drive.id], view.drive);
        let root = &state.tree.nodes[&view.drive.root];
        assert!(root.is_root() && root.drive == view.drive.id);
        let member = &state.drives.members[&(view.drive.id, SubjectId::new("olga"))];
        assert_eq!(member.role, DriveRole::Organizer);
        let events = world.uow.events_of(EventKind::DriveCreated).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].drive, Some(view.drive.id));
    }

    #[tokio::test]
    async fn a_new_drive_slug_steps_over_bucket_aliases() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("olga").await;
        let mut tx = world.uow.begin().await.unwrap();
        for name in ["docs", "docs-2"] {
            let alias = BucketAlias {
                tenant: world.tenant(),
                name: DriveSlug::parse(name).unwrap(),
                node: root.id,
                created_by: SubjectId::new("olga"),
                created_at: world.clock.now(),
            };
            assert!(tx.bucket_aliases().insert(&alias).await.unwrap());
        }
        tx.commit().await.unwrap();

        let view = create_shared_drive(&world.services, &world.ctx("olga"), "Docs".into())
            .await
            .unwrap();

        assert_eq!(view.drive.slug.as_str(), "docs-3");
    }

    #[tokio::test]
    async fn creating_a_shared_drive_without_permission_is_forbidden_and_creates_nothing() {
        let world = FakeWorld::new();

        let err = create_shared_drive(&world.services, &guest(&world, "gina"), "Team".into())
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Forbidden);
        assert!(world.uow.state().await.drives.drives.is_empty());
        assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 1);
    }

    #[tokio::test]
    async fn an_invalid_drive_name_is_rejected() {
        let world = FakeWorld::new();
        let err = create_shared_drive(&world.services, &world.ctx("olga"), "a/b".into())
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn listing_shows_the_personal_drive_and_joined_shared_drives_only() {
        let world = FakeWorld::new();
        let (mine, _) = world.personal_drive("alice").await;
        world.personal_drive("bob").await;
        let joined = team(&world, "olga").await;
        team(&world, "olga").await;
        world
            .add_member(joined.id, "alice", DriveRole::Member)
            .await;

        let views = list_drives(&world.services, &world.ctx("alice"))
            .await
            .unwrap();

        let ids: Vec<_> = views.iter().map(|v| (v.drive.id, v.access)).collect();
        assert_eq!(ids, [(mine.id, Access::Manage), (joined.id, Access::Write)]);
    }

    #[tokio::test]
    async fn another_users_drive_is_not_found() {
        let world = FakeWorld::new();
        let (theirs, _) = world.personal_drive("bob").await;
        let err = get_drive(&world.services, &world.ctx("alice"), theirs.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 1);
    }

    #[tokio::test]
    async fn organizers_manage_members_and_members_cannot() {
        let world = FakeWorld::new();
        let drive = team(&world, "olga").await;
        let olga = world.ctx("olga");

        let added = put_member(
            &world.services,
            &olga,
            drive.id,
            SubjectId::new("bob"),
            DriveRole::Member,
        )
        .await
        .unwrap();
        assert_eq!(added.added_by.as_str(), "olga");
        let bob = world.ctx("bob");
        assert_eq!(
            get_drive(&world.services, &bob, drive.id)
                .await
                .unwrap()
                .access,
            Access::Write
        );
        let err = put_member(
            &world.services,
            &bob,
            drive.id,
            SubjectId::new("eve"),
            DriveRole::Member,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);

        remove_member(&world.services, &olga, drive.id, &SubjectId::new("bob"))
            .await
            .unwrap();
        let err = get_drive(&world.services, &bob, drive.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        assert_eq!(
            world.uow.events_of(EventKind::DriveMemberAdded).await.len(),
            1
        );
        let removed = world.uow.events_of(EventKind::DriveMemberRemoved).await;
        assert_eq!(removed.len(), 1);
        assert!(removed[0].audited);
        assert_eq!(removed[0].payload["subject"], "bob");
    }

    #[tokio::test]
    async fn putting_the_same_role_again_changes_nothing() {
        let world = FakeWorld::new();
        let drive = team(&world, "olga").await;
        let olga = world.ctx("olga");
        for _ in 0..2 {
            put_member(
                &world.services,
                &olga,
                drive.id,
                SubjectId::new("bob"),
                DriveRole::Member,
            )
            .await
            .unwrap();
        }
        assert_eq!(
            world.uow.events_of(EventKind::DriveMemberAdded).await.len(),
            1
        );
    }

    #[tokio::test]
    async fn the_last_organizer_cannot_leave_or_be_demoted() {
        let world = FakeWorld::new();
        let drive = team(&world, "olga").await;
        let olga = world.ctx("olga");
        let me = SubjectId::new("olga");

        let err = remove_member(&world.services, &olga, drive.id, &me)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
        let err = put_member(
            &world.services,
            &olga,
            drive.id,
            me.clone(),
            DriveRole::Member,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);

        put_member(
            &world.services,
            &olga,
            drive.id,
            SubjectId::new("pia"),
            DriveRole::Organizer,
        )
        .await
        .unwrap();
        put_member(&world.services, &olga, drive.id, me, DriveRole::Member)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn personal_drives_have_no_members_and_keep_their_name() {
        let world = FakeWorld::new();
        let (mine, _) = world.personal_drive("alice").await;
        let alice = world.ctx("alice");

        let err = put_member(
            &world.services,
            &alice,
            mine.id,
            SubjectId::new("bob"),
            DriveRole::Member,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
        let err = rename_drive(&world.services, &alice, mine.id, "Mine".into())
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
        let page = list_members(&world.services, &alice, mine.id, &PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(page.items.len(), 0);
    }

    #[tokio::test]
    async fn organizers_rename_and_the_change_is_recorded() {
        let world = FakeWorld::new();
        let drive = team(&world, "olga").await;

        let view = rename_drive(&world.services, &world.ctx("olga"), drive.id, "Ops".into())
            .await
            .unwrap();

        assert_eq!(view.drive.name, "Ops");
        assert_eq!(world.uow.state().await.drives.drives[&drive.id].name, "Ops");
        let events = world.uow.events_of(EventKind::DriveUpdated).await;
        assert_eq!(events[0].payload["name"]["new"], "Ops");
    }

    /// An `AuthzPort` answer read before a concurrent demotion committed: it still says
    /// `manage` for every drive.
    #[derive(Debug)]
    struct StaleAuthz;

    #[async_trait::async_trait]
    impl crate::ports::AuthzPort for StaleAuthz {
        async fn node_access(
            &self,
            _: &RequestContext,
            _: NodeId,
        ) -> Result<Option<Access>, AppError> {
            Ok(Some(Access::Manage))
        }

        async fn drive_access(
            &self,
            _: &RequestContext,
            _: DriveId,
        ) -> Result<Option<Access>, AppError> {
            Ok(Some(Access::Manage))
        }

        async fn readable_drives(
            &self,
            _: &RequestContext,
        ) -> Result<Vec<(DriveId, Access)>, AppError> {
            Ok(Vec::new())
        }
    }

    /// Regression: the organizer check before the row lock can be overtaken by a concurrent
    /// demotion or removal; the re-check under the lock must still refuse the change.
    #[tokio::test]
    async fn an_organizer_demoted_after_the_authz_check_is_refused_under_the_lock() {
        let world = FakeWorld::new();
        let drive = team(&world, "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let lagging = Services {
            authz: std::sync::Arc::new(StaleAuthz),
            ..world.services.clone()
        };
        let bob = world.ctx("bob");
        let carol = SubjectId::new("carol");

        let err = put_member(
            &lagging,
            &bob,
            drive.id,
            carol.clone(),
            DriveRole::Organizer,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = remove_member(&lagging, &bob, drive.id, &SubjectId::new("olga"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = rename_drive(&lagging, &bob, drive.id, "Mine".into())
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = put_member(
            &lagging,
            &world.ctx("eve"),
            drive.id,
            carol,
            DriveRole::Member,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.code(),
            ErrorCode::NotFound,
            "a removed caller cannot read it"
        );

        let state = world.uow.state().await;
        assert_eq!(state.drives.members.len(), 2, "olga and bob only");
        assert_eq!(state.drives.drives[&drive.id].name, "Team");
        drop(state);
        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 4);
        assert!(denials.iter().all(|e| e.payload["needed"] == "manage"));
    }

    #[tokio::test]
    async fn blank_subjects_are_rejected() {
        let world = FakeWorld::new();
        let drive = team(&world, "olga").await;
        let err = put_member(
            &world.services,
            &world.ctx("olga"),
            drive.id,
            SubjectId::new(" "),
            DriveRole::Member,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn removing_a_non_member_is_not_found() {
        let world = FakeWorld::new();
        let drive = team(&world, "olga").await;
        let err = remove_member(
            &world.services,
            &world.ctx("olga"),
            drive.id,
            &SubjectId::new("x"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }
}
