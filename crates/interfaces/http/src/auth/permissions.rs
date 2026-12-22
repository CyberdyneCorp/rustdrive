//! Type-level product permissions for [`super::RequireScope`]'s second parameter.

use rustdrive_domain::Permission;

/// A permission a route requires, or none.
pub trait PermissionMarker: Send + Sync + 'static {
    const PERMISSION: Option<Permission>;
}

macro_rules! permission_marker {
    ($(#[$doc:meta])* $name:ident => $value:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy)]
        pub struct $name;

        impl PermissionMarker for $name {
            const PERMISSION: Option<Permission> = $value;
        }
    };
}

permission_marker!(
    /// No product permission beyond the scope.
    NoPermission => None
);
permission_marker!(
    /// `drive.create_shared`.
    CreateSharedDrive => Some(Permission::CreateSharedDrive)
);
permission_marker!(
    /// `drive.admin.audit`.
    AdminAudit => Some(Permission::AdminAudit)
);
permission_marker!(
    /// `drive.admin.keys`.
    AdminKeys => Some(Permission::AdminKeys)
);
permission_marker!(
    /// `drive.admin.jobs`.
    AdminJobs => Some(Permission::AdminJobs)
);
permission_marker!(
    /// `drive.admin.groups`.
    AdminGroups => Some(Permission::AdminGroups)
);
permission_marker!(
    /// `drive.admin.metadata_schemas`.
    AdminMetadataSchemas => Some(Permission::AdminMetadataSchemas)
);
permission_marker!(
    /// `drive.admin.quotas` (quotas).
    AdminQuotas => Some(Permission::AdminQuotas)
);
permission_marker!(
    /// `drive.admin.ai` (AI insights).
    AdminAi => Some(Permission::AdminAi)
);
permission_marker!(
    /// `drive.webhooks.manage` (phase 5).
    ManageWebhooks => Some(Permission::ManageWebhooks)
);
permission_marker!(
    /// `drive.admin.hooks` (phase 5).
    AdminHooks => Some(Permission::AdminHooks)
);
permission_marker!(
    /// `drive.storage.pin_ipfs` (phase 6).
    PinIpfs => Some(Permission::PinIpfs)
);
permission_marker!(
    /// `drive.storage.arweave_upload` (phase 6).
    ArweaveUpload => Some(Permission::ArweaveUpload)
);
permission_marker!(
    /// `drive.site.publish` (phase 6).
    PublishSite => Some(Permission::PublishSite)
);
