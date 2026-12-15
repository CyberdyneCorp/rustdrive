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
            "logicalBytes",
            "limitBytes",
            "plan",
            "planStatus",
            "level",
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
            "logicalBytes",
            "limitBytes",
            "plan",
            "planStatus",
            "level",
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
        &[
            "tenantId",
            "orgId",
            "shard",
            "bytes",
            "blobs",
            "quotaBytes",
            "logicalBytes",
            "limitBytes",
            "plan",
            "planStatus",
            "level",
        ],
    ),
    // Quotas (Q15, Q17): a plan is an installation's configured name, never tenant content.
    ("PlanStatus", &[]),
    (
        "OperatorUsageSnapshotPage",
        &["generatedAt", "snapshots", "nextPageToken", "shardsFailed"],
    ),
    (
        "OperatorUsageSnapshot",
        &[
            "orgId",
            "tenantId",
            "shard",
            "day",
            "usedBytes",
            "peakBytes",
            "pendingBytes",
            "physicalBytes",
            "versions",
            "plan",
            "limitBytes",
            "takenAt",
        ],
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

/// The map-valued fields (`additionalProperties`) an operator answer may carry, as
/// `Schema.field`: a map's keys are data too, so each one is listed here on purpose.
const MAP_FIELDS: &[&str] = &["MoveCounts.byStep"];

/// Fields that the property comparison above cannot see: an inline object (nested
/// `properties`), a map (`additionalProperties`) not in [`MAP_FIELDS`], or a composition
/// (`allOf`/`anyOf`/`oneOf`) that is more than an enum or a nullable reference.
fn hidden_fields(name: &str, schema: &Value) -> Vec<String> {
    let mut found = Vec::new();
    if schema.get("allOf").is_some() || schema.get("anyOf").is_some() {
        found.push(format!("{name}: a composed schema"));
    }
    if let Some(variants) = schema["oneOf"].as_array()
        && variants.iter().any(|v| v.get("properties").is_some())
    {
        found.push(format!("{name}: a oneOf of objects"));
    }
    if let Some(props) = schema["properties"].as_object() {
        for (field, value) in props {
            nested(&format!("{name}.{field}"), value, &mut found);
        }
    }
    found
}

/// Inline objects and unlisted maps anywhere inside the field `at`.
fn nested(at: &str, value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if map.contains_key("properties") {
                found.push(format!("{at}: an inline object"));
            }
            let is_map = map
                .get("additionalProperties")
                .is_some_and(|v| v != &Value::Bool(false));
            if is_map && !MAP_FIELDS.contains(&at) {
                found.push(format!("{at}: a map not in MAP_FIELDS"));
            }
            map.values().for_each(|v| nested(at, v, found));
        }
        Value::Array(items) => items.iter().for_each(|v| nested(at, v, found)),
        _ => {}
    }
}

#[test]
fn operator_answers_hide_no_fields_in_nested_shapes() {
    let doc: Value = serde_json::from_str(&rustdrive_http::openapi_json()).unwrap();
    let hidden: Vec<String> = reachable(&doc)
        .iter()
        .flat_map(|name| hidden_fields(name, &doc["components"]["schemas"][name]))
        .collect();
    assert!(hidden.is_empty(), "{hidden:#?}");
}

#[test]
fn nested_shapes_are_caught() {
    let inline = serde_json::json!({
        "properties": {"a": {"type": "object", "properties": {"name": {"type": "string"}}}}
    });
    assert_eq!(hidden_fields("S", &inline), ["S.a: an inline object"]);
    let map = serde_json::json!({
        "properties": {"m": {"type": "object", "additionalProperties": {"type": "integer"}}}
    });
    assert_eq!(hidden_fields("S", &map), ["S.m: a map not in MAP_FIELDS"]);
    let composed = serde_json::json!({"allOf": [{"$ref": "#/components/schemas/X"}]});
    assert_eq!(hidden_fields("S", &composed), ["S: a composed schema"]);
    let listed = serde_json::json!({
        "properties": {"byStep": {"type": "object", "additionalProperties": {"type": "integer"}}}
    });
    assert_eq!(hidden_fields("MoveCounts", &listed), Vec::<String>::new());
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
    assert_eq!(paths.len(), 9);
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
