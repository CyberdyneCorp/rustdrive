//! The static role → permission table (decision A4). The effective permissions of a caller are
//! this table's entries for their roles united with the token's `org_permissions`.

use std::collections::BTreeSet;

use rustdrive_domain::{Permission, Role};

/// Every permission but `drive.admin.legal_hold`: that one counts only when Pyloros grants it, so
/// an organization can take it from its administrators (retention R9).
const ADMIN: [Permission; Permission::ALL.len() - 1] = [
    Permission::CreateSharedDrive,
    Permission::AdminAudit,
    Permission::AdminKeys,
    Permission::AdminJobs,
    Permission::AdminGroups,
    Permission::AdminMetadataSchemas,
    Permission::ManageWebhooks,
    Permission::AdminHooks,
    Permission::PinIpfs,
    Permission::ArweaveUpload,
    Permission::PublishSite,
    Permission::AdminQuotas,
    Permission::AdminRetention,
    Permission::AdminAi,
];

/// Permissions every holder of `role` gets.
pub fn role_permissions(role: Role) -> &'static [Permission] {
    match role {
        Role::Admin => &ADMIN,
        Role::Member => &[Permission::CreateSharedDrive],
        Role::Guest => &[],
    }
}

/// The table applied to a set of roles.
pub fn permissions_for<'a>(roles: impl IntoIterator<Item = &'a Role>) -> BTreeSet<Permission> {
    roles
        .into_iter()
        .flat_map(|r| role_permissions(*r).iter().copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admins_hold_every_permission_but_legal_hold_and_guests_none() {
        let mut expected: BTreeSet<Permission> = Permission::ALL.into_iter().collect();
        expected.remove(&Permission::AdminLegalHold);
        assert_eq!(permissions_for(&[Role::Admin]), expected);
        assert!(permissions_for(&[Role::Guest]).is_empty());
    }

    /// `drive.operator.read` is an install permission (K11.1): no role's table names it.
    #[test]
    fn no_role_implies_an_install_permission() {
        for role in Role::ALL {
            for permission in role_permissions(role) {
                for install in rustdrive_domain::InstallPermission::ALL {
                    assert_ne!(permission.as_str(), install.as_str(), "{role:?}");
                }
            }
        }
    }

    #[test]
    fn members_may_create_shared_drives_but_not_administer() {
        let p = permissions_for(&[Role::Member]);
        assert!(p.contains(&Permission::CreateSharedDrive));
        assert!(!p.contains(&Permission::AdminAudit));
    }
}
