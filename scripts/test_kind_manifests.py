"""Static checks of the kind test environment (deploy/kind, task 4.8): python3 -m unittest
discover -s scripts. The manifests are parsed with PyYAML, like check_image_pins.py, whose
manifest walk they reuse. scripts/kind_up.sh, deploy/kind/smoke.sh and scripts/kind_down.sh
exercise the same files against a real cluster."""

from __future__ import annotations

import os
import re
import unittest
from pathlib import Path

try:
    import yaml
except ImportError as missing:
    raise unittest.SkipTest("the kind manifest checks need PyYAML") from missing

from check_image_pins import manifest_images

ROOT = Path(__file__).resolve().parent.parent
KIND = ROOT / "deploy" / "kind"
MANIFESTS = sorted(p for p in KIND.glob("*.yaml") if p.name != "cluster.yaml")
OPS_TOOLS = ROOT / "deploy" / "ops-tools.env"
REFERENCE = ROOT / "deploy" / "helm" / "rustdrive" / "ci" / "reference.yaml"
KIND_VALUES = KIND / "helm" / "values.yaml"
CATALOG_INIT = KIND / "catalog-init.yaml"
KIND_UP = ROOT / "scripts" / "kind_up.sh"
SMOKE = KIND / "smoke.sh"
# Built locally and loaded into the nodes (kind_up.sh): never pulled, so no digest.
LOCAL_IMAGES = {"rustdrive-test-tools:dev", "rustdrive:dev"}
ENSURED = re.compile(r"^\s*ensure_secret\s+([a-z0-9-]+)\s", re.MULTILINE)


def docs(path: Path) -> list:
    return [d for d in yaml.safe_load_all(path.read_text()) if d is not None]


def walk(node, found: list[dict]) -> list[dict]:
    """Every mapping in `node`, depth first."""
    if isinstance(node, dict):
        found.append(node)
        for value in node.values():
            walk(value, found)
    elif isinstance(node, list):
        for value in node:
            walk(value, found)
    return found


def containers(path: Path) -> list[dict]:
    """The containers and init containers of every pod template in the manifest."""
    return [m for m in walk(docs(path), []) if isinstance(m.get("image"), str)]


def images(path: Path) -> list[str]:
    return [container["image"] for container in containers(path)]


def compose_images() -> set[str]:
    compose = yaml.safe_load((ROOT / "deploy" / "compose.yaml").read_text())
    return {m["image"] for m in walk(compose, []) if isinstance(m.get("image"), str)}


def ops_tool(key: str) -> str:
    pinned = re.search(rf"^{key}=(\S+)$", OPS_TOOLS.read_text(), re.MULTILINE)
    assert pinned is not None, f"{key} missing from {OPS_TOOLS}"
    return pinned.group(1)


class Cluster(unittest.TestCase):
    config = yaml.safe_load((KIND / "cluster.yaml").read_text())

    def test_one_control_plane_and_three_workers_named_for_phase_7(self) -> None:
        roles = [node["role"] for node in self.config["nodes"]]
        self.assertEqual(roles, ["control-plane"] + ["worker"] * 3)
        self.assertEqual(self.config["name"], "rustdrive-p7")

    def test_every_node_uses_one_image_pinned_by_digest(self) -> None:
        node_images = {node["image"] for node in self.config["nodes"]}
        self.assertEqual(len(node_images), 1, node_images)
        self.assertRegex(node_images.pop(), r"^kindest/node:v[0-9.]+@sha256:[0-9a-f]{64}$")

    def test_the_node_image_is_the_ops_tools_pin(self) -> None:
        self.assertTrue(OPS_TOOLS.exists(), f"{OPS_TOOLS} is missing")
        nodes = {node["image"] for node in self.config["nodes"]}
        self.assertEqual(nodes, {ops_tool("OPS_KIND_NODE_IMAGE")})


class Dependencies(unittest.TestCase):
    def test_images_reuse_the_compose_digests(self) -> None:
        known = compose_images()
        for path in MANIFESTS:
            for image in images(path):
                if image not in LOCAL_IMAGES:
                    self.assertIn(image, known, f"{path.name}: {image} is not a compose.yaml image")

    def test_only_the_local_image_is_never_pulled(self) -> None:
        for path in MANIFESTS:
            for image, policy in manifest_images(docs(path), []):
                never = policy == "Never"
                self.assertEqual(never, image in LOCAL_IMAGES, f"{path.name}: {image} ({policy})")

    def test_every_container_has_a_memory_limit(self) -> None:
        for path in MANIFESTS:
            for container in containers(path):
                limits = (container.get("resources") or {}).get("limits") or {}
                self.assertIn("memory", limits, f"{path.name}: {container.get('name')}")

    def test_the_replica_applies_wal_two_seconds_late(self) -> None:
        text = (KIND / "postgres.yaml").read_text()
        self.assertIn('"recovery_min_apply_delay=2s"', text)
        self.assertIn("pg_basebackup -h postgres -U replicator", text)

    def test_postgres_and_vault_run_on_the_control_plane(self) -> None:
        # The chaos partition pauses a worker node without dependencies (loadtest/chaos/kube.sh);
        # with Postgres or Vault spread over the workers, no node qualified.
        pinned = {"postgres", "postgres-replica", "postgres-s1", "vault"}
        for path in (KIND / "postgres.yaml", KIND / "postgres-s1.yaml", KIND / "vault.yaml"):
            for doc in docs(path):
                if doc["kind"] not in ("StatefulSet", "Deployment"):
                    continue
                pinned.discard(doc["metadata"]["name"])
                pod = doc["spec"]["template"]["spec"]
                self.assertEqual(pod.get("nodeSelector"), {"node-role.kubernetes.io/control-plane": ""})
                self.assertIn("node-role.kubernetes.io/control-plane", [t["key"] for t in pod["tolerations"]])
        self.assertEqual(pinned, set())

    def test_shard_s1_is_a_primary_of_its_own(self) -> None:
        # Phase 8 (T25): its own Service and labels, so the `postgres` Service never selects it.
        docs_s1 = docs(KIND / "postgres-s1.yaml")
        service = next(d for d in docs_s1 if d["kind"] == "Service")
        self.assertEqual(service["metadata"]["name"], "postgres-s1")
        self.assertEqual(service["spec"]["selector"]["app.kubernetes.io/name"], "postgres-s1")
        s0 = next(d for d in docs(KIND / "postgres.yaml") if d["kind"] == "Service")
        self.assertNotEqual(s0["spec"]["selector"], service["spec"]["selector"])
        # A primary alone: no replica StatefulSet, no replication settings.
        sets = [d["metadata"]["name"] for d in docs_s1 if d["kind"] == "StatefulSet"]
        self.assertEqual(sets, ["postgres-s1"])
        self.assertNotIn("max_wal_senders", (KIND / "postgres-s1.yaml").read_text())

    def test_rustfs_runs_four_erasure_coded_pods(self) -> None:
        text = (KIND / "rustfs.yaml").read_text()
        self.assertIn("replicas: 4", text)
        self.assertIn("http://rustfs-{0...3}.rustfs-hl:9000/data", text)


class Secrets(unittest.TestCase):
    ensured = set(ENSURED.findall(KIND_UP.read_text()))

    def test_kind_up_creates_every_secret_the_manifests_name(self) -> None:
        needed = {
            ref["name"]
            for path in MANIFESTS
            for m in walk(docs(path), [])
            if isinstance(ref := m.get("secretKeyRef"), dict)
        }
        self.assertTrue(needed)
        self.assertLessEqual(needed, self.ensured)

    def test_kind_up_creates_every_secret_the_reference_values_name(self) -> None:
        self.assertTrue(REFERENCE.exists(), f"{REFERENCE} is missing")
        secrets = yaml.safe_load(REFERENCE.read_text())["secrets"]
        needed = {ref["secretName"] for ref in secrets.values()}
        self.assertTrue(needed)
        self.assertLessEqual(needed, self.ensured)

    def test_kind_up_creates_every_secret_the_kind_values_name(self) -> None:
        values = yaml.safe_load(KIND_VALUES.read_text())
        refs = [m for m in walk(values["database"], []) if "secretName" in m]
        self.assertEqual(len(refs), 4)
        self.assertLessEqual({ref["secretName"] for ref in refs}, self.ensured)
        # The single database of the reference topology is removed, not configured twice.
        self.assertIsNone(values["secrets"]["database.url"])

    def test_kind_up_points_the_catalog_and_s1_at_their_databases(self) -> None:
        text = KIND_UP.read_text()
        for name, target in (("rustdrive-catalog", "@postgres:5432/rustdrive_catalog"),
                             ("rustdrive-database-s1", "@postgres-s1:5432/rustdrive")):
            line = re.search(rf"^\s*ensure_secret {name} url \\\n(.+)$", text, re.MULTILINE)
            self.assertIsNotNone(line, name)
            self.assertIn(target, line.group(1))

    def test_kind_up_prepares_the_replica_url_for_replica_reads(self) -> None:
        # W2-REPLICA (decision S7) adds `database.replica_url` to the values; the Secret is ready.
        line = re.search(r"^\s*ensure_secret rustdrive-database-replica url \\\n(.+)$",
                         KIND_UP.read_text(), re.MULTILINE)
        self.assertIsNotNone(line)
        self.assertIn("@postgres-replica:5432/rustdrive", line.group(1))


class TestIssuerSubjects(unittest.TestCase):
    """Regression: the issuer minted tokens for `smoke-user` and `smoke-admin`; the role read
    gives a subject that is not a UUID no role, so the chaos run's webhook (owned by the admin)
    was never delivered."""

    def test_the_issuer_takes_its_subjects_from_the_configmap(self) -> None:
        issuer = next(c for c in containers(KIND / "test-issuer.yaml") if c["name"] == "issuer")
        refs = {e["name"]: e["valueFrom"]["configMapKeyRef"] for e in issuer["env"] if "valueFrom" in e
                and "configMapKeyRef" in e["valueFrom"]}
        self.assertEqual(refs["TEST_ISSUER_MEMBER"], {"name": "test-issuer", "key": "member"})
        self.assertEqual(refs["TEST_ISSUER_ADMIN"], {"name": "test-issuer", "key": "admin"})
        text = KIND_UP.read_text()
        for key in ("org", "org_s1", "member", "admin"):
            self.assertIn(f"--from-literal={key}=", text)
        self.assertEqual(refs["TEST_ISSUER_EXTRA_ORGS"], {"name": "test-issuer", "key": "org_s1"})

    def test_kind_up_generates_uuids(self) -> None:
        import subprocess
        import uuid

        text = KIND_UP.read_text()
        function = re.search(r"^random_uuid\(\) \{\n.*?^\}\n", text, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(function)
        script = function.group(0) + "for _ in 1 2 3 4 5; do random_uuid; done"
        out = subprocess.run(["bash", "-c", script], check=True, capture_output=True, text=True).stdout
        values = out.split()
        self.assertEqual(len(set(values)), 5)
        for value in values:
            self.assertEqual(str(uuid.UUID(value)), value)
            self.assertEqual(uuid.UUID(value).version, 4)


class Scripts(unittest.TestCase):
    def test_scripts_are_executable(self) -> None:
        for path in ("scripts/kind_up.sh", "scripts/kind_down.sh", "deploy/kind/smoke.sh"):
            self.assertTrue(os.access(ROOT / path, os.X_OK), path)

    def test_kind_up_applies_every_manifest(self) -> None:
        # The dependencies at once; the catalog-init Job once they are ready.
        text = KIND_UP.read_text()
        applied = re.search(r"for file in ([a-z0-9 -]+); do\n\s+kubectl -n \"\$namespace\" apply", text)
        self.assertIsNotNone(applied)
        dependencies = sorted(p.stem for p in MANIFESTS if p != CATALOG_INIT)
        self.assertEqual(sorted(applied.group(1).split()), dependencies)
        self.assertIn('apply -f "$kind_dir/catalog-init.yaml"', text)


class CatalogInit(unittest.TestCase):
    """Phase 8 (task 8.2): the Job that registers both shards and pre-places one organization on
    each, before the chart is installed."""

    job = docs(CATALOG_INIT)[0]
    pod = job["spec"]["template"]["spec"]

    def steps(self) -> list[list[str]]:
        return [c["args"] for c in self.pod["initContainers"] + self.pod["containers"]]

    def test_steps_run_in_order(self) -> None:
        self.assertEqual(self.steps(), [
            ["migrate"],
            ["admin", "catalog", "init", "--skip-shard", "s1"],
            ["admin", "shard", "add", "s1", "--url-file", "/var/run/secrets/rustdrive/s1/url"],
            ["admin", "tenant", "place", "--org", "$(ORG)", "--shard", "s0"],
            ["admin", "tenant", "place", "--org", "$(ORG)", "--shard", "s1"],
            ["admin", "shard", "list"],
        ])

    def test_connection_strings_are_files(self) -> None:
        for container in self.pod["initContainers"] + self.pod["containers"]:
            for env in container["env"]:
                if "DATABASE" in env["name"]:
                    self.assertTrue(env["name"].endswith("_URL_FILE"), env["name"])
                    self.assertTrue(env["value"].startswith("/var/run/secrets/rustdrive/"))

    def test_catalog_init_sees_s0_alone_and_shard_add_writes_s1(self) -> None:
        by_name = {c["name"]: c for c in self.pod["initContainers"]}
        for name in ("catalog", "shard-add"):
            names = {e["name"] for e in by_name[name]["env"]}
            self.assertNotIn("RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE", names)
            self.assertIn("RUSTDRIVE_DATABASE__CATALOG__URL_FILE", names)

    def test_the_organizations_come_from_the_issuer_configmap(self) -> None:
        keys = [
            e["valueFrom"]["configMapKeyRef"]["key"]
            for c in self.pod["initContainers"] for e in c["env"] if e["name"] == "ORG"
        ]
        self.assertEqual(keys, ["org", "org_s1"])

    def test_kind_up_checks_the_pinned_tool_versions(self) -> None:
        text = KIND_UP.read_text()
        for key in ("OPS_KIND_VERSION", "OPS_KUBECTL_VERSION", "OPS_HELM_VERSION"):
            self.assertIn(key, text)
        self.assertIn("KIND_ALLOW_SYSTEM_TOOLS", text)

    def test_smoke_reads_after_write_with_the_consistency_token(self) -> None:
        # Decision S7: a read without the token may go to the 2 s delayed replica.
        text = SMOKE.read_text()
        self.assertIn("X-Rustdrive-Consistency", text)
        reads = [line for line in text.splitlines() if "/v1/files?parentId=" in line
                 or "/content\"" in line]
        self.assertEqual(len(reads), 2, reads)
        for line in reads:
            self.assertIn("$consistency", line)

    def test_smoke_expects_every_api_replica_of_the_deployment(self) -> None:
        self.assertIn("{.items[0].spec.replicas}", SMOKE.read_text())


if __name__ == "__main__":
    unittest.main()
