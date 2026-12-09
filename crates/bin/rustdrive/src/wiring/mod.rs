//! Builds the ports from configuration: one file per adapter (streams.md section 1).
//!
//! Ports whose adapter has not landed yet are wired to a placeholder in their file that
//! answers 503 `unavailable`. The stream that delivers the adapter replaces the placeholder in
//! that one file.

pub mod audit;
pub mod auth;
pub mod authz;
pub mod blob;
pub mod conventions;
pub mod event_bus;
pub mod jobs;
pub mod kms;
pub mod mcp;
pub mod outbox;
pub mod postgres;
pub mod rate_limiter;
pub mod virus_scan;
// Phase 4a.
pub mod credentials;
// Phase 5.
pub mod egress;
pub mod hooks;
pub mod webhooks;
// Phase 6: each stream fills its own file (streams.md section 2.1).
pub mod anchoring;
pub mod arweave;
pub mod ipfs;
pub mod ipfs_node;
pub mod publishing;
pub mod sites;
// Phase 7: placeholders each wave-2 stream fills in its own file (streams.md section 2.1).
pub mod audit_verify;
pub mod blob_gc;
pub mod replica;

use std::sync::Arc;

use rustdrive_application::Services;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::metadata_schemas::JsonSchemaValidator;
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_http::AppState;
use rustdrive_postgres::Database;

use crate::config::Config;

/// The `/v1` routes' state: every port the use cases need, plus the request authenticator.
pub fn app_state(
    config: &Config,
    db: &Database,
    blobs: Arc<dyn BlobStore>,
) -> anyhow::Result<AppState> {
    let services = services(config, db, blobs)?;
    let tenants = Provisioner::new(&services, KmsKeyId(config.kms.key_id.clone()));
    Ok(AppState {
        auth: auth::authenticator(config, Arc::new(tenants)),
        services: Arc::new(services),
    })
}

/// Every port the use cases need: the request roles' state, and job handlers that run use
/// cases (`hook.post_commit`).
pub fn services(
    config: &Config,
    db: &Database,
    blobs: Arc<dyn BlobStore>,
) -> anyhow::Result<Services> {
    let kms = kms::kms(config);
    let uow = postgres::unit_of_work(db);
    let graph = authz::graph(config, db)?;
    Ok(Services {
        authz: authz::authz(db, uow.clone(), graph.clone()),
        uow,
        blobs,
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: audit::audit_log(config),
        hooks: hooks::hook_runner(config),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: outbox::relationships(config, db, graph),
        rate_limiter: rate_limiter::rate_limiter(db),
        search: postgres::search_index(db),
        schemas: Arc::new(JsonSchemaValidator::new()),
        settings: config.app_settings(),
    })
}

/// The 503 the placeholders answer with when their settings are unusable.
fn unavailable_in_build(port: &'static str) -> rustdrive_application::AppError {
    rustdrive_application::AppError::unavailable(format!("{port} is not available in this build"))
}
