"""Tests for scripts/check_image_pins.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from check_image_pins import check_dockerfile, is_dockerfile

DIGEST = "sha256:" + "a" * 64


def errors_for(text: str) -> list[str]:
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "Dockerfile"
        path.write_text(text)
        return check_dockerfile(path)


class DockerfilePins(unittest.TestCase):
    def test_tag_and_digest_pass(self) -> None:
        self.assertEqual(errors_for(f"FROM rust:1.100.0-trixie@{DIGEST} AS builder\n"), [])

    def test_a_tag_without_digest_fails(self) -> None:
        found = errors_for("FROM rust:1.100.0-trixie AS builder\n")
        self.assertEqual(len(found), 1)
        self.assertIn("has no @sha256 digest", found[0])

    def test_a_digest_without_tag_fails(self) -> None:
        self.assertIn("has no tag", errors_for(f"FROM rust@{DIGEST}\n")[0])

    def test_a_floating_tag_fails_even_with_a_digest(self) -> None:
        self.assertIn("floating tag", errors_for(f"FROM debian:latest@{DIGEST}\n")[0])

    def test_earlier_stages_are_not_images(self) -> None:
        text = f"FROM rust:1.100.0@{DIGEST} AS builder\nFROM builder AS tools\nFROM Tools\n"
        self.assertEqual(errors_for(text), [])

    def test_platform_flags_are_skipped(self) -> None:
        self.assertEqual(errors_for(f"FROM --platform=$BUILDPLATFORM rust:1.100.0@{DIGEST}\n"), [])

    def test_a_file_without_from_fails(self) -> None:
        self.assertIn("no FROM line", errors_for("RUN true\n")[0])

    def test_dockerfiles_are_recognised_by_name(self) -> None:
        self.assertTrue(is_dockerfile(Path("deploy/image/Dockerfile")))
        self.assertTrue(is_dockerfile(Path("tools.Dockerfile")))
        self.assertFalse(is_dockerfile(Path("deploy/compose.yaml")))

    def test_the_committed_dockerfile_is_pinned(self) -> None:
        root = Path(__file__).resolve().parent.parent
        self.assertEqual(check_dockerfile(root / "deploy" / "image" / "Dockerfile"), [])


if __name__ == "__main__":
    unittest.main()
