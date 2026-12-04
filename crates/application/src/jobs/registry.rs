//! The kinds a worker runs: each kind's handler and its cluster-wide concurrency cap.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::AppError;
use crate::jobs::handler::JobHandler;
use crate::jobs::singleton::SingletonTask;
use crate::ports::job_queue::KindLimit;

#[derive(Debug, Clone)]
struct Registered {
    handler: Arc<dyn JobHandler>,
    max_running: u32,
}

/// Job handlers by kind, plus the periodic singleton tasks. Built once at startup by the
/// binary's wiring; each stream that adds a job kind registers its handler there.
#[derive(Debug, Clone, Default)]
pub struct JobRegistry {
    handlers: BTreeMap<String, Registered>,
    singletons: Vec<Arc<dyn SingletonTask>>,
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `handler`, allowing at most `max_running` jobs of its kind to run at once across
    /// all workers. A kind can be registered once.
    pub fn register(
        &mut self,
        handler: Arc<dyn JobHandler>,
        max_running: u32,
    ) -> Result<&mut Self, AppError> {
        let kind = handler.kind().to_owned();
        if max_running == 0 {
            return Err(AppError::invalid(format!(
                "job kind `{kind}` needs a concurrency limit of at least 1"
            )));
        }
        if self.handlers.contains_key(&kind) {
            return Err(AppError::invalid(format!(
                "job kind `{kind}` is registered twice"
            )));
        }
        self.handlers.insert(
            kind,
            Registered {
                handler,
                max_running,
            },
        );
        Ok(self)
    }

    /// Adds a periodic task that runs on one worker node at a time. Names must be unique.
    pub fn register_singleton(
        &mut self,
        task: Arc<dyn SingletonTask>,
    ) -> Result<&mut Self, AppError> {
        if self.singletons.iter().any(|t| t.name() == task.name()) {
            return Err(AppError::invalid(format!(
                "singleton `{}` is registered twice",
                task.name()
            )));
        }
        self.singletons.push(task);
        Ok(self)
    }

    pub fn handler(&self, kind: &str) -> Option<&Arc<dyn JobHandler>> {
        self.handlers.get(kind).map(|r| &r.handler)
    }

    /// Every registered kind with its cap, as a claim needs them.
    pub fn limits(&self) -> Vec<KindLimit> {
        self.handlers
            .iter()
            .map(|(kind, r)| KindLimit {
                kind: kind.clone(),
                max_running: r.max_running,
            })
            .collect()
    }

    pub fn singletons(&self) -> &[Arc<dyn SingletonTask>] {
        &self.singletons
    }

    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty() && self.singletons.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::testing::{NoopTask, RecordingHandler};

    #[test]
    fn kinds_are_unique_and_carry_their_cap() {
        let mut registry = JobRegistry::new();
        registry
            .register(Arc::new(RecordingHandler::new("a")), 2)
            .unwrap();
        let err = registry
            .register(Arc::new(RecordingHandler::new("a")), 1)
            .unwrap_err();
        assert!(err.detail().contains("twice"), "{err:?}");
        assert!(
            registry
                .register(Arc::new(RecordingHandler::new("b")), 0)
                .is_err(),
            "a cap of zero would never run"
        );
        assert_eq!(
            registry.limits(),
            vec![KindLimit {
                kind: "a".into(),
                max_running: 2
            }]
        );
        assert!(registry.handler("a").is_some() && registry.handler("b").is_none());
    }

    #[test]
    fn singleton_names_are_unique() {
        let mut registry = JobRegistry::new();
        registry
            .register_singleton(Arc::new(NoopTask("purge")))
            .unwrap();
        assert!(
            registry
                .register_singleton(Arc::new(NoopTask("purge")))
                .is_err()
        );
        assert_eq!(registry.singletons().len(), 1);
        assert!(!registry.is_empty());
    }
}
