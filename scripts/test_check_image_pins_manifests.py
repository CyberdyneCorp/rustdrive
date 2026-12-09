"""Tests for the kind and Kubernetes manifest checks of scripts/check_image_pins.py, and for
routing a Dockerfile to the FROM-line check rather than the manifest check.

Run with `python3 -m unittest discover -s scripts`. They need PyYAML, as the script does, and
skip without it (the gate-script CI job installs it and runs them).
"""

from __future__ import annotations

import contextlib
import io
import tempfile
import unittest
from pathlib import Path

try:
    import yaml  # noqa: F401
except ImportError as missing:
    raise unittest.SkipTest("PyYAML is not installed") from missing

from check_image_pins import check, main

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

    def test_a_dockerfile_goes_through_the_from_line_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "Dockerfile"
            path.write_text(f"FROM rust:1.96.0-trixie@{DIGEST} AS build\nFROM build\n")
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main([str(path)]), 0)
            path.write_text("FROM rust:latest\n")
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                self.assertEqual(main([str(path)]), 1)
            self.assertIn("FROM image 'rust:latest'", err.getvalue())
            self.assertNotIn("no images found", err.getvalue())


if __name__ == "__main__":
    unittest.main()
