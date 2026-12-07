"""Tests for the kind and Kubernetes manifest checks of scripts/check_image_pins.py.

Run with `python3 -m unittest discover -s scripts`. They need PyYAML, as the script does, and
skip without it (the image-pins CI job installs it and runs them).
"""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

try:
    import yaml  # noqa: F401
except ImportError as missing:
    raise unittest.SkipTest("PyYAML is not installed") from missing

from check_image_pins import check

DIGEST = "sha256:" + "b" * 64

KIND_CLUSTER = f"""
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
    image: kindest/node:v1.34.0@{DIGEST}
"""

POSTGRES = """
apiVersion: v1
kind: Service
metadata: {{name: postgres}}
---
apiVersion: apps/v1
kind: StatefulSet
spec:
  template:
    spec:
      initContainers:
        - name: init
          image: {init}
      containers:
        - name: postgres
          image: {main}
"""


def errors_for(text: str, name: str = "manifest.yaml") -> list[str]:
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / name
        path.write_text(text)
        return check(path)


class ManifestPins(unittest.TestCase):
    def test_a_kind_node_with_tag_and_digest_passes(self) -> None:
        self.assertEqual(errors_for(KIND_CLUSTER), [])

    def test_every_container_of_every_document_is_checked(self) -> None:
        pinned = f"postgres:18.1-trixie@{DIGEST}"
        self.assertEqual(errors_for(POSTGRES.format(init=pinned, main=pinned)), [])
        found = errors_for(POSTGRES.format(init="busybox:1.37.0", main="postgres:latest"))
        self.assertEqual(len(found), 2, found)
        self.assertIn("'busybox:1.37.0' has no @sha256 digest", found[0])
        self.assertIn("floating tag 'latest'", found[1])

    def test_the_locally_built_rustdrive_image_is_exempt(self) -> None:
        text = POSTGRES.format(init="rustdrive-test-tools:ci", main="rustdrive:ci")
        self.assertEqual(errors_for(text), [])
        found = errors_for(POSTGRES.format(init="ghcr.io/x/rustdrive:ci", main="rustdrive:ci"))
        self.assertEqual(len(found), 1, found)

    def test_a_manifest_without_images_fails(self) -> None:
        found = errors_for("apiVersion: v1\nkind: ConfigMap\ndata: {a: b}\n")
        self.assertEqual(len(found), 1)
        self.assertIn("no images found", found[0])

    def test_compose_files_are_still_checked_as_compose(self) -> None:
        found = errors_for("services:\n  db:\n    image: postgres\n", "compose.yaml")
        self.assertEqual(len(found), 1)
        self.assertIn("service 'db'", found[0])


if __name__ == "__main__":
    unittest.main()
