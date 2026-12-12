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
        # A primary alone: no replica StatefulSet and no physical replication role (phase 9
        # adds logical replication, LogicalReplication below).
        sets = [d["metadata"]["name"] for d in docs_s1 if d["kind"] == "StatefulSet"]
        self.assertEqual(sets, ["postgres-s1"])
        self.assertNotIn("replicator", (KIND / "postgres-s1.yaml").read_text())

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
        # The catalog, both shards' URLs, and both shards' replication URLs (phase 9).
        self.assertEqual(len(refs), 5)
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


PEERS = KIND / "postgres-peers.yaml"
PRIMARIES = {"postgres", "postgres-s1"}
LOGICAL_ARGS = {
    "wal_level=logical", "max_replication_slots=16", "max_wal_senders=16",
    "max_slot_wal_keep_size=1GB", "ssl=on", "ssl_cert_file=/etc/postgresql/tls/tls.crt",
    "ssl_key_file=/etc/postgresql/tls/tls.key",
}


def statefulsets() -> dict[str, dict]:
    return {
        d["metadata"]["name"]: d
        for path in (KIND / "postgres.yaml", KIND / "postgres-s1.yaml")
        for d in docs(path) if d["kind"] == "StatefulSet"
    }


def server_settings(statefulset: dict) -> dict[str, str]:
    """The `-c name=value` arguments of the postgres container."""
    container = next(c for c in statefulset["spec"]["template"]["spec"]["containers"]
                     if c["name"] == "postgres")
    args = container["args"]
    assert set(args[0::2]) == {"-c"}, args
    return dict(arg.split("=", 1) for arg in args[1::2])


class LogicalReplication(unittest.TestCase):
    """Phase 9 (task 8.2, decision L19): both shard servers are logical-replication peers with
    TLS, the replication role and a NetworkPolicy between them."""

    def test_both_primaries_run_logical_replication_with_tls(self) -> None:
        sets = statefulsets()
        for name in PRIMARIES:
            settings = server_settings(sets[name])
            pairs = {f"{k}={v}" for k, v in settings.items()}
            self.assertLessEqual(LOGICAL_ARGS, pairs, name)

    def test_the_replica_keeps_up_with_the_primary_settings(self) -> None:
        # A hot standby refuses to start with fewer WAL senders than its primary.
        sets = statefulsets()
        primary = int(server_settings(sets["postgres"])["max_wal_senders"])
        replica = server_settings(sets["postgres-replica"])
        self.assertGreaterEqual(int(replica["max_wal_senders"]), primary)
        self.assertEqual(replica["ssl"], "on")

    def test_every_server_mounts_the_tls_secret_readable_by_its_group_only(self) -> None:
        # Owned by root, group 70 (fsGroup), 0640: what PostgreSQL accepts for a key file.
        for name, statefulset in statefulsets().items():
            pod = statefulset["spec"]["template"]["spec"]
            volume = next(v for v in pod["volumes"] if v["name"] == "tls")
            self.assertEqual(volume["secret"], {"secretName": "postgres-tls", "defaultMode": 0o640}, name)
            self.assertEqual(pod["securityContext"]["fsGroup"], 70, name)
            mounts = pod["containers"][0]["volumeMounts"]
            self.assertIn({"name": "tls", "mountPath": "/etc/postgresql/tls", "readOnly": True}, mounts)

    def test_the_network_policy_limits_the_primaries_egress_to_each_other(self) -> None:
        policy = docs(PEERS)[0]
        self.assertEqual(policy["kind"], "NetworkPolicy")
        spec = policy["spec"]
        self.assertEqual(spec["policyTypes"], ["Egress"])
        selector = {e["key"]: set(e["values"]) for e in spec["podSelector"]["matchExpressions"]}
        self.assertEqual(selector, {"app.kubernetes.io/name": PRIMARIES,
                                    "app.kubernetes.io/component": {"primary"}})
        peers, dns = spec["egress"]
        self.assertEqual(peers["ports"], [{"protocol": "TCP", "port": 5432}])
        self.assertEqual(peers["to"], [{"podSelector": spec["podSelector"]}])
        self.assertEqual({p["port"] for p in dns["ports"]}, {53})
        self.assertEqual(dns["to"][0]["podSelector"], {"matchLabels": {"k8s-app": "kube-dns"}})
        # Both servers' pods match it; the replica does not.
        sets = statefulsets()
        for name in PRIMARIES:
            labels = sets[name]["spec"]["template"]["metadata"]["labels"]
            self.assertIn(labels["app.kubernetes.io/name"], PRIMARIES)
            self.assertEqual(labels["app.kubernetes.io/component"], "primary")
        replica = sets["postgres-replica"]["spec"]["template"]["metadata"]["labels"]
        self.assertNotEqual(replica["app.kubernetes.io/component"], "primary")

    def test_kind_up_creates_the_role_before_the_migrations_and_admits_it_over_tls_only(self) -> None:
        text = KIND_UP.read_text()
        self.assertIn("ensure_logical_replication postgres-0\nensure_logical_replication postgres-s1-0\n", text)
        # Before the catalog-init Job migrates the shards, so migration 1204 grants the role.
        self.assertLess(text.index("\nensure_logical_replication postgres-s1-0\n"), text.index("\ninit_catalog\n"))
        for line in ("hostnossl all rustdrive_replication all reject",
                     "hostssl rustdrive rustdrive_replication $1 scram-sha-256",
                     "host all rustdrive_replication all reject"):
            self.assertIn(line, text)
        self.assertIn("LOGIN REPLICATION NOSUPERUSER", text)
        self.assertIn("NOBYPASSRLS", text)

    def test_replication_urls_verify_the_server(self) -> None:
        text = KIND_UP.read_text()
        self.assertIn('query="sslmode=verify-full&sslrootcert=$tls_dir/ca.crt"', text)
        code = [line for line in text.splitlines() if not line.lstrip().startswith("#")]
        self.assertEqual(sum(line.count("sslmode=") for line in code), 1)
        for name, host in (("rustdrive-replication-s0", "@postgres:5432/rustdrive?$query"),
                           ("rustdrive-replication-s1", "@postgres-s1:5432/rustdrive?$query")):
            line = re.search(rf"^\s*ensure_secret {name} url \\\n(.+)$", text, re.MULTILINE)
            self.assertIsNotNone(line, name)
            self.assertIn(host, line.group(1))
            self.assertIn("$replication_role:", line.group(1))

    def test_the_worker_pods_get_both_replication_urls(self) -> None:
        shards = yaml.safe_load(KIND_VALUES.read_text())["database"]["shards"]
        for shard in ("s0", "s1"):
            self.assertEqual(shards[shard]["replicationUrlSecret"],
                             {"secretName": f"rustdrive-replication-{shard}", "key": "url"})
            # The move-admin connection defaults to the shard's url (a superuser on kind).
            self.assertNotIn("moveAdminUrlSecret", shards[shard])

    def test_smoke_checks_the_path_and_replication_both_ways(self) -> None:
        text = SMOKE.read_text()
        for line in ("check_replication s0 s1", "check_replication s1 s0",
                     "peer_path postgres-s1-0 rustdrive-replication-s0",
                     "peer_path postgres-0 rustdrive-replication-s1", "isolated"):
            self.assertIn(f"\n{line}\n", text)
        self.assertIn("rustdrive admin shard check-replication", text)
        self.assertIn("app.kubernetes.io/component=worker", text)

    def test_smoke_refusal_without_tls_comes_from_pg_hba(self) -> None:
        """Regression: any psql failure (a wrong password, no server) passed the check."""
        text = SMOKE.read_text()
        self.assertIn("grep -q 'pg_hba.conf rejects connection'", text)
        self.assertIn("hostnossl all rustdrive_replication all reject", KIND_UP.read_text())

    def test_smoke_checks_the_egress_policy_on_both_primaries(self) -> None:
        """Regression: only shard s1's primary was probed."""
        self.assertIn("for pod in postgres-0 postgres-s1-0; do", SMOKE.read_text())

    def test_the_phase8_move_under_load_stays_fenced(self) -> None:
        """Regression: with both shards' replicationUrlSecret, `--mode auto` moved online and the
        phase-8 fenced scenario stopped testing a fenced move."""
        script = ROOT / "loadtest" / "chaos" / "move_under_load.sh"
        calls = [line for line in script.read_text().splitlines()
                 if "tenant move " in line and not line.lstrip().startswith("#")]
        self.assertEqual(len(calls), 1)
        self.assertIn("--mode fenced", calls[0])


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
        self.assertEqual(refs["ORG_S1"], {"name": "test-issuer", "key": "org_s1"})

    def test_the_issuer_mints_tokens_for_the_phase9_chaos_organizations(self) -> None:
        """loadtest/chaos/online.sh reads the tokens of <org>-p9a, -p9b and -p9c."""
        issuer = next(c for c in containers(KIND / "test-issuer.yaml") if c["name"] == "issuer")
        values = {e["name"]: e.get("value") for e in issuer["env"]}
        self.assertEqual(values["TEST_ISSUER_EXTRA_ORGS"],
                         "$(ORG_S1),$(ORG_ID)-p9a,$(ORG_ID)-p9b,$(ORG_ID)-p9c")
        names = [e["name"] for e in issuer["env"]]
        # Kubernetes expands $(VAR) only for variables defined earlier in the list.
        for var in ("ORG_ID", "ORG_S1"):
            self.assertLess(names.index(var), names.index("TEST_ISSUER_EXTRA_ORGS"))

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
