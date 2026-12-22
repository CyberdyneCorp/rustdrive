//! Request authentication for the `/v1` routes, and the token of the public share-link and
//! file-request routes.

pub mod extractor;
pub mod operator;
pub mod permissions;
pub mod public_token;

pub use extractor::{Admin, Authenticated, Read, RequireScope, ScopeMarker, Write};
pub use operator::RequireOperator;
pub use permissions::{
    AdminAi, AdminAudit, AdminGroups, AdminHooks, AdminJobs, AdminKeys, AdminMetadataSchemas,
    AdminQuotas, ArweaveUpload, CreateSharedDrive, ManageWebhooks, NoPermission, PermissionMarker,
    PinIpfs, PublishSite,
};
pub use public_token::PublicToken;
