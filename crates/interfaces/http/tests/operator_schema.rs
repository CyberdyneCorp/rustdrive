//! The operator answers' fields are an allowlist (tui-console K14): every schema reachable from
//! a `/v1/operator/*` operation is listed here with its exact properties, each of them an
//! identifier, count, size, epoch, state, step, timestamp or generated reason. A new field
//! fails this test until it is added here on purpose.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// Schema name → its properties.
const ALLOWLIST: &[(&str, &[&str])] = &[
    (
        "OperatorOverview",
        &[
            "generatedAt",
            "shards",
            "tenants",
            "moves",
            "jobs",
            "audit",
            "usage",
            "node",
            "shardsFailed",
        ],
    ),
    (
        "ShardCounts",
        &["active", "draining", "retired", "ready", "unready"],
    ),
    ("TenantCounts", &["provisioning", "active", "moving"]),
    ("MoveCounts", &["unfinished", "byStep"]),
    (
        "JobTotals",
        &["queued", "running", "dead", "oldestDueSeconds"],
    ),
    ("AuditTotals", &["failed", "neverVerified"]),
    ("UsageTotals", &["bytes", "blobs", "quotaBytes"]),
    (
        "NodeFigures",
        &[
            "version",
            "roles",
            "startedAt",
            "uploadBytes",
            "downloadBytes",
        ],
    ),
    ("ShardFailed", &["shard", "reason"]),
    ("OperatorShardList", &["generatedAt", "shards"]),
    (
        "OperatorShard",
        &[
            "id",
            "state",
            "acceptsTenants",
            "weight",
            "tenants",
            "ready",
            "reason",
        ],
    ),
    (
        "OperatorTenantPage",
        &["generatedAt", "tenants", "nextPageToken", "shardsFailed"],
    ),
    (
        "OperatorTenant",
        &[
            "tenantId",
            "orgId",
            "shard",
            "epoch",
            "state",
            "bytes",
            "blobs",
            "quotaBytes",
            "routingKeys",
        ],
    ),
    (
        "RoutingKeyCounts",
        &["shareLink", "fileRequest", "accessKey", "siteSlug"],
    ),
    (
        "OperatorTenantDetail",
        &[
            "generatedAt",
            "tenantId",
            "orgId",
            "shortId",
            "shard",
            "epoch",
            "state",
            "bytes",
            "blobs",
            "quotaBytes",
            "audit",
            "moves",
            "shardsFailed",
        ],
    ),
    (
        "OperatorAuditState",
        &[
            "headSeq",
            "verifiedSeq",
            "verifiedAt",
            "status",
            "failedSeq",
        ],
    ),
    (
        "OperatorMovePage",
        &["generatedAt", "moves", "nextPageToken"],
    ),
    (
        "OperatorMove",
        &[
            "id",
            "tenantId",
            "orgId",
            "from",
            "to",
            "mode",
            "verifyMode",
            "step",
            "steps",
            "stepIndex",
            "startedAt",
            "stepStartedAt",
            "finishedAt",
            "fenceAttempts",
            "estimateSeconds",
            "abortRequested",
            "error",
        ],
    ),
    (
        "OperatorMoveDetail",
        &[
            "generatedAt",
            "move",
            "fencedAt",
            "force",
            "leaseHeld",
            "startedBy",
            "verification",
            "syncRestarts",
            "pass1Chunks",
        ],
    ),
    ("VerificationSummary", &["tablesChecked", "tablesDiffering"]),
    (
        "OperatorUsage",
        &["generatedAt", "shards", "top", "shardsFailed"],
    ),
    ("ShardUsage", &["shard", "bytes", "blobs", "tenants"]),
    (
        "TopTenant",
        &["tenantId", "orgId", "shard", "bytes", "blobs", "quotaBytes"],
    ),
    ("OperatorJobs", &["generatedAt", "rows", "shardsFailed"]),
    (
        "ShardJobs",
        &[
            "shard",
            "kind",
            "queued",
            "running",
            "dead",
            "oldestDueSeconds",
        ],
    ),
];

/// Every `#/components/schemas/<name>` under `value`.
fn refs(value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get("$ref")
                && let Some(name) = r.strip_prefix("#/components/schemas/")
            {
                out.insert(name.to_owned());
            }
            map.values().for_each(|v| refs(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| refs(v, out)),
        _ => {}
    }
}

/// The schemas the operator operations' answers reach, transitively. `Problem`, the shared
/// error body of every route, is not an operator answer.
fn reachable(doc: &Value) -> BTreeSet<String> {
    let mut todo = BTreeSet::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        if path.starts_with("/v1/operator") {
            refs(item, &mut todo);
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(name) = todo.pop_first() {
        if name != "Problem" && seen.insert(name.clone()) {
            refs(&doc["components"]["schemas"][&name], &mut todo);
        }
    }
    seen
}

#[test]
fn operator_answers_hold_allowlisted_fields_only() {
    let doc: Value = serde_json::from_str(&rustdrive_http::openapi_json()).unwrap();
    let allow: BTreeMap<&str, &[&str]> = ALLOWLIST.iter().copied().collect();
    let reached = reachable(&doc);
    assert!(reached.contains("OperatorOverview"), "{reached:?}");
    for name in &reached {
        let listed = allow
            .get(name.as_str())
            .unwrap_or_else(|| panic!("schema {name} is not in the operator allowlist"));
        let schema = &doc["components"]["schemas"][name];
        let props: BTreeSet<&str> = schema["properties"]
            .as_object()
            .map(|p| p.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let listed: BTreeSet<&str> = listed.iter().copied().collect();
        let extra: Vec<_> = props.difference(&listed).collect();
        assert!(
            extra.is_empty(),
            "{name} has fields outside the allowlist: {extra:?}"
        );
    }
}

#[test]
fn every_operator_operation_is_a_get_needing_the_admin_scope() {
    let doc: Value = serde_json::from_str(&rustdrive_http::openapi_json()).unwrap();
    let paths: Vec<_> = doc["paths"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(p, _)| p.starts_with("/v1/operator"))
        .collect();
    assert_eq!(paths.len(), 8);
    for (path, item) in paths {
        let methods: Vec<&String> = item.as_object().unwrap().keys().collect();
        assert_eq!(methods, ["get"], "{path}");
        assert_eq!(item["get"]["tags"][0], "operator", "{path}");
        assert_eq!(
            item["get"]["security"][0]["bearer"][0], "rustdrive:admin",
            "{path}"
        );
    }
}
