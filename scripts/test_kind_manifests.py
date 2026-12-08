"""Static checks of the kind test environment (deploy/kind, task 4.8): python3 -m unittest
discover -s scripts. Plain text parsing, no PyYAML, so the checks run wherever the other script
tests do. scripts/kind_up.sh, deploy/kind/smoke.sh and scripts/kind_down.sh exercise the same
files against a real cluster."""

from __future__ import annotations

import os
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
KIND = ROOT / "deploy" / "kind"
MANIFESTS = sorted(p for p in KIND.glob("*.yaml") if p.name != "cluster.yaml")
LOCAL_IMAGE = "rustdrive-test-tools:dev"
IMAGE = re.compile(r"^\s*(?:-\s+)?image:\s*(\S+)\s*$", re.MULTILINE)
SECRET_REF = re.compile(r"secretKeyRef:\s*\{name:\s*([a-z0-9-]+),")
ENSURED = re.compile(r"^\s*ensure_secret\s+([a-z0-9-]+)\s", re.MULTILINE)


def images(path: Path) -> list[str]:
    return IMAGE.findall(path.read_text())


def compose_images() -> set[str]:
    text = (ROOT / "deploy" / "compose.yaml").read_text()
    anchored = re.findall(r"&\S+\s+(\S+@sha256:[0-9a-f]{64})", text)
    return set(images(ROOT / "deploy" / "compose.yaml")) | set(anchored)


class Cluster(unittest.TestCase):
    text = (KIND / "cluster.yaml").read_text()

    def test_one_control_plane_and_three_workers_named_for_phase_7(self) -> None:
        self.assertEqual(re.findall(r"role:\s*(\S+)", self.text), ["control-plane"] + ["worker"] * 3)
        self.assertRegex(self.text, r"(?m)^name: rustdrive-p7$")

    def test_every_node_uses_one_image_pinned_by_digest(self) -> None:
        node_images = set(images(KIND / "cluster.yaml"))
        self.assertEqual(len(node_images), 1, node_images)
        self.assertRegex(node_images.pop(), r"^kindest/node:v[0-9.]+@sha256:[0-9a-f]{64}$")

    def test_the_node_image_is_the_ops_tools_pin(self) -> None:
        pins = ROOT / "deploy" / "ops-tools.env"
        if not pins.exists():
            self.skipTest("deploy/ops-tools.env not merged yet (W1-EARLY)")
        pinned = re.search(r"^OPS_KIND_NODE_IMAGE=(\S+)$", pins.read_text(), re.MULTILINE)
        self.assertIsNotNone(pinned)
        self.assertEqual(set(images(KIND / "cluster.yaml")), {pinned.group(1)})


class Dependencies(unittest.TestCase):
    def test_images_reuse_the_compose_digests(self) -> None:
        known = compose_images()
        for path in MANIFESTS:
            for image in images(path):
                if image != LOCAL_IMAGE:
                    self.assertIn(image, known, f"{path.name}: {image} is not a compose.yaml image")

    def test_only_the_local_image_is_never_pulled(self) -> None:
        for path in MANIFESTS:
            text = path.read_text()
            for match in IMAGE.finditer(text):
                following = text[match.end():].split("\n", 2)[1]
                never = "imagePullPolicy: Never" in following
                self.assertEqual(never, match.group(1) == LOCAL_IMAGE, f"{path.name}: {match.group(1)}")

    def test_every_container_has_a_memory_limit(self) -> None:
        for path in MANIFESTS:
            text = path.read_text()
            self.assertEqual(
                len(images(path)), len(re.findall(r"limits:\s*\{memory:", text)), path.name
            )

    def test_the_replica_applies_wal_two_seconds_late(self) -> None:
        text = (KIND / "postgres.yaml").read_text()
        self.assertIn('"recovery_min_apply_delay=2s"', text)
        self.assertIn("pg_basebackup -h postgres -U replicator", text)

    def test_rustfs_runs_four_erasure_coded_pods(self) -> None:
        text = (KIND / "rustfs.yaml").read_text()
        self.assertIn("replicas: 4", text)
        self.assertIn("http://rustfs-{0...3}.rustfs-hl:9000/data", text)

    def test_kind_up_creates_every_secret_the_manifests_and_values_name(self) -> None:
        ensured = set(ENSURED.findall((ROOT / "scripts" / "kind_up.sh").read_text()))
        needed = {name for path in MANIFESTS for name in SECRET_REF.findall(path.read_text())}
        reference = ROOT / "deploy" / "helm" / "rustdrive" / "ci" / "reference.yaml"
        if reference.exists():
            needed |= set(re.findall(r"secretName:\s*([a-z0-9-]+)", reference.read_text()))
        self.assertTrue(needed)
        self.assertLessEqual(needed, ensured)


class Scripts(unittest.TestCase):
    def test_scripts_are_executable(self) -> None:
        for path in ("scripts/kind_up.sh", "scripts/kind_down.sh", "deploy/kind/smoke.sh"):
            self.assertTrue(os.access(ROOT / path, os.X_OK), path)

    def test_kind_up_applies_every_manifest(self) -> None:
        text = (ROOT / "scripts" / "kind_up.sh").read_text()
        applied = re.search(r"for file in ([a-z -]+); do\n\s+kubectl -n \"\$namespace\" apply", text)
        self.assertIsNotNone(applied)
        self.assertEqual(sorted(applied.group(1).split()), sorted(p.stem for p in MANIFESTS))


if __name__ == "__main__":
    unittest.main()
