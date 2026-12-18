"""Tests for scripts/check_advisories.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import unittest
from pathlib import Path

from check_advisories import lock_files, packages, violations

ROOT = Path(__file__).resolve().parent.parent

LOCK = """
[[package]]
name = "bad"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "old"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "ours"
version = "0.1.0"
"""
KNOWN = {"bad": ["RUSTSEC-1"], "old": ["RUSTSEC-2"]}
DETAILS = {
    "RUSTSEC-1": {"summary": "overflow", "affected": [{"database_specific": {"informational": None}}]},
    "RUSTSEC-2": {"summary": "unmaintained", "affected": [{"database_specific": {"informational": "unmaintained"}}]},
}


def osv(path: str, body: dict | None = None) -> dict:
    """What osv.dev would answer."""
    if path != "querybatch":
        return DETAILS[path.removeprefix("vulns/")]
    names = [query["package"]["name"] for query in body["queries"]]
    return {"results": [{"vulns": [{"id": i} for i in KNOWN.get(name, [])]} for name in names]}


class Advisories(unittest.TestCase):
    def test_only_crates_from_the_registry_are_asked_about(self) -> None:
        self.assertEqual(packages(LOCK), [("bad", "1.0.0"), ("old", "2.0.0")])

    def test_a_vulnerability_fails_and_an_unmaintained_crate_does_not(self) -> None:
        self.assertEqual(violations([LOCK], {}, osv), ["bad 1.0.0: RUSTSEC-1 overflow"])

    def test_an_accepted_advisory_passes_until_nothing_needs_it(self) -> None:
        self.assertEqual(violations([LOCK], {"RUSTSEC-1": "not used"}, osv), [])
        stale = violations([LOCK], {"RUSTSEC-1": "not used", "RUSTSEC-9": "gone"}, osv)
        self.assertEqual(stale, ["RUSTSEC-9 is accepted but no locked crate has it: remove it"])

    def test_an_empty_lock_or_a_short_answer_is_not_a_pass(self) -> None:
        self.assertEqual(len(violations([""], {}, osv)), 1)
        with self.assertRaises(ValueError):
            violations([LOCK], {}, lambda *_: {"results": []})


if __name__ == "__main__":
    unittest.main()


class LockFiles(unittest.TestCase):
    def test_every_lock_file_is_checked_the_thumbnail_decoders_too(self) -> None:
        found = lock_files(ROOT)
        for lock in ["Cargo.lock", "crates/adapters/thumbnails-wasmtime/guest/Cargo.lock"]:
            self.assertIn(ROOT / lock, found)
