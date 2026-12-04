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
pub mod outbox;
pub mod postgres;

use std::sync::Arc;

use rustdrive_application::Services;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::hook_runner::AcceptAll;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_http::AppState;
use rustdrive_postgres::Database;

use crate::config::Config;

/// The `/v1` routes' state: every port the use cases need, plus the request authenticator.
pub fn app_state(config: &Config, db: &Database, blobs: Arc<dyn BlobStore>) -> AppState {
    let kms = kms::kms(config);
    let services = Services {
        uow: postgres::unit_of_work(db),
        authz: authz::authz(db),
        blobs,
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: audit::audit_log(config),
        hooks: Arc::new(AcceptAll),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: outbox::relationships(config, db),
        settings: config.app_settings(),
    };
    let tenants = Provisioner::new(&services, KmsKeyId(config.kms.key_id.clone()));
    AppState {
        auth: auth::authenticator(config, Arc::new(tenants)),
        services: Arc::new(services),
    }
}

/// The error placeholders answer with.
fn not_wired(port: &'static str) -> rustdrive_application::AppError {
    rustdrive_application::AppError::unavailable(format!("{port} is not available in this build"))
}
