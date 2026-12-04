//! The kinds a worker runs: each kind's handler, its cluster-wide concurrency cap and its
//! maximum attempts.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::AppError;
use crate::jobs::handler::JobHandler;
use crate::jobs::singleton::SingletonTask;
use crate::ports::job_queue::KindLimit;

/// Attempts a job gets when neither its kind nor the registry sets another limit.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone)]
struct Registered {
    handler: Arc<dyn JobHandler>,
    max_running: u32,
    /// `None`: the registry's default.
    max_attempts: Option<u32>,
}

/// Per-kind limits that replace the ones set at registration (e.g. from configuration).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KindOverrides {
    pub max_running: Option<u32>,
    pub max_attempts: Option<u32>,
}

/// Job handlers by kind, plus the periodic singleton tasks. Built once at startup by the
/// binary's wiring; each stream that adds a job kind registers its handler there.
#[derive(Debug, Clone)]
pub struct JobRegistry {
    handlers: BTreeMap<String, Registered>,
    singletons: Vec<Arc<dyn SingletonTask>>,
    max_attempts: u32,
}

impl Default for JobRegistry {
    fn default() -> Self {
        Self {
            handlers: BTreeMap::new(),
            singletons: Vec::new(),
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        }
    }
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty registry whose kinds get `max_attempts` attempts unless overridden.
    pub fn with_max_attempts(max_attempts: u32) -> Result<Self, AppError> {
        Ok(Self {
            max_attempts: at_least_one("the default", "max_attempts", max_attempts)?,
            ..Self::default()
        })
    }

    /// Adds `handler`, allowing at most `max_running` jobs of its kind to run at once across
    /// all workers. A kind can be registered once.
    pub fn register(
        &mut self,
        handler: Arc<dyn JobHandler>,
        max_running: u32,
    ) -> Result<&mut Self, AppError> {
        let kind = handler.kind().to_owned();
        let max_running = at_least_one(&kind, "max_running", max_running)?;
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
                max_attempts: None,
            },
        );
        Ok(self)
    }

    /// Replaces a registered kind's limits with the ones `overrides` sets.
    pub fn override_kind(
        &mut self,
        kind: &str,
        overrides: KindOverrides,
    ) -> Result<&mut Self, AppError> {
        let registered = self
            .handlers
            .get_mut(kind)
            .ok_or_else(|| AppError::invalid(format!("job kind `{kind}` is not registered")))?;
        if let Some(n) = overrides.max_running {
            registered.max_running = at_least_one(kind, "max_running", n)?;
        }
        if let Some(n) = overrides.max_attempts {
            registered.max_attempts = Some(at_least_one(kind, "max_attempts", n)?);
        }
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

    /// Every registered kind with its limits, as a claim needs them.
    pub fn limits(&self) -> Vec<KindLimit> {
        self.handlers
            .iter()
            .map(|(kind, r)| KindLimit {
                kind: kind.clone(),
                max_running: r.max_running,
                max_attempts: r.max_attempts.unwrap_or(self.max_attempts),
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

/// A limit of zero would never run a job.
fn at_least_one(kind: &str, limit: &str, n: u32) -> Result<u32, AppError> {
    if n == 0 {
        return Err(AppError::invalid(format!(
            "job kind `{kind}`: {limit} must be at least 1"
        )));
    }
    Ok(n)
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
                max_running: 2,
                max_attempts: DEFAULT_MAX_ATTEMPTS,
            }]
        );
        assert!(registry.handler("a").is_some() && registry.handler("b").is_none());
    }

    #[test]
    fn max_attempts_default_to_the_registry_and_can_be_overridden_per_kind() {
        let mut registry = JobRegistry::with_max_attempts(7).unwrap();
        registry
            .register(Arc::new(RecordingHandler::new("a")), 1)
            .unwrap();
        registry
            .register(Arc::new(RecordingHandler::new("b")), 1)
            .unwrap();
        registry
            .override_kind(
                "b",
                KindOverrides {
                    max_running: Some(3),
                    max_attempts: Some(2),
                },
            )
            .unwrap();
        let limits: Vec<_> = registry
            .limits()
            .into_iter()
            .map(|l| (l.kind, l.max_running, l.max_attempts))
            .collect();
        assert_eq!(limits, [("a".into(), 1, 7), ("b".into(), 3, 2)]);
    }

    #[test]
    fn overrides_need_a_registered_kind_and_positive_limits() {
        assert!(JobRegistry::with_max_attempts(0).is_err());
        let mut registry = JobRegistry::new();
        registry
            .register(Arc::new(RecordingHandler::new("a")), 1)
            .unwrap();
        let zero = KindOverrides {
            max_attempts: Some(0),
            ..KindOverrides::default()
        };
        assert!(registry.override_kind("a", zero).is_err());
        let err = registry
            .override_kind("typo", KindOverrides::default())
            .unwrap_err();
        assert!(err.detail().contains("not registered"), "{err:?}");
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
