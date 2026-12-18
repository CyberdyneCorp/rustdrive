"""Tests for scripts/check_version_accounting.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from check_version_accounting import violations

APP = "crates/application/src"


class VersionAccounting(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, rel: str, text: str) -> None:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def test_the_repository_passes(self) -> None:
        repo = Path(__file__).resolve().parent.parent
        self.assertEqual(violations(repo), [])

    def test_a_direct_call_in_a_use_case_fails(self) -> None:
        self.write(f"{APP}/usecases/tree/copy.rs", "fn f() {\n    tx.blobs().add_refs(t, b, 1);\n}\n")
        found = violations(self.root)
        self.assertEqual(len(found), 1)
        self.assertIn("usecases/tree/copy.rs:2", found[0])

    def test_a_split_call_fails(self) -> None:
        self.write(f"{APP}/usecases/upload/commit.rs", "tx.blobs()\n    .add_refs (t, b, 1)\n")
        self.assertEqual(len(violations(self.root)), 1)

    def test_the_wrappers_tests_fakes_and_definitions_pass(self) -> None:
        self.write(f"{APP}/content/accounting.rs", "tx.blobs().add_refs(t, b, 1);\n")
        self.write(f"{APP}/content/tests.rs", "tx.blobs().add_refs(t, b, 1);\n")
        self.write(f"{APP}/usecases/keys/testing.rs", "tx.blobs().add_refs(t, b, 1);\n")
        self.write(f"{APP}/thumbnails/contract.rs", "tx.blobs().add_refs(t, b, 1);\n")
        self.write(f"{APP}/fakes/blob_repo.rs", "self.add_refs(t, b, 1);\n")
        self.write("crates/adapters/postgres/tests/blobs.rs", "tx.add_refs(t, b, 1);\n")
        self.write(f"{APP}/ports/blob_repo.rs", "async fn add_refs(&mut self);\n")
        self.assertEqual(violations(self.root), [])

    def test_comments_are_ignored(self) -> None:
        self.write(f"{APP}/usecases/versions/delete.rs", "// was: tx.blobs().add_refs(t, b, -1)\n")
        self.assertEqual(violations(self.root), [])


if __name__ == "__main__":
    unittest.main()
