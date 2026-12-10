"""Tests for scripts/check_metrics_contract.py: python3 -m unittest discover -s scripts

Needs PyYAML (ops-early.yml installs it); skipped without it.
"""

from __future__ import annotations

import copy
import io
import json
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

try:
    import yaml
except ImportError:
    raise unittest.SkipTest("PyYAML is not installed")

from check_metrics_contract import DEFAULT_CONTRACT, contract_errors, main

# Decision S12's names (streams.md section 0.2): the contract must list every one.
S12_NAMES = {
    "rustdrive_http_requests_total",
    "rustdrive_http_request_duration_seconds",
    "rustdrive_upload_bytes_total",
    "rustdrive_download_bytes_total",
    "rustdrive_jobs_ready",
    "rustdrive_jobs_oldest_ready_seconds",
    "rustdrive_jobs_running",
    "rustdrive_jobs_dead",
    "rustdrive_jobs_finished_total",
    "rustdrive_authz_check_duration_seconds",
    "rustdrive_authz_cache_requests_total",
    "rustdrive_sse_streams",
    "rustdrive_webhook_deliveries_total",
    "rustdrive_webhook_auto_disabled_total",
    "rustdrive_hook_runs_total",
    "rustdrive_hook_run_duration_seconds",
    "rustdrive_hook_fuel_consumed_total",
    "rustdrive_hook_unavailable_total",
    "rustdrive_singleton_held",
    "rustdrive_gc_candidates",
    "rustdrive_gc_deleted_total",
    "rustdrive_gc_reclaimed_bytes_total",
    "rustdrive_gc_revived_total",
    "rustdrive_gc_held_total",
    "rustdrive_gc_orphans_deleted_total",
    "rustdrive_gc_missing_objects",
    "rustdrive_gc_dry_run_bytes",
    "rustdrive_db_pool_connections",
    "rustdrive_ready",
    "rustdrive_audit_verify_failures_total",
    "rustdrive_replica_reads_total",
}

# Decision S12's label sets: a later edit that drops or renames a label must fail.
S12_LABELS = {
    "rustdrive_http_requests_total": ["role", "route", "method", "status_class"],
    "rustdrive_http_request_duration_seconds": ["role", "route", "method"],
    "rustdrive_upload_bytes_total": ["interface"],
    "rustdrive_download_bytes_total": ["interface"],
    "rustdrive_jobs_ready": ["kind"],
    "rustdrive_jobs_oldest_ready_seconds": ["kind"],
    "rustdrive_jobs_running": ["kind"],
    "rustdrive_jobs_dead": ["kind"],
    "rustdrive_jobs_finished_total": ["kind", "outcome"],
    "rustdrive_authz_check_duration_seconds": ["backend"],
    "rustdrive_authz_cache_requests_total": ["result"],
    "rustdrive_sse_streams": [],
    "rustdrive_webhook_deliveries_total": ["outcome"],
    "rustdrive_webhook_auto_disabled_total": [],
    "rustdrive_singleton_held": ["task"],
    "rustdrive_gc_held_total": ["source"],
    "rustdrive_db_pool_connections": ["pool", "state"],
    "rustdrive_ready": ["dependency"],
    "rustdrive_audit_verify_failures_total": ["reason"],
    "rustdrive_replica_reads_total": ["target"],
}

# Decision T22 (phase 8): the shard and move series. Their owner streams record them.
T22_NAMES = {
    "rustdrive_shard_ready",
    "rustdrive_catalog_ready",
    "rustdrive_routing_cache_requests_total",
    "rustdrive_routing_retries_total",
    "rustdrive_tenant_moves",
    "rustdrive_tenant_move_step_seconds",
    "rustdrive_tenant_fenced_seconds",
}

# Decision T22: the series that gain a `shard` label (also pinned by the two-shard scrape in
# crates/bin/rustdrive/tests/metrics_contract.rs).
T22_SHARD_LABELLED = {
    "rustdrive_db_pool_connections",
    "rustdrive_jobs_ready",
    "rustdrive_jobs_running",
    "rustdrive_jobs_dead",
    "rustdrive_jobs_oldest_ready_seconds",
    "rustdrive_jobs_finished_total",
    "rustdrive_singleton_held",
    "rustdrive_replica_reads_total",
    "rustdrive_ready",
    "rustdrive_shard_ready",
}
# Those whose owner stream (W2-GATE, W2-RUNTIME) has not yet added the label to the contract.
# The stream that adds it removes the name here: the test fails until it does.
T22_SHARD_LABEL_PENDING = {
    "rustdrive_db_pool_connections",
    "rustdrive_jobs_ready",
    "rustdrive_jobs_running",
    "rustdrive_jobs_dead",
    "rustdrive_jobs_oldest_ready_seconds",
    "rustdrive_jobs_finished_total",
    "rustdrive_singleton_held",
    "rustdrive_replica_reads_total",
    "rustdrive_ready",
}

GAUGE = {
    "name": "rustdrive_things",
    "type": "gauge",
    "unit": "none",
    "labels": [],
    "roles": ["api"],
    "owner": "W2-METRICS",
    "help": "Things",
}


def repo_contract() -> dict:
    return yaml.safe_load(DEFAULT_CONTRACT.read_text())


def contract_with(**changes: object) -> dict:
    metric = {**GAUGE, **changes}
    return {"version": 1, "roles": ["api", "worker"], "owners": {"W2-METRICS": "x"}, "metrics": [metric]}


def without(field: str) -> dict:
    contract = contract_with()
    del contract["metrics"][0][field]
    return contract


class RepositoryContract(unittest.TestCase):
    def test_the_contract_is_well_formed(self) -> None:
        self.assertEqual(contract_errors(repo_contract()), [])

    def test_the_contract_lists_every_s12_name(self) -> None:
        names = {m["name"] for m in repo_contract()["metrics"]}
        self.assertEqual(S12_NAMES - names, set())

    def test_listing_latency_buckets_include_the_150ms_target(self) -> None:
        metric = next(m for m in repo_contract()["metrics"] if m["name"] == "rustdrive_http_request_duration_seconds")
        self.assertTrue({0.05, 0.1, 0.15, 0.25} <= set(metric["buckets"]))

    def test_throughput_counters_carry_every_interface(self) -> None:
        metrics = {m["name"]: m for m in repo_contract()["metrics"]}
        interfaces = metrics["rustdrive_download_bytes_total"]["label_values"]["interface"]
        self.assertEqual(set(interfaces), {"api", "share", "s3", "dav", "mcp", "sites"})

    def test_s12_label_sets_are_kept(self) -> None:
        # Phase 8 appends a `shard` label to the database-backed series (T22).
        metrics = {m["name"]: m for m in repo_contract()["metrics"]}
        for name, labels in S12_LABELS.items():
            self.assertEqual([label for label in metrics[name]["labels"] if label != "shard"], labels, name)

    def test_the_contract_lists_every_t22_name_with_its_label(self) -> None:
        metrics = {m["name"]: m for m in repo_contract()["metrics"]}
        self.assertEqual(T22_NAMES - set(metrics), set())
        self.assertEqual(metrics["rustdrive_shard_ready"]["labels"], ["shard"])
        self.assertEqual(metrics["rustdrive_tenant_moves"]["labels"], ["state"])
        self.assertEqual(metrics["rustdrive_tenant_move_step_seconds"]["labels"], ["step"])
        # The fence alert's budget (300 s, move.max_fenced_seconds) is a bucket boundary.
        self.assertIn(300, metrics["rustdrive_tenant_fenced_seconds"]["buckets"])

    def test_t22_series_list_shard_unless_still_pending(self) -> None:
        metrics = {m["name"]: m for m in repo_contract()["metrics"]}
        self.assertEqual(T22_SHARD_LABEL_PENDING - T22_SHARD_LABELLED, set())
        for name in sorted(T22_SHARD_LABELLED):
            labelled = "shard" in metrics[name]["labels"]
            if name in T22_SHARD_LABEL_PENDING:
                self.assertFalse(labelled, f"{name} lists shard: remove it from T22_SHARD_LABEL_PENDING")
            else:
                self.assertTrue(labelled, f"{name} must list the shard label (T22)")

    def test_request_metrics_cover_every_http_role(self) -> None:
        metrics = {m["name"]: m for m in repo_contract()["metrics"]}
        for name in ("rustdrive_http_requests_total", "rustdrive_http_request_duration_seconds"):
            self.assertTrue({"api", "s3", "dav", "mcp"} <= set(metrics[name]["roles"]), name)


class ContractRules(unittest.TestCase):
    def assert_error(self, contract: dict, fragment: str) -> None:
        errors = contract_errors(contract)
        self.assertTrue(any(fragment in e for e in errors), errors)

    def test_a_valid_metric_passes(self) -> None:
        self.assertEqual(contract_errors(contract_with()), [])

    def test_a_metric_with_no_owner_fails(self) -> None:
        self.assert_error(without("owner"), "has no owner")
        self.assert_error(contract_with(owner=""), "has no owner")

    def test_an_owner_outside_the_owner_list_fails(self) -> None:
        self.assert_error(contract_with(owner="W9-NOBODY"), "is not in the contract's owners")

    def test_missing_fields_fail(self) -> None:
        for field in ("type", "unit", "labels", "roles", "help"):
            self.assert_error(without(field), f"missing {field}")

    def test_unknown_fields_fail(self) -> None:
        self.assert_error(contract_with(colour="blue"), "unknown field 'colour'")

    def test_counter_names_end_in_total(self) -> None:
        self.assert_error(contract_with(type="counter"), "end in _total")
        self.assert_error(contract_with(name="rustdrive_things_total"), "end in _total")

    def test_the_unit_matches_the_name(self) -> None:
        self.assert_error(contract_with(unit="bytes"), "does not match the name")
        self.assert_error(contract_with(name="rustdrive_wait_seconds"), "does not match the name")
        self.assertEqual(contract_errors(contract_with(name="rustdrive_wait_seconds", unit="seconds")), [])

    def test_names_need_the_prefix(self) -> None:
        self.assert_error(contract_with(name="http_requests"), "name must match")

    def test_histograms_need_increasing_buckets(self) -> None:
        histogram = {"name": "rustdrive_wait_seconds", "unit": "seconds", "type": "histogram"}
        self.assert_error(contract_with(**histogram), "needs buckets")
        self.assert_error(contract_with(**histogram, buckets=[0.1, 0.1]), "must increase")
        self.assertEqual(contract_errors(contract_with(**histogram, buckets=[0.05, 0.1])), [])
        self.assert_error(contract_with(buckets=[1]), "only histograms have buckets")

    def test_roles_come_from_the_role_list(self) -> None:
        self.assert_error(contract_with(roles=["frontend"]), "unknown role 'frontend'")
        self.assert_error(contract_with(roles=[]), "non-empty list")

    def test_label_values_name_a_label(self) -> None:
        self.assert_error(contract_with(label_values={"kind": ["a"]}), "not a label")
        self.assert_error(contract_with(labels=["le"]), "reserved")

    def test_tenant_labels_fail(self) -> None:
        for label in ("tenant", "tenant_id", "org_id"):
            self.assert_error(contract_with(labels=[label]), "names a tenant")
        self.assertEqual(contract_errors(contract_with(labels=["shard"])), [])

    def test_label_values_must_be_a_mapping(self) -> None:
        self.assert_error(contract_with(labels=["kind"], label_values=["kind"]), "label_values must be a mapping")

    def test_a_name_listed_twice_fails(self) -> None:
        contract = contract_with()
        contract["metrics"].append(copy.deepcopy(contract["metrics"][0]))
        self.assert_error(contract, "listed more than once")


class References(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="metrics-contract-test-"))

    def tearDown(self) -> None:
        for path in sorted(self.tmp.rglob("*"), reverse=True):
            path.rmdir() if path.is_dir() else path.unlink()
        self.tmp.rmdir()

    def run_main(self, *args: str) -> tuple[int, str]:
        err = io.StringIO()
        with redirect_stderr(err), redirect_stdout(io.StringIO()):
            code = main([*args])
        return code, err.getvalue()

    def rules(self, expr: str) -> Path:
        path = self.tmp / "alerts" / "rules.yaml"
        path.parent.mkdir(exist_ok=True)
        path.write_text(f"groups:\n  - name: test\n    rules:\n      - alert: Test\n        expr: {expr}\n")
        return path

    def test_contract_names_pass(self) -> None:
        self.rules("increase(rustdrive_jobs_dead[5m]) > 0 and sum(rustdrive_singleton_held) by (task) != 1")
        self.assertEqual(self.run_main(str(self.tmp)), (0, ""))

    def test_a_planted_unknown_name_in_a_rules_file_fails(self) -> None:
        path = self.rules("increase(rustdrive_jobs_deadletters[5m]) > 0")
        code, err = self.run_main(str(path))
        self.assertEqual(code, 1)
        self.assertIn(f"{path}:5: 'rustdrive_jobs_deadletters' is not in the metrics contract", err)

    def test_histogram_series_and_recording_rule_prefixes_pass(self) -> None:
        self.rules(
            "histogram_quantile(0.99, sum by (le) (rate(rustdrive_http_request_duration_seconds_bucket[5m])))"
            " > 0.15 or job:rustdrive_http_requests_total:rate5m > 0"
        )
        self.assertEqual(self.run_main(str(self.tmp))[0], 0)

    def test_recording_rule_names_may_drop_total(self) -> None:
        self.rules("job:rustdrive_http_requests:rate5m > 0 or level:rustdrive_jobs_dead:max > 0")
        self.assertEqual(self.run_main(str(self.tmp)), (0, ""))

    def test_a_recording_rule_name_still_needs_a_contract_metric(self) -> None:
        self.rules("job:rustdrive_http_requestz:rate5m > 0")
        code, err = self.run_main(str(self.tmp))
        self.assertEqual(code, 1)
        self.assertIn("'rustdrive_http_requestz' is not in the metrics contract", err)

    def test_a_regex_name_selector_must_prefix_a_contract_name(self) -> None:
        self.rules('sum({__name__=~"rustdrive_gc_.*"}) > 0')
        self.assertEqual(self.run_main(str(self.tmp)), (0, ""))
        self.rules('sum({__name__=~"rustdrive_gx_.+"}) > 0')
        code, err = self.run_main(str(self.tmp))
        self.assertEqual(code, 1)
        self.assertIn("'rustdrive_gx_' is not in the metrics contract", err)

    def test_prometheus_rules_files_are_checked(self) -> None:
        path = self.tmp / "alerts" / "r.rules"
        path.parent.mkdir()
        path.write_text("rustdrive_bogus_total > 0\n")
        code, err = self.run_main(str(self.tmp))
        self.assertEqual(code, 1)
        self.assertIn("'rustdrive_bogus_total' is not in the metrics contract", err)

    def test_an_unrecognised_file_type_fails(self) -> None:
        path = self.tmp / "dashboards" / "api.cue"
        path.parent.mkdir()
        path.write_text("rustdrive_jobs_dead\n")
        code, err = self.run_main(str(self.tmp))
        self.assertEqual(code, 1)
        self.assertIn("unrecognised file type", err)

    def test_a_summary_has_no_bucket_series(self) -> None:
        self.rules("rate(rustdrive_hook_run_duration_seconds_bucket[5m]) > 0")
        self.assertEqual(self.run_main(str(self.tmp))[0], 1)

    def test_an_unknown_name_in_a_dashboard_fails(self) -> None:
        dashboard = self.tmp / "dashboards" / "api.json"
        dashboard.parent.mkdir()
        panel = {"targets": [{"expr": "sum(rate(rustdrive_requests_total[1m]))"}]}
        dashboard.write_text(json.dumps({"panels": [panel]}, indent=2))
        code, err = self.run_main(str(self.tmp))
        self.assertEqual(code, 1)
        self.assertIn("'rustdrive_requests_total' is not in the metrics contract", err)

    def test_a_contract_error_fails_before_references(self) -> None:
        contract = self.tmp / "metrics.yaml"
        contract.write_text(yaml.safe_dump(without("owner")))
        code, err = self.run_main("--contract", str(contract))
        self.assertEqual(code, 1)
        self.assertIn("rustdrive_things: has no owner", err)

    def test_a_missing_path_fails(self) -> None:
        code, err = self.run_main(str(self.tmp / "nope.yaml"))
        self.assertEqual(code, 1)
        self.assertIn("not found", err)


if __name__ == "__main__":
    unittest.main()
