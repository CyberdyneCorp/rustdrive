"""Tests for scripts/check_dashboards.py: python3 -m unittest discover -s scripts -p 'test_check_dashboards.py'

The PromQL cases need promtool: PROMTOOL names it, else .compat/tools/bin/promtool
(scripts/fetch_ops_tools.sh promtool); without either they are skipped.
"""

import copy
import json
import os
import shutil
import tempfile
import unittest
from pathlib import Path

from check_dashboards import DASHBOARDS, ROOT, check, sample_expr

PROMTOOL = os.environ.get("PROMTOOL") or shutil.which(str(ROOT / ".compat" / "tools" / "bin" / "promtool"))

DS = {"type": "prometheus", "uid": "${datasource}"}
VALID = {
    "uid": "rustdrive-sample",
    "title": "Rustdrive / Sample",
    "tags": ["rustdrive"],
    "templating": {"list": [{"name": "datasource", "type": "datasource", "query": "prometheus"}]},
    "panels": [
        {"id": 1, "type": "row", "title": "Row", "gridPos": {"x": 0, "y": 0, "w": 24, "h": 1}, "panels": []},
        {
            "id": 2,
            "type": "timeseries",
            "title": "Rate",
            "datasource": DS,
            "gridPos": {"x": 0, "y": 1, "w": 12, "h": 8},
            "targets": [
                {"refId": "A", "expr": 'sum by (role) (rate(rustdrive_http_requests_total{role=~"$role"}[$__rate_interval]))'}
            ],
        },
        {
            "id": 3,
            "type": "stat",
            "title": "Stat",
            "datasource": DS,
            "gridPos": {"x": 12, "y": 1, "w": 12, "h": 8},
            "targets": [{"refId": "A", "expr": "max(rustdrive_gc_missing_objects) or vector(0)"}],
        },
    ],
}


class CheckDashboardsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, doc, name="sample.json"):
        path = self.dir / name
        path.write_text(doc if isinstance(doc, str) else json.dumps(doc))
        return path

    def errors_for(self, mutate, **kwargs):
        doc = copy.deepcopy(VALID)
        mutate(doc)
        return check([self.write(doc)], **kwargs)

    def assert_error(self, mutate, fragment):
        errors = self.errors_for(mutate)
        self.assertTrue(any(fragment in e for e in errors), f"{fragment!r} not in {errors}")

    def test_valid_dashboard_passes(self):
        self.assertEqual(check([self.write(VALID)]), [])

    def test_shipped_dashboards_pass(self):
        paths = sorted(DASHBOARDS.glob("*.json"))
        self.assertEqual([p.stem for p in paths], ["api", "authz", "gc", "jobs", "online-moves", "quotas", "retention", "shards", "storage", "workers"])
        self.assertEqual(check(paths, promtool=PROMTOOL), [])

    def test_invalid_json_fails(self):
        self.assertIn("not valid JSON", check([self.write("{")])[0])

    def test_uid_must_match_file(self):
        self.assert_error(lambda d: d.update(uid="other"), "uid must be 'rustdrive-sample'")

    def test_duplicate_uid_across_files_fails(self):
        first = self.write(VALID, "sample.json")
        second_dir = self.dir / "copy"
        second_dir.mkdir()
        second = second_dir / "sample.json"
        second.write_text(json.dumps(VALID))
        self.assertTrue(any("also used by" in e for e in check([first, second])))

    def test_header_rules(self):
        self.assert_error(lambda d: d.update(title="Sample"), "title must start")
        self.assert_error(lambda d: d.update(tags=[]), "'rustdrive' tag")
        self.assert_error(lambda d: d.update(templating={"list": []}), "'datasource' variable")

    def test_duplicate_panel_ids_fail(self):
        self.assert_error(lambda d: d["panels"][2].update(id=2), "panel ids are not unique")

    def test_overlap_and_grid_bounds_fail(self):
        self.assert_error(lambda d: d["panels"][2]["gridPos"].update(x=6), "overlaps panel 2")
        self.assert_error(lambda d: d["panels"][2]["gridPos"].update(w=13), "outside the grid")

    def test_panel_must_use_the_datasource_variable(self):
        self.assert_error(lambda d: d["panels"][1].update(datasource={"uid": "prom"}), "datasource must be")

    def test_targets_need_expr_and_unique_ref(self):
        self.assert_error(lambda d: d["panels"][1].update(targets=[]), "has no targets")
        self.assert_error(lambda d: d["panels"][1]["targets"][0].update(expr=" "), "has no expr")
        self.assert_error(lambda d: d["panels"][1]["targets"].append({"refId": "A", "expr": "up"}), "refIds")

    def test_shipped_dashboards_filter_sharded_series_by_shard(self):
        for name in ("api", "authz", "jobs", "shards", "workers"):
            doc = json.loads((DASHBOARDS / f"{name}.json").read_text())
            names = [v["name"] for v in doc["templating"]["list"]]
            self.assertIn("shard", names, name)
            self.assertTrue(any('shard=~"$shard"' in e for e in [t["expr"] for p in doc["panels"] for t in p.get("targets", [])]), name)

    def test_shard_variable_rules(self):
        shard = {"name": "shard", "type": "query", "multi": True, "includeAll": True, "allValue": ".*"}

        def uses_shard(expr, variable):
            def mutate(doc):
                doc["panels"][2]["targets"][0]["expr"] = expr
                if variable is not None:
                    doc["templating"]["list"].append(variable)

            return mutate

        good = 'max by (shard) (rustdrive_db_pool_connections{shard=~"$shard"})'
        self.assertEqual(self.errors_for(uses_shard(good, shard)), [])
        self.assert_error(uses_shard(good, None), "no 'shard' variable")
        self.assert_error(uses_shard(good, {**shard, "allValue": None}), "All value of '.*'")
        self.assert_error(uses_shard(good, {**shard, "multi": False}), "multi-valued")
        self.assert_error(
            uses_shard('max(rustdrive_db_pool_connections{shard="$shard"})', shard), 'only as shard=~"$shard"'
        )
        self.assert_error(
            uses_shard('max(rustdrive_db_pool_connections{shard="${shard:regex}"})', shard), 'only as shard=~"$shard"'
        )
        # Variables whose names only start with `shard` are not the shard variable.
        for other in ('max(x{shard=~"$shards"})', 'max(x{shard_id="$shard_id"})', 'max(x{s=~"${shards}"})'):
            self.assertEqual(self.errors_for(uses_shard(other, None)), [], other)

    def test_sample_expr_replaces_variables(self):
        self.assertEqual(
            sample_expr('rate(x{role=~"$role", node=~"${node}"}[$__rate_interval])'),
            'rate(x{role=~".*", node=~".*"}[5m])',
        )
        self.assertEqual(sample_expr('x{shard=~"${shard:regex}"}'), 'x{shard=~".*"}')

    @unittest.skipUnless(PROMTOOL, "promtool not installed (scripts/fetch_ops_tools.sh promtool)")
    def test_promql_syntax_error_fails(self):
        errors = self.errors_for(
            lambda d: d["panels"][2]["targets"][0].update(expr="sum(rate(rustdrive_gc_deleted_total[5m])"),
            promtool=PROMTOOL,
        )
        self.assertTrue(any("do not parse" in e for e in errors), errors)

    @unittest.skipUnless(PROMTOOL, "promtool not installed (scripts/fetch_ops_tools.sh promtool)")
    def test_valid_promql_passes(self):
        self.assertEqual(check([self.write(VALID)], promtool=PROMTOOL), [])


if __name__ == "__main__":
    unittest.main()
