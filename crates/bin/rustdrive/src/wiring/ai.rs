//! The worker's `ai.process` job and `ai.sweep` (change `ai-metadata-pipeline`, AI3, AI15): one
//! file at a time per shard by default (`jobs.kinds."ai.process".max_running`). While `ai.enabled`
//! is off the kind stays registered as pending, so nothing queued earlier is lost; the sweep runs
//! all the same, because withdrawn insights are deleted with the feature off too.

use std::sync::{Arc, LazyLock};

use rustdrive_ai_gateway::HttpModelGateway;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::insights::metrics;
use rustdrive_application::jobs::{JobHandler, JobRegistry, PendingJob};
use rustdrive_application::ports::ThumbnailRenderer;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::ai::{
    AI_KIND, AiProcessJob, AiSweep, Breaker, GuardedGateway, MAX_RUNNING,
};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Shared by every shard this node serves: they send to the same gateway.
static BREAKER: LazyLock<Arc<Breaker>> = LazyLock::new(Arc::default);

pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    metrics::register_metrics();
    registry.register_singleton(Arc::new(AiSweep::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
        Arc::new(UuidV7Ids),
        crate::thumbnails::with_decoder(config.app_settings(), config).ai,
    )))?;
    let handler: Arc<dyn JobHandler> = match job(config, db)? {
        Some(job) => {
            metrics::set_gateway_up(true);
            Arc::new(job)
        }
        None => Arc::new(PendingJob::new(AI_KIND)),
    };
    registry.register(handler, MAX_RUNNING)?;
    Ok(())
}

/// The job; `None` while the feature is off.
fn job(config: &Config, db: &Database) -> anyhow::Result<Option<AiProcessJob>> {
    let settings = config.app_settings().ai;
    let (Some(gateway), Some(provider)) = (config.ai.gateway_settings(), settings.provider) else {
        return Ok(None);
    };
    let clock = Arc::new(SystemClock);
    let gateway = Arc::new(HttpModelGateway::new(&gateway)?);
    let renderer = crate::thumbnails::picture_renderer(config);
    let uow = super::postgres::unit_of_work(db);
    Ok(Some(AiProcessJob {
        // Without the API's decision cache, as for webhook deliveries: asked before every request.
        authz: super::authz::authz(db, uow.clone(), super::authz::rebac(config)?),
        uow,
        store: Arc::new(super::blob::blob_store(config)?),
        keys: ContentKeys::new(super::kms::kms(config)),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Ids),
        gateway: GuardedGateway::new(gateway, BREAKER.clone(), clock),
        renderer: renderer.map(|r| r as Arc<dyn ThumbnailRenderer>),
        provider,
        max_text_bytes: usize::try_from(settings.max_text_bytes)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The handler sends when the feature is on; otherwise the kind is pending. Either way it
    /// runs one at a time, and the sweep is there.
    #[tokio::test]
    async fn the_kind_and_the_sweep_are_registered_with_the_feature_on_or_off() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        for enabled in [true, false] {
            let mut config = Config::default();
            config.ai.enabled = enabled;
            config.ai.base_url = Some("https://llm.example.com/v1".into());
            config.ai.api_key = Some("sk-not-a-real-key".into());
            config.ai.provider_id = Some("example".into());
            config.ai.provider_notice = Some("Keeps nothing.".into());
            let models = &mut config.ai.models;
            for model in [&mut models.chat, &mut models.vision, &mut models.ocr] {
                *model = Some("a-model".into());
            }
            // The sending handler builds a blob store, which needs a valid endpoint.
            config.blob.endpoint = Some("https://127.0.0.1:1".into());
            let mut registry = JobRegistry::new();
            register(&mut registry, &config, &db).unwrap();
            let handler = registry.handler(AI_KIND).expect("registered");
            let sends = format!("{handler:?}").starts_with("AiProcessJob");
            assert_eq!(sends, enabled, "{handler:?}");
            let limits = registry.limits();
            let limit = limits.iter().find(|l| l.kind == AI_KIND).unwrap();
            assert_eq!(limit.max_running, 1);
            let singletons = registry.singletons();
            assert!(singletons.iter().any(|t| t.name() == AiSweep::NAME));
        }
    }
}
