//! Who the caller is in the share index: the caller, every group they belong to, and their
//! organization (decision C8). Shared-with-me and the search scope both read the `share_index`
//! rows of these subjects.

use rustdrive_domain::Subject;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;

/// The caller as a user, then their groups, then their organization (if the tenant exists).
pub async fn subjects_of(tx: &mut dyn Tx, ctx: &RequestContext) -> Result<Vec<Subject>, AppError> {
    let mut subjects = vec![Subject::User(ctx.subject.clone())];
    let groups = tx.groups().groups_of(ctx.tenant, &ctx.subject).await?;
    subjects.extend(groups.into_iter().map(Subject::Group));
    if let Some(tenant) = tx.tenants().get(ctx.tenant).await? {
        subjects.push(Subject::Org(tenant.org));
    }
    Ok(subjects)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{Group, GroupId, GroupMember, SubjectId};
    use uuid::Uuid;

    use super::*;
    use crate::fakes::FakeWorld;
    use crate::ports::Clock;
    use crate::uow::UnitOfWork;

    #[tokio::test]
    async fn the_caller_their_groups_and_their_organization() {
        let world = FakeWorld::new();
        let group = Group {
            id: GroupId::from_uuid(Uuid::from_u128(0x6)),
            tenant: world.tenant(),
            name: "Finance".into(),
            created_by: SubjectId::new("root"),
            created_at: world.clock.now(),
        };
        let mut tx = world.uow.begin().await.unwrap();
        tx.groups().insert(&group).await.unwrap();
        let member = GroupMember {
            tenant: world.tenant(),
            group: group.id,
            subject: SubjectId::new("bob"),
            added_by: SubjectId::new("root"),
            added_at: world.clock.now(),
        };
        tx.groups().insert_member(&member).await.unwrap();
        let bob = subjects_of(tx.as_mut(), &world.ctx("bob")).await.unwrap();
        let carol = subjects_of(tx.as_mut(), &world.ctx("carol")).await.unwrap();
        let org = tx.tenants().get(world.tenant()).await.unwrap().unwrap().org;

        assert_eq!(
            bob,
            [
                Subject::User(SubjectId::new("bob")),
                Subject::Group(group.id),
                Subject::Org(org.clone()),
            ]
        );
        assert_eq!(
            carol,
            [Subject::User(SubjectId::new("carol")), Subject::Org(org)]
        );
    }
}
