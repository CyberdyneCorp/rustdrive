"""Tests for scripts/check_plaintext_boundary.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from check_plaintext_boundary import violations

USECASES = "crates/application/src/usecases"


class PlaintextBoundary(unittest.TestCase):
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

    def test_a_pin_that_decrypts_fails(self) -> None:
        self.write(f"{USECASES}/ipfs/pin.rs", "use crate::content::read::read_range;\n")
        found = violations(self.root)
        self.assertEqual(len(found), 1)
        self.assertIn("ipfs/pin.rs", found[0])

    def test_an_adapter_that_decrypts_fails(self) -> None:
        self.write("crates/adapters/arweave/src/transport.rs", "let s = PlainStream::new();\n")
        self.assertEqual(len(violations(self.root)), 1)

    def test_the_download_use_case_counts_as_the_reader(self) -> None:
        self.write(f"{USECASES}/arweave/upload.rs", "use crate::usecases::download::open;\n")
        self.assertEqual(len(violations(self.root)), 1)

    def test_the_publish_paths_may_decrypt(self) -> None:
        for rel in ["sites/build.rs", "sites/serve.rs", "arweave/anchor_file.rs"]:
            self.write(f"{USECASES}/{rel}", "use crate::content::read_range;\n")
        self.assertEqual(violations(self.root), [])

    def test_only_the_build_builds_plaintext_carriers(self) -> None:
        self.write(f"{USECASES}/sites/build.rs", "impl PlaintextSource for File {}\n")
        self.write(f"{USECASES}/sites/publish.rs", "let d = ItemData::Plaintext(src);\n")
        self.write(f"{USECASES}/arweave/archive.rs", "impl crate::publishing::PlaintextSource for X {}\n")
        found = violations(self.root)
        self.assertEqual(len(found), 2)
        self.assertTrue(all("plaintext carrier" in f for f in found))

    def test_comments_are_ignored(self) -> None:
        self.write(f"{USECASES}/ipfs/pin.rs", "//! Never calls `read_range`.\nfn pin() {}\n")
        self.assertEqual(violations(self.root), [])

    def test_block_comments_are_ignored(self) -> None:
        self.write(f"{USECASES}/ipfs/pin.rs", "/* uses no `PlainStream` */ fn pin() {}\n")
        self.assertEqual(violations(self.root), [])

    def test_a_url_does_not_hide_the_rest_of_its_line(self) -> None:
        line = 'let u = "http://gw"; let s = read_range(&tx, id);\n'
        self.write("crates/adapters/ipfs-kubo/src/rpc.rs", line)
        self.write(f"{USECASES}/arweave/upload.rs", 'let u = r#"https://gw"#; let d: Dek = k;\n')
        self.assertEqual(len(violations(self.root)), 2)

    def test_a_quote_char_does_not_open_a_string(self) -> None:
        self.write(f"{USECASES}/ipfs/pin.rs", "let q = '\"'; let s = PlainStream::new();\n")
        self.assertEqual(len(violations(self.root)), 1)


if __name__ == "__main__":
    unittest.main()
