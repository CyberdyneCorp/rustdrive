//! Readiness per role (decision S10 of phase 7): which dependencies each role checks, and the
//! probes the observability listener's `/readyz` runs for every role of the process.
//!
//! | Role | Probes |
//! | --- | --- |
//! | `api`, `mcp` | `database`, `blob_store`, `identity_provider`, `kms`, `hooks`¹ |
//! | `s3`, `dav` | `database`, `blob_store`, `identity_provider`², `kms`, `hooks`¹ |
//! | `worker` | `database`, `blob_store`, `kms`, `hooks`¹, `ipfs`³ |
//! | `sites` | `database`, `blob_store`, `kms` |
//! | `hooks` | none: alive is ready |
//!
//! ¹ with `hooks.endpoint` set; reported but not gating (below). ² with `identity.issuer`
//! set. ³ with `ipfs.mode` on: added by the worker, it fails while the worker holds its IPFS
//! work back (phase 6, decision C7; `wiring::ipfs_node::HeldProbe`).
//!
//! `database` is the probe of a node with one shard. A node with several (phase 8, T13) checks
//! `catalog` and `shards` instead, which gate (the catalog is reachable; at least one shard is
//! usable), and reports each shard as `shard:<id>` without gating: one shard down or behind the
//! schema keeps the node ready while only its tenants get `shard_unavailable`
//! (`wiring::postgres::NodeShards::probes`).
//!
//! A dependency gates readiness when the role cannot serve its traffic without it: every
//! upload and download goes through the KMS, so `kms` gates every role that serves or
//! processes content. `hooks` does not: without the hooks role only uploads bound to a
//! fail-closed pre-commit hook are refused, so it is named in `/readyz` (`degraded`) and in
//! `rustdrive_ready`, and a hooks outage never takes every caller out of rotation at once.
//!
//! Each dependency is probed through one instance, shared by every role that needs it.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use rustdrive_application::ports::Kms;
use rustdrive_application::{HealthProbe, ProbeError};
use rustdrive_auth_pyloros::DiscoveryProbe;

use crate::config::Config;
use crate::roles::{Role, RoleSet};
use crate::wiring;
use crate::wiring::postgres::NodeShards;

/// What a role's readiness depends on, in report order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Dependency {
    Database,
    BlobStore,
    IdentityProvider,
    Kms,
    Hooks,
}

/// The dependencies `role` checks under `config`.
fn dependencies(role: Role, config: &Config) -> Vec<Dependency> {
    use Dependency::{BlobStore, Database, Hooks, IdentityProvider, Kms};
    let mut deps = match role {
        Role::Api | Role::Mcp => vec![Database, BlobStore, IdentityProvider, Kms],
        // Access keys and app passwords need no issuer; with one set, it is checked too.
        Role::S3 | Role::Dav if config.identity.issuer.is_some() => {
            vec![Database, BlobStore, IdentityProvider, Kms]
        }
        Role::S3 | Role::Dav | Role::Sites | Role::Worker => vec![Database, BlobStore, Kms],
        Role::Hooks => Vec::new(),
    };
    if config.hooks.endpoint.is_some() && !matches!(role, Role::Sites | Role::Hooks) {
        deps.push(Hooks);
    }
    deps
}

/// The probes of every role of one process.
#[derive(Debug, Clone)]
pub struct NodeProbes {
    by_role: BTreeMap<Role, Vec<Arc<dyn HealthProbe>>>,
}

impl NodeProbes {
    /// Builds the probes of each dependency the roles need. `shards` is `None` only for a
    /// hooks-only process, which has no dependency.
    pub fn new(
        config: &Config,
        roles: &RoleSet,
        shards: Option<&NodeShards>,
    ) -> anyhow::Result<Self> {
        let mut built: BTreeMap<Dependency, Vec<Arc<dyn HealthProbe>>> = BTreeMap::new();
        let mut by_role = BTreeMap::new();
        for role in roles.iter() {
            let mut probes = Vec::new();
            for dep in dependencies(role, config) {
                let probe = match built.entry(dep) {
                    Entry::Occupied(entry) => entry.get().clone(),
                    Entry::Vacant(entry) => entry.insert(build(dep, config, shards)?).clone(),
                };
                probes.extend(probe);
            }
            by_role.insert(role, probes);
        }
        Ok(Self { by_role })
    }

    /// Adds a probe a role builds itself (the worker's `ipfs`), before [`Self::all`] is read.
    pub fn add(&mut self, role: Role, probe: Arc<dyn HealthProbe>) {
        self.by_role.entry(role).or_default().push(probe);
    }

    /// The probes of `role`, for a role's own listener (`api`, `mcp`, `sites`).
    pub fn of(&self, role: Role) -> Vec<Arc<dyn HealthProbe>> {
        self.by_role.get(&role).cloned().unwrap_or_default()
    }

    /// Every role's probes, each dependency once: the observability listener's `/readyz`.
    pub fn all(&self) -> Vec<Arc<dyn HealthProbe>> {
        let mut all: Vec<Arc<dyn HealthProbe>> = Vec::new();
        for probe in self.by_role.values().flatten() {
            if !all.iter().any(|p| Arc::ptr_eq(p, probe)) {
                all.push(probe.clone());
            }
        }
        all
    }
}

/// The probes of `dep`: one, except the databases of a node with several shards.
fn build(
    dep: Dependency,
    config: &Config,
    shards: Option<&NodeShards>,
) -> anyhow::Result<Vec<Arc<dyn HealthProbe>>> {
    Ok(vec![match dep {
        Dependency::Database => {
            let shards = shards.context("a role that checks the database runs without one")?;
            return Ok(shards.probes());
        }
        Dependency::BlobStore => Arc::new(wiring::blob::blob_store(config)?),
        Dependency::IdentityProvider => {
            let issuer = config.identity.issuer.as_deref().unwrap_or_default();
            Arc::new(DiscoveryProbe::new(issuer).context("identity probe")?)
        }
        Dependency::Kms => Arc::new(KmsProbe(wiring::kms::kms(config))),
        Dependency::Hooks => Arc::new(HooksProbe {
            endpoint: config.hooks.endpoint.clone().unwrap_or_default(),
        }),
    }])
}

/// `kms`: asks the KMS for random bytes, which every backend serves and the documented Vault
/// policy allows (`transit/random/*`). An unusable KMS configuration fails it.
#[derive(Debug)]
struct KmsProbe(Arc<dyn Kms>);

#[async_trait]
impl HealthProbe for KmsProbe {
    fn name(&self) -> &'static str {
        "kms"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        self.0
            .random(16)
            .await
            .map(drop)
            .map_err(|e| ProbeError(e.to_string()))
    }
}

/// How long the `hooks` probe waits for a connection.
const HOOKS_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// `hooks`: the hooks role at `hooks.endpoint` accepts a connection. It sends nothing, so it
/// never runs or validates a component, and it does not gate readiness (module docs).
#[derive(Debug)]
struct HooksProbe {
    endpoint: String,
}

#[async_trait]
impl HealthProbe for HooksProbe {
    fn name(&self) -> &'static str {
        "hooks"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        let connect = tokio::net::TcpStream::connect(&self.endpoint);
        match tokio::time::timeout(HOOKS_CONNECT_TIMEOUT, connect).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(ProbeError(format!("connect to the hooks role: {err}"))),
            Err(_) => Err(ProbeError("connecting to the hooks role timed out".into())),
        }
    }

    fn gates_readiness(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;
    use crate::wiring::postgres::ExpectedIdentity;

    fn lazy_shards() -> NodeShards {
        let mut config = Config::default();
        config.database.url = Some(SecretString::from("postgres://u:p@127.0.0.1:1/none"));
        NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap()
    }

    fn names(probes: &[Arc<dyn HealthProbe>]) -> Vec<&'static str> {
        probes.iter().map(|p| p.name()).collect()
    }

    fn roles(list: &str) -> RoleSet {
        list.parse().unwrap()
    }

    fn node(config: &Config, list: &str) -> NodeProbes {
        NodeProbes::new(config, &roles(list), Some(&lazy_shards())).unwrap()
    }

    /// Endpoints that answer nothing: probes are built, never run.
    fn configured() -> Config {
        let mut config = Config::default();
        config.identity.issuer = Some("http://127.0.0.1:1".into());
        config.blob.endpoint = Some("https://127.0.0.1:1".into());
        config
    }

    #[tokio::test]
    async fn each_role_checks_its_own_dependencies() {
        let config = configured();
        let probes = node(&config, "api,s3,dav,mcp,sites,worker,hooks");
        let request = ["database", "blob_store", "identity_provider", "kms"];
        for role in [Role::Api, Role::S3, Role::Dav, Role::Mcp] {
            assert_eq!(names(&probes.of(role)), request, "{role}");
        }
        // Content is encrypted: every role that serves or processes it checks the KMS.
        let content = ["database", "blob_store", "kms"];
        assert_eq!(names(&probes.of(Role::Worker)), content);
        assert_eq!(names(&probes.of(Role::Sites)), content);
        assert!(probes.of(Role::Hooks).is_empty());
        assert!(probes.all().iter().all(|p| p.gates_readiness()));

        // Without an issuer the protocol gateways do not check one.
        let mut config = configured();
        config.identity.issuer = None;
        let probes = node(&config, "s3,dav");
        assert_eq!(names(&probes.of(Role::S3)), content);
        assert_eq!(names(&probes.of(Role::Dav)), content);
    }

    #[tokio::test]
    async fn the_observability_listener_checks_each_dependency_once() {
        let probes = node(&configured(), "api,s3,worker");
        assert_eq!(
            names(&probes.all()),
            ["database", "blob_store", "identity_provider", "kms"]
        );
        let api = probes.of(Role::Api);
        let s3 = probes.of(Role::S3);
        assert!(Arc::ptr_eq(&api[0], &s3[0]), "one probe per dependency");
    }

    /// A hooks outage must not take every caller out of rotation: `hooks` is reported only.
    #[tokio::test]
    async fn hook_callers_report_the_hooks_role_without_gating_on_it() {
        let mut config = configured();
        config.hooks.endpoint = Some("127.0.0.1:1".into());
        config.hooks.token = Some(SecretString::from("t".repeat(32)));
        let probes = node(&config, "api,sites,worker");
        assert_eq!(
            names(&probes.of(Role::Api)),
            [
                "database",
                "blob_store",
                "identity_provider",
                "kms",
                "hooks"
            ]
        );
        assert_eq!(
            names(&probes.of(Role::Worker)),
            ["database", "blob_store", "kms", "hooks"]
        );
        assert_eq!(
            names(&probes.of(Role::Sites)),
            ["database", "blob_store", "kms"]
        );
        let hooks = probes.of(Role::Api).pop().unwrap();
        assert!(!hooks.gates_readiness());
    }

    #[tokio::test]
    async fn a_role_adds_its_own_probe_to_the_observability_listener() {
        let mut probes = node(&configured(), "api,worker");
        let extra: Arc<dyn HealthProbe> = Arc::new(HooksProbe {
            endpoint: "127.0.0.1:1".into(),
        });
        probes.add(Role::Worker, extra.clone());
        assert!(
            probes
                .of(Role::Worker)
                .iter()
                .any(|p| Arc::ptr_eq(p, &extra))
        );
        assert!(!probes.of(Role::Api).iter().any(|p| Arc::ptr_eq(p, &extra)));
        assert_eq!(names(&probes.all()).last(), Some(&"hooks"));
    }

    #[tokio::test]
    async fn a_hooks_only_process_needs_no_database() {
        let probes = NodeProbes::new(&configured(), &roles("hooks"), None).unwrap();
        assert!(probes.all().is_empty());
        let err = NodeProbes::new(&configured(), &roles("worker"), None).unwrap_err();
        assert!(err.to_string().contains("database"), "{err}");
    }

    #[tokio::test]
    async fn the_hooks_probe_needs_a_listening_hooks_role() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let probe = HooksProbe {
            endpoint: endpoint.clone(),
        };
        probe.check().await.unwrap();
        drop(listener);
        let err = probe.check().await.unwrap_err();
        assert!(err.0.contains("hooks role"), "{err}");
    }

    #[tokio::test]
    async fn the_kms_probe_fails_on_an_unusable_kms() {
        let probe = KmsProbe(wiring::kms::kms(&Config::default()));
        assert!(probe.check().await.is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        rustdrive_kms::LocalFileKms::generate(&path).unwrap();
        let mut config = Config::default();
        config.kms.local_key_file = Some(path);
        KmsProbe(wiring::kms::kms(&config)).check().await.unwrap();
    }
}
