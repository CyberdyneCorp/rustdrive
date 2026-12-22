//! Scopes, product roles, product permissions, install permissions and node access levels.
//!
//! Effective product permissions are the static role → permission table (in the application
//! layer) united with the token's `org_permissions` claim (decision A4). Install permissions
//! ([`InstallPermission`]) are a separate type: no role implies them, and they count only in
//! the configured operator organization (tui-console K11).

use std::fmt;
use std::str::FromStr;

/// OAuth scopes a token can carry (`rustdrive:read`, `rustdrive:write`, `rustdrive:admin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    Read,
    Write,
    Admin,
    /// Sharing through MCP tools (`share`, `create_share_link`, `create_file_request`; phase
    /// 4b C4). REST routes do not ask for it.
    Share,
}

impl Scope {
    pub const ALL: [Scope; 4] = [Scope::Read, Scope::Write, Scope::Admin, Scope::Share];

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "rustdrive:read",
            Scope::Write => "rustdrive:write",
            Scope::Admin => "rustdrive:admin",
            Scope::Share => "rustdrive:share",
        }
    }
}

/// Product roles (`rustdrive:<role>` after the auth adapter maps the roles-client prefix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Admin,
    Member,
    Guest,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Admin, Role::Member, Role::Guest];

    /// The role name without prefix: `admin`, `member`, `guest`.
    pub fn name(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Member => "member",
            Role::Guest => "guest",
        }
    }

    /// Guests get no personal drive (decision A12).
    pub fn has_personal_drive(self) -> bool {
        !matches!(self, Role::Guest)
    }
}

/// Product permissions (decision A4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    /// Create shared drives.
    CreateSharedDrive,
    /// Read, export and verify the audit log.
    AdminAudit,
    /// Rotate and shred keys.
    AdminKeys,
    /// List and requeue background jobs.
    AdminJobs,
    /// Create and delete groups and change their members (decision B5).
    AdminGroups,
    /// Register metadata JSON Schemas (decision C13).
    AdminMetadataSchemas,
    /// Create, change, delete and replay webhook subscriptions (phase 5 C7). Admins hold it;
    /// organizations grant it to members through `org_permissions`.
    ManageWebhooks,
    /// Upload, test and bind upload hooks (phase 5 C7).
    AdminHooks,
    /// Pin and unpin files on IPFS (phase 6 C3). Admins hold it; organizations grant it to
    /// members through `org_permissions`.
    PinIpfs,
    /// Archive files to Arweave, a permanent upload charged to tenant credits (phase 6 C3).
    ArweaveUpload,
    /// Publish, republish and unpublish a folder as a public website: the one way plaintext
    /// leaves Rustdrive (phase 6 C3).
    PublishSite,
    /// Set user storage caps and read tenant usage (quotas Q15). Admins hold it.
    AdminQuotas,
    /// Read and change retention policies (retention R3). Admins hold it; a drive's organizers do
    /// not, since a policy deletes other people's content.
    AdminRetention,
    /// Place, list and lift legal holds (retention R9). No role implies it: Pyloros grants it, to
    /// the admin role unless the organization gave it to another. It gives no access to the held
    /// content.
    AdminLegalHold,
    /// Consent to AI processing for the organization, or withdraw it (AI pipeline AI2). Admins
    /// hold it.
    AdminAi,
}

impl Permission {
    pub const ALL: [Permission; 15] = [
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
        Permission::AdminLegalHold,
        Permission::AdminAi,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Permission::CreateSharedDrive => "drive.create_shared",
            Permission::AdminAudit => "drive.admin.audit",
            Permission::AdminKeys => "drive.admin.keys",
            Permission::AdminJobs => "drive.admin.jobs",
            Permission::AdminGroups => "drive.admin.groups",
            Permission::AdminMetadataSchemas => "drive.admin.metadata_schemas",
            Permission::ManageWebhooks => "drive.webhooks.manage",
            Permission::AdminHooks => "drive.admin.hooks",
            Permission::PinIpfs => "drive.storage.pin_ipfs",
            Permission::ArweaveUpload => "drive.storage.arweave_upload",
            Permission::PublishSite => "drive.site.publish",
            Permission::AdminQuotas => "drive.admin.quotas",
            Permission::AdminRetention => "drive.admin.retention",
            Permission::AdminLegalHold => "drive.admin.legal_hold",
            Permission::AdminAi => "drive.admin.ai",
        }
    }
}

/// Install-wide permissions (tui-console K11). Deliberately not [`Permission`] variants:
/// `Permission::ALL`, which the admin role's table is taken from, can never contain them, and a route's
/// product-permission marker cannot name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InstallPermission {
    /// Read the operator API (`/v1/operator/*`): shards, placements, moves and cross-shard
    /// reports, never tenant content.
    OperatorRead,
}

impl InstallPermission {
    pub const ALL: [InstallPermission; 1] = [InstallPermission::OperatorRead];

    pub fn as_str(self) -> &'static str {
        match self {
            InstallPermission::OperatorRead => "drive.operator.read",
        }
    }
}

macro_rules! parse_by_name {
    ($ty:ty, $name:ident) => {
        impl FromStr for $ty {
            type Err = UnknownName;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                <$ty>::ALL
                    .into_iter()
                    .find(|v| v.$name() == s)
                    .ok_or_else(|| UnknownName(s.to_owned()))
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.$name())
            }
        }
    };
}

parse_by_name!(Scope, as_str);
parse_by_name!(Role, name);
parse_by_name!(Permission, as_str);
parse_by_name!(InstallPermission, as_str);

/// A scope, role or permission name this build does not know. Callers ignore unknown names.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown name `{0}`")]
pub struct UnknownName(pub String);

/// What a caller may do with a node or drive, ordered: `Read < Comment < Write < Manage`.
///
/// The four levels are the four `ReBAC` permissions of the model (decision B2), so a level is
/// also what a use case asks the `ReBAC` port for. Phase 1 rule, kept by the Postgres fallback:
/// personal drive owner ⇒ `Manage`; shared-drive organizer ⇒ `Manage`; shared-drive member ⇒
/// `Write`. No access is `None` at the port, which surfaces as 404; insufficient access surfaces
/// as 403 (decision A15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Access {
    Read,
    /// Read and comment (comments arrive in phase 3); granted by the `commenter` role.
    Comment,
    Write,
    Manage,
}

impl Access {
    /// Weakest first.
    pub const ALL: [Access; 4] = [Access::Read, Access::Comment, Access::Write, Access::Manage];

    pub fn allows(self, needed: Access) -> bool {
        self >= needed
    }

    /// The level's name, which is also its `ReBAC` permission name.
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Comment => "comment",
            Access::Write => "write",
            Access::Manage => "manage",
        }
    }
}

parse_by_name!(Access, as_str);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for s in Scope::ALL {
            assert_eq!(s.as_str().parse::<Scope>().unwrap(), s);
        }
        for r in Role::ALL {
            assert_eq!(r.name().parse::<Role>().unwrap(), r);
        }
        for p in Permission::ALL {
            assert_eq!(p.to_string().parse::<Permission>().unwrap(), p);
        }
        assert!("drive.unknown".parse::<Permission>().is_err());
        assert_eq!(
            "drive.webhooks.manage".parse::<Permission>(),
            Ok(Permission::ManageWebhooks)
        );
        assert_eq!(
            "drive.admin.hooks".parse::<Permission>(),
            Ok(Permission::AdminHooks)
        );
        for (name, permission) in [
            ("drive.storage.pin_ipfs", Permission::PinIpfs),
            ("drive.storage.arweave_upload", Permission::ArweaveUpload),
            ("drive.site.publish", Permission::PublishSite),
            ("drive.admin.quotas", Permission::AdminQuotas),
            ("drive.admin.retention", Permission::AdminRetention),
            ("drive.admin.legal_hold", Permission::AdminLegalHold),
            ("drive.admin.ai", Permission::AdminAi),
        ] {
            assert_eq!(name.parse::<Permission>(), Ok(permission));
        }
    }

    #[test]
    fn install_permissions_round_trip_and_are_no_product_permission() {
        for p in InstallPermission::ALL {
            assert_eq!(p.to_string().parse::<InstallPermission>().unwrap(), p);
            assert!(
                p.as_str().parse::<Permission>().is_err(),
                "{p} must not parse as a product permission"
            );
        }
        assert_eq!(
            "drive.operator.read".parse::<InstallPermission>(),
            Ok(InstallPermission::OperatorRead)
        );
        assert!("drive.admin.audit".parse::<InstallPermission>().is_err());
    }

    #[test]
    fn access_is_ordered() {
        assert!(Access::Manage.allows(Access::Write));
        assert!(Access::Write.allows(Access::Comment));
        assert!(Access::Comment.allows(Access::Read));
        assert!(!Access::Read.allows(Access::Comment));
        assert!(!Access::Comment.allows(Access::Write));
        assert!(!Access::Write.allows(Access::Manage));
        let mut sorted = Access::ALL;
        sorted.sort_unstable();
        assert_eq!(sorted, Access::ALL);
        for a in Access::ALL {
            assert_eq!(a.as_str().parse::<Access>().unwrap(), a);
        }
    }

    #[test]
    fn guests_have_no_personal_drive() {
        assert!(!Role::Guest.has_personal_drive());
        assert!(Role::Member.has_personal_drive());
    }
}
