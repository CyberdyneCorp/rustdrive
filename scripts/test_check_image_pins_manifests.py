"""Tests for the Kubernetes-manifest rules of scripts/check_image_pins.py (deploy/kind, decision
S20): python3 -m unittest discover -s scripts. Needs PyYAML, like the script."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

try:
    import yaml  # noqa: F401
except ImportError as missing:
    raise unittest.SkipTest("check_image_pins.py needs PyYAML") from missing

from check_image_pins import check

ROOT = Path(__file__).resolve().parent.parent
DIGEST = "sha256:" + "b" * 64


def errors_for(text: str) -> list[str]:
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "manifest.yaml"
        path.write_text(text)
        return check(path)


def pod(image: str, policy: str = "") -> str:
    pull = f"\n          imagePullPolicy: {policy}" if policy else ""
    return f"""apiVersion: v1
kind: Service
metadata: {{name: a}}
---
apiVersion: apps/v1
kind: Deployment
spec:
  template:
    spec:
      initContainers:
        - name: init
          image: busybox:1.37.0@{DIGEST}
      containers:
        - name: main
          image: {image}{pull}
"""


class ManifestPins(unittest.TestCase):
    def test_tag_and_digest_pass(self) -> None:
        self.assertEqual(errors_for(pod(f"postgres:17-alpine@{DIGEST}")), [])

    def test_a_tag_without_digest_fails(self) -> None:
        found = errors_for(pod("postgres:17.6-alpine"))
        self.assertEqual(len(found), 1)
        self.assertIn("has no @sha256 digest", found[0])

    def test_a_floating_tag_fails_even_with_a_digest(self) -> None:
        found = errors_for(pod(f"vault:latest@{DIGEST}"))
        self.assertEqual(len(found), 1)
        self.assertIn("floating tag", found[0])

    def test_init_containers_are_checked(self) -> None:
        text = pod(f"postgres:17-alpine@{DIGEST}").replace(f"busybox:1.37.0@{DIGEST}", "busybox")
        found = errors_for(text)
        self.assertEqual(len(found), 1)
        self.assertIn("'busybox' has no tag", found[0])

    def test_a_local_image_that_is_never_pulled_is_exempt(self) -> None:
        self.assertEqual(errors_for(pod("rustdrive-test-tools:dev", "Never")), [])
        self.assertEqual(len(errors_for(pod("rustdrive-test-tools:dev", "IfNotPresent"))), 1)

    def test_kind_cluster_node_images_are_checked(self) -> None:
        config = "kind: Cluster\napiVersion: kind.x-k8s.io/v1alpha4\nnodes:\n"
        self.assertEqual(errors_for(config + f"  - role: worker\n    image: kindest/node:v1.37.0@{DIGEST}\n"), [])
        self.assertEqual(len(errors_for(config + "  - role: worker\n    image: kindest/node:v1.37.0\n")), 1)

    def test_compose_files_keep_their_rules(self) -> None:
        self.assertEqual(errors_for("services:\n  db:\n    image: postgres:17.6\n"), [])
        self.assertIn("no services found", errors_for("x: 1\n")[0])

    def test_the_kind_manifests_pass(self) -> None:
        for path in sorted((ROOT / "deploy" / "kind").glob("*.yaml")):
            self.assertEqual(check(path), [], path.name)


if __name__ == "__main__":
    unittest.main()
