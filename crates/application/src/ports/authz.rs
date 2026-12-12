//! Authorization decisions on drives and nodes.
//!
//! Phase 1 adapter: `crates/adapters/postgres` (drive owner / organizer / member, from
//! `drives` and `drive_members`). Phase 2 swaps in the Pyloros `ReBAC` adapter without touching
//! use cases. Use cases ask this port and apply decision A15 through
//! [`crate::usecases::access`]; only membership changes also re-read the caller's role under
//! the drive's row lock (`usecases::drives`).

use std::collections::BTreeSet;
use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{Access, DriveId, Node, NodeId, SubjectId};

use crate::context::RequestContext;
use crate::error::AppError;

#[async_trait]
pub trait AuthzPort: Send + Sync + fmt::Debug {
    /// The caller's access to `node` in the caller's tenant; `None` when the caller cannot read
    /// it or it does not exist (indistinguishable on purpose).
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError>;

    /// Access to many nodes at once (folder listings, search results), in input order.
    async fn nodes_access(
        &self,
        ctx: &RequestContext,
        nodes: &[NodeId],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            out.push(self.node_access(ctx, *node).await?);
        }
        Ok(out)
    }

    /// Whether the caller can read each of `nodes`, in input order (listing and change-feed
    /// filters). `nodes` were read from the [`crate::ports::TreeRepo`] in the caller's tenant,
    /// so quarantined nodes (decision B9) never reach this method; an implementation need not
    /// read them again. They may come from a read replica (phase 7, S7), up to the replication
    /// lag old: still never quarantined, since a node is quarantined only in the transaction
    /// that inserts it ([`crate::ports::TreeRepo::quarantine`]). The `ReBAC` adapter asks one
    /// `read` item per node, up to 100 per bulk check (design D-2.5).
    async fn readable_nodes(
        &self,
        ctx: &RequestContext,
        nodes: &[Node],
    ) -> Result<Vec<bool>, AppError> {
        let ids: Vec<NodeId> = nodes.iter().map(|n| n.id).collect();
        let levels = self.nodes_access(ctx, &ids).await?;
        Ok(levels.into_iter().map(|level| level.is_some()).collect())
    }

    /// Whether each of `users` (of the caller's tenant) can read `node`, in input order: the
    /// mention check of comments (decision C7). The caller is already known to read `node`.
    ///
    /// The default asks [`Self::node_access`] once per user, as that user in the caller's
    /// tenant with no roles, permissions or scopes: the caller's own (an admin's, say) never
    /// lend a mentioned user access. That is exact for adapters that decide on tenant and
    /// subject alone (the Postgres membership rule and its fake). `RebacAuthz` overrides it
    /// with one concurrent `check` per user through the decision cache: a `BulkCheck` is for
    /// one user only. An undetermined answer is an error (503), never `false`.
    async fn readers_among(
        &self,
        ctx: &RequestContext,
        node: NodeId,
        users: &[SubjectId],
    ) -> Result<Vec<bool>, AppError> {
        let mut out = Vec::with_capacity(users.len());
        for user in users {
            let as_user = RequestContext {
                install_permissions: std::collections::BTreeSet::new(),
                tenant: ctx.tenant,
                subject: user.clone(),
                roles: BTreeSet::new(),
                permissions: BTreeSet::new(),
                scopes: BTreeSet::new(),
                request_id: ctx.request_id.clone(),
            };
            out.push(self.node_access(&as_user, node).await?.is_some());
        }
        Ok(out)
    }

    /// The caller's access to a whole drive.
    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError>;

    /// Every drive the caller can read, with the access level (drive listing, change feed).
    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError>;
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{Role, Scope, TenantId};
    use uuid::Uuid;

    use super::*;

    /// An adapter with an admin bypass: any context carrying the admin role reads everything,
    /// and otherwise only `reader` does.
    #[derive(Debug)]
    struct AdminBypass;

    #[async_trait]
    impl AuthzPort for AdminBypass {
        async fn node_access(
            &self,
            ctx: &RequestContext,
            _node: NodeId,
        ) -> Result<Option<Access>, AppError> {
            let reads = ctx.roles.contains(&Role::Admin) || ctx.subject.as_str() == "reader";
            Ok(reads.then_some(Access::Read))
        }

        async fn drive_access(
            &self,
            _ctx: &RequestContext,
            _drive: DriveId,
        ) -> Result<Option<Access>, AppError> {
            Ok(None)
        }

        async fn readable_drives(
            &self,
            _ctx: &RequestContext,
        ) -> Result<Vec<(DriveId, Access)>, AppError> {
            Ok(Vec::new())
        }
    }

    /// An admin mentioning users lends them none of the admin's roles, permissions or scopes:
    /// a user who cannot read the file is not counted as a reader.
    #[tokio::test]
    async fn readers_among_judges_each_user_without_the_callers_roles() {
        let roles = BTreeSet::from([Role::Admin]);
        let admin = RequestContext {
            install_permissions: std::collections::BTreeSet::new(),
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            subject: SubjectId::new("root"),
            permissions: crate::auth::roles::permissions_for(&roles),
            roles,
            scopes: BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin]),
            request_id: Some("r-1".into()),
        };
        let node = NodeId::from_uuid(Uuid::from_u128(2));
        let users = [SubjectId::new("reader"), SubjectId::new("outsider")];
        let readers = AdminBypass.readers_among(&admin, node, &users).await;
        assert_eq!(readers.unwrap(), [true, false]);
    }
}
