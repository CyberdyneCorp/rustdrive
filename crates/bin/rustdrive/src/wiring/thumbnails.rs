//! The worker's `thumbnail` job (change `thumbnails-previews`, TH5, TH13): the embedded decoder
//! under the `thumbnails.*` limits, two decodes at once per shard by default
//! (`jobs.kinds.thumbnail.max_running`). Without a decoder (off, or a build without the module)
//! the kind stays registered as pending, so `jobs.kinds.thumbnail` remains valid and nothing
//! queued earlier is lost.

use std::sync::Arc;

use rustdrive_application::content::ContentKeys;
use rustdrive_application::jobs::{JobRegistry, PendingJob};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::thumbnails::metrics;
use rustdrive_application::usecases::thumbnails::{MAX_RUNNING, THUMBNAIL_KIND, ThumbnailJob};
use rustdrive_postgres::Database;

use crate::config::Config;

pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    metrics::register_worker_metrics();
    let Some(renderer) = crate::thumbnails::renderer(config) else {
        registry.register(Arc::new(PendingJob::new(THUMBNAIL_KIND)), MAX_RUNNING)?;
        return Ok(());
    };
    let job = ThumbnailJob::new(
        super::postgres::unit_of_work(db),
        Arc::new(super::blob::blob_store(config)?),
        ContentKeys::new(super::kms::kms(config)),
        renderer,
        Arc::new(SystemClock),
        Arc::new(UuidV7Ids),
    );
    registry.register(Arc::new(job), MAX_RUNNING)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The handler decodes when thumbnails are on and the build embeds the module; otherwise the
    /// kind is pending. Either way it runs two at a time.
    #[tokio::test]
    async fn the_kind_is_registered_with_or_without_a_decoder() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let embedded = rustdrive_thumbnails_wasmtime::embedded_module().is_some();
        for enabled in [true, false] {
            let mut config = Config::default();
            config.thumbnails.enabled = enabled;
            // The decoding handler builds a blob store, which needs a valid endpoint.
            config.blob.endpoint = Some("https://127.0.0.1:1".into());
            let mut registry = JobRegistry::new();
            register(&mut registry, &config, &db).unwrap();
            let handler = registry.handler(THUMBNAIL_KIND).expect("registered");
            let decodes = format!("{handler:?}").starts_with("ThumbnailJob");
            assert_eq!(decodes, enabled && embedded, "{handler:?}");
            let limits = registry.limits();
            let limit = limits.iter().find(|l| l.kind == THUMBNAIL_KIND).unwrap();
            assert_eq!(limit.max_running, 2);
        }
    }
}
