//! Request authentication for the `/v1` routes.

pub mod extractor;
pub mod permissions;

pub use extractor::{Admin, Authenticated, Read, RequireScope, ScopeMarker, Write};
pub use permissions::{
    AdminAudit, AdminJobs, AdminKeys, CreateSharedDrive, NoPermission, PermissionMarker,
};
