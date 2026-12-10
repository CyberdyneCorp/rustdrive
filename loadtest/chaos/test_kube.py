"""Tests of the Kubernetes faults (kube.sh) against fake kubectl and docker commands
(fake_kube.py): python3 -m unittest discover -s loadtest/chaos"""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
RELEASE = {"app.kubernetes.io/instance": "rustdrive", "app.kubernetes.io/name": "rustdrive"}


def pod(name, component, ip, node, labels=None):
    tags = dict(RELEASE, **{"app.kubernetes.io/component": component}) if labels is None else labels
    return {"name": name, "ip": ip, "node": node, "uid": f"uid-{name}", "labels": tags}


def cluster():
    return {
        "pods": [
            pod("rustdrive-api-a", "api", "10.0.1.1", "kind-worker"),
            pod("rustdrive-api-b", "api", "10.0.2.1", "kind-worker2"),
            pod("rustdrive-worker-a", "worker", "10.0.1.2", "kind-worker"),
            pod("rustdrive-worker-b", "worker", "10.0.3.2", "kind-worker3"),
            pod("rustfs-0", None, "10.0.1.3", "kind-worker", {"app.kubernetes.io/name": "rustfs"}),
            pod("postgres-0", None, "10.0.2.4", "kind-worker2", {"app.kubernetes.io/name": "postgres"}),
            pod("rustdrive-p7-chaos-client", None, "10.0.0.5", "kind-control-plane", {"app.kubernetes.io/name": "rustdrive-p7-chaos"}),
        ],
        "holder": "rustdrive-worker-b",
        "replicas": {"api": 2, "worker": 2},
        "log": [],
    }


class KubeFaultsTest(unittest.TestCase):
    def setUp(self):
        self.work = Path(tempfile.mkdtemp())
        self.state = self.work / "state.json"
        bin_dir = self.work / "bin"
        bin_dir.mkdir()
        for tool in ("kubectl", "docker", "helm"):
            shim = bin_dir / tool
            shim.write_text(f'#!/bin/sh\nexec python3 "{HERE / "fake_kube.py"}" "{self.state}" {tool} "$@"\n')
            shim.chmod(0o755)
        self.env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            CHAOS_NAMESPACE="rustdrive",
            CHAOS_RELEASE="rustdrive",
            CHAOS_RUSTFS_SELECTOR="app.kubernetes.io/name=rustfs",
            CHAOS_CLIENT="rustdrive-p7-chaos-client",
            CHAOS_WORK=str(self.work),
            CHAOS_EVENTS=str(self.work / "events.jsonl"),
            CHAOS_RECOVERY_SECONDS="5",
            CHAOS_PARTITION_SECONDS="0",
            CHAOS_UPGRADE_TAG="next",
        )

    def run_fault(self, fault, state=None):
        self.state.write_text(json.dumps(state or cluster()))
        script = f'set -euo pipefail; . "{HERE}/lib.sh"; . "{HERE}/kube.sh"; chaos_fault {fault}'
        subprocess.run(["bash", "-c", script], env=self.env, check=True, capture_output=True, timeout=120)
        events = [json.loads(line) for line in (self.work / "events.jsonl").read_text().splitlines()]
        return events, json.loads(self.state.read_text())

    def test_killing_an_api_pod_waits_for_its_replacement(self):
        events, state = self.run_fault("api")
        self.assertEqual(len(events), 1)
        event = events[0]
        self.assertEqual((event["fault"], event["ok"]), ("kill-api", True))
        self.assertIn(event["pod"], ("rustdrive-api-a", "rustdrive-api-b"))
        self.assertEqual(state["log"], [f"delete {event['pod']}"])

    def test_a_statefulset_pod_recreated_under_its_name_counts_as_recovered(self):
        events, state = self.run_fault("rustfs")
        self.assertEqual((events[0]["fault"], events[0]["pod"], events[0]["ok"]), ("kill-rustfs", "rustfs-0", True))
        self.assertNotEqual(next(p for p in state["pods"] if p["name"] == "rustfs-0")["uid"], "uid-rustfs-0")

    def test_a_pod_that_does_not_come_back_fails_the_fault(self):
        state = cluster()
        state["replace"] = False
        events, _ = self.run_fault("worker", state)
        self.assertEqual((events[0]["fault"], events[0]["ok"]), ("kill-worker", False))

    def test_the_leader_fault_kills_the_audit_writer_holder_and_sees_a_takeover(self):
        events, state = self.run_fault("leader")
        event = events[0]
        self.assertEqual((event["fault"], event["pod"], event["ok"]), ("kill-leader", "rustdrive-worker-b", True))
        self.assertNotEqual(event["takeover_s"], "none")
        self.assertEqual(state["log"], ["delete rustdrive-worker-b"])

    def test_a_takeover_slower_than_the_limit_fails_the_leader_fault(self):
        self.env["CHAOS_TAKEOVER_SECONDS"] = "0"
        events, _ = self.run_fault("leader")
        self.assertEqual((events[0]["fault"], events[0]["ok"]), ("kill-leader", False))

    def test_without_a_holder_the_leader_fault_fails_and_kills_nothing(self):
        state = cluster()
        state["holder"] = None
        self.env["CHAOS_LEADER_SEARCH_SECONDS"] = "1"
        events, after = self.run_fault("leader", state)
        self.assertEqual((events[0]["fault"], events[0]["ok"]), ("kill-leader", False))
        self.assertEqual(after["log"], [])

    def test_the_partition_pauses_a_worker_node_without_dependencies(self):
        events, state = self.run_fault("partition")
        # kind-worker holds RustFS only (allowed); kind-worker3 nothing else; kind-worker2 Postgres.
        self.assertEqual((events[0]["fault"], events[0]["ok"]), ("partition", True))
        self.assertIn(events[0]["node"], ("kind-worker", "kind-worker3"))
        self.assertEqual(state["log"], [f"pause {events[0]['node']}", f"unpause {events[0]['node']}"])

    def test_the_rollout_restarts_the_api_deployment_and_waits_for_it(self):
        events, state = self.run_fault("rollout")
        event = events[0]
        self.assertEqual((event["fault"], event["ok"]), ("rollout-api", True))
        self.assertEqual(event["deployment"], "deployment.apps/rustdrive-api")
        self.assertEqual(state["log"], ["rollout restart deployment.apps/rustdrive-api"])
        api = [p["name"] for p in state["pods"] if p["labels"].get("app.kubernetes.io/component") == "api"]
        self.assertEqual(sorted(api), ["rustdrive-api-a-r", "rustdrive-api-b-r"])

    def test_a_rollout_that_does_not_complete_fails_the_fault(self):
        state = cluster()
        state["rollout_stuck"] = True
        events, _ = self.run_fault("rollout", state)
        self.assertEqual((events[0]["fault"], events[0]["ok"]), ("rollout-api", False))

    def test_without_a_deployment_the_rollout_fails_and_restarts_nothing(self):
        state = cluster()
        del state["replicas"]["api"]
        events, after = self.run_fault("rollout", state)
        self.assertEqual((events[0]["fault"], events[0]["ok"]), ("rollout-api", False))
        self.assertEqual(after["log"], [])

    def upgraded(self, migrated_at, pods_at="2099-01-01T00:00:10Z"):
        state = cluster()
        state.update(migrated_at=migrated_at, pods_at=pods_at)
        events, after = self.run_fault("upgrade", state)
        return events[0], after

    def test_the_upgrade_moves_the_api_pods_to_the_new_tag_after_the_migration(self):
        event, state = self.upgraded("2099-01-01T00:00:05Z")
        self.assertEqual((event["fault"], event["ok"], event["tag"]), ("rollout-upgrade", True, "next"))
        self.assertEqual((event["migrated_at"], event["first_pod_at"]), ("2099-01-01T00:00:05Z", "2099-01-01T00:00:10Z"))
        self.assertEqual(state["log"], ["helm upgrade rustdrive image.tag=next"])
        images = {p.get("image") for p in state["pods"] if p["labels"].get("app.kubernetes.io/component") == "api"}
        self.assertEqual(images, {"rustdrive:next"})

    def test_a_pod_started_before_the_migration_completed_fails_the_upgrade(self):
        event, _ = self.upgraded("2099-01-01T00:00:15Z")
        self.assertFalse(event["ok"])

    def test_an_upgrade_without_a_completed_migration_fails(self):
        event, _ = self.upgraded(None)
        self.assertEqual((event["ok"], event["migrated_at"]), (False, "none"))

    def test_reads_leave_the_fake_state_file_untouched(self):
        # Regression (flaky on a slow runner): chaos_partition_node runs two `kubectl get pods`
        # at once. The fake rewrote its state file in place on every call, so one read could
        # find it truncated by the other, list no pods, and fail the partition.
        self.state.write_text(json.dumps(cluster()))
        before = self.state.stat()
        for args in (["get", "pods", "-o", "json"], ["get", "deploy", "-l", "app.kubernetes.io/component=api"]):
            subprocess.run(["kubectl", "-n", "rustdrive", *args], env=self.env, check=True, capture_output=True)
        after = self.state.stat()
        self.assertEqual((after.st_ino, after.st_mtime_ns), (before.st_ino, before.st_mtime_ns))

    def test_a_completed_job_pod_does_not_keep_its_node_from_the_partition(self):
        # Regression: kind's setup Jobs (vault-transit, rustfs-bucket) leave Completed pods on
        # worker nodes; only a running dependency must keep a node from being paused.
        state = cluster()
        state["pods"].append(pod("vault-0", None, "10.0.1.9", "kind-worker", {"app.kubernetes.io/name": "vault"}))
        done = pod("vault-transit-x", None, "10.0.3.8", "kind-worker3", {"job-name": "vault-transit"})
        state["pods"].append(dict(done, phase="Succeeded"))
        events, after = self.run_fault("partition", state)
        self.assertEqual((events[0]["fault"], events[0]["ok"], events[0]["node"]), ("partition", True, "kind-worker3"))
        self.assertEqual(after["log"], ["pause kind-worker3", "unpause kind-worker3"])

    def test_no_eligible_node_fails_the_partition_and_pauses_nothing(self):
        state = cluster()
        state["pods"].append(pod("vault-0", None, "10.0.1.9", "kind-worker", {"app.kubernetes.io/name": "vault"}))
        state["pods"].append(pod("issuer", None, "10.0.3.9", "kind-worker3", {"app": "test-issuer"}))
        events, after = self.run_fault("partition", state)
        self.assertEqual((events[0]["fault"], events[0]["ok"]), ("partition", False))
        self.assertEqual(after["log"], [])


if __name__ == "__main__":
    unittest.main()
