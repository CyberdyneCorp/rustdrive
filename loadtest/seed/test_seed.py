"""Tests of seed.py against a stand-in `rustdrive` CLI:
python3 -m unittest discover -s loadtest/seed -p 'test_*.py'"""

from __future__ import annotations

import json
import os
import stat
import tempfile
import textwrap
import unittest
from pathlib import Path

import seed

PROFILE = {
    "name": "tiny",
    "seed": {"listing_files": 3, "download_files": 2, "download_file_mib": 1, "page_size": 100},
}

# Records each call (argv, whether the token file exists, the token store it may use) and answers `ls` from a JSON map.
FAKE_CLI = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    args = sys.argv[1:]
    tokens = os.path.join(os.environ["XDG_CONFIG_HOME"], "rustdrive", "tokens.json")
    with open(os.environ["FAKE_CALLS"], "a") as calls:
        calls.write(json.dumps({
            "args": args,
            "tokens": os.path.exists(tokens),
            "token_store": os.environ.get("RUSTDRIVE_TOKEN_STORE"),
            "insecure_hosts": os.environ.get("RUSTDRIVE_INSECURE_HTTP_HOSTS"),
        }) + "\\n")
    if "ls" in args:
        print(json.dumps(json.load(open(os.environ["FAKE_LS"]))[args[-1]]))
    """
)


def node(name, node_id, kind="file", size=0):
    return {"id": node_id, "name": name, "kind": kind, "size": size, "modifiedAt": "2026-12-06T00:00:00Z"}


def listings(listing_files=3, download_files=2):
    return {
        "drive:/loadtest-tiny": [
            node("download", "d0", "folder"),
            node("listing", "l0", "folder"),
            node("uploads", "u0", "folder"),
        ],
        "drive:/loadtest-tiny/listing": [node(f"file-{i:05}.txt", f"l{i + 1}") for i in range(listing_files)],
        "drive:/loadtest-tiny/download": [
            node(f"large-{i:03}.bin", f"d{i + 1}", size=1 << 20) for i in reversed(range(download_files))
        ],
    }


class SeedTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.cli_path = self.root / "rustdrive"
        self.cli_path.write_text(FAKE_CLI)
        self.cli_path.chmod(0o755)
        self.calls = self.root / "calls.jsonl"
        self.ls = self.root / "ls.json"
        os.environ["FAKE_CALLS"] = str(self.calls)
        os.environ["FAKE_LS"] = str(self.ls)

    def tearDown(self):
        self.tmp.cleanup()

    def cli(self):
        home = self.root / "home"
        seed.write_token_file(home / "config", "http://lb:8080/", "tok")
        return seed.Cli(str(self.cli_path), "http://lb:8080", home)

    def recorded(self):
        return [json.loads(line) for line in self.calls.read_text().splitlines()]

    def test_token_file_is_a_private_session_for_the_server(self):
        config = self.root / "config"
        seed.write_token_file(config, "http://lb:8080/", "secret-token")
        path = config / "rustdrive" / "tokens.json"
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        session = json.loads(path.read_text())["sessions"]["http://lb:8080"]
        self.assertEqual(session["server"], "http://lb:8080")
        self.assertEqual(session["tokens"], {"accessToken": "secret-token"})

    def test_tree_is_deterministic_and_not_rewritten(self):
        tree = self.root / "tree"
        seed.build_tree(tree, PROFILE["seed"])
        listing = sorted(p.name for p in (tree / "listing").iterdir())
        self.assertEqual(listing, ["file-00000.txt", "file-00001.txt", "file-00002.txt"])
        large = tree / "download" / "large-001.bin"
        self.assertEqual(large.stat().st_size, 1 << 20)
        self.assertTrue((tree / "uploads").is_dir())
        first = large.read_bytes()
        self.assertNotEqual(first, (tree / "download" / "large-000.bin").read_bytes())

        mtime = large.stat().st_mtime_ns
        seed.build_tree(tree, PROFILE["seed"])
        self.assertEqual(large.stat().st_mtime_ns, mtime, "an existing file is kept")
        large.unlink()
        seed.build_tree(tree, PROFILE["seed"])
        self.assertEqual(large.read_bytes(), first, "regenerated content is the same")

    def test_seeding_syncs_the_tree_and_reports_the_ids(self):
        self.ls.write_text(json.dumps(listings()))
        seeded = seed.seed_server(self.cli(), self.root / "work", PROFILE)

        self.assertEqual(seeded["listing"], {"folder_id": "l0", "children": 3})
        self.assertEqual(seeded["uploads"], {"folder_id": "u0"})
        self.assertEqual(
            seeded["download"]["files"],
            [
                {"id": "d1", "name": "large-000.bin", "size": 1 << 20},
                {"id": "d2", "name": "large-001.bin", "size": 1 << 20},
            ],
        )
        calls = self.recorded()
        tree = str(self.root / "work" / "tree")
        self.assertTrue(all(call["tokens"] for call in calls), "every call is signed in")
        self.assertTrue(
            all(call["token_store"] == "file" for call in calls),
            "the CLI never reaches the keychain, where the operator's own session may be",
        )
        prefix = ["--server", "http://lb:8080", "--json"]
        self.assertEqual(calls[0]["args"], prefix + ["sync", tree, "drive:/loadtest-tiny"])
        self.assertEqual(
            calls[1]["args"],
            prefix + ["sync", "--delete", f"{tree}/listing", "drive:/loadtest-tiny/listing"],
        )
        self.assertEqual(
            calls[2]["args"],
            prefix + ["sync", "--delete", f"{tree}/download", "drive:/loadtest-tiny/download"],
        )

    def test_a_folder_that_does_not_match_the_profile_fails(self):
        self.ls.write_text(json.dumps(listings(listing_files=2)))
        with self.assertRaises(SystemExit) as raised:
            seed.seed_server(self.cli(), self.root / "work", PROFILE)
        self.assertIn("2 listing and 2 download files", str(raised.exception))

    def test_plain_http_is_allowed_for_the_server_host_only_when_asked(self):
        # Regression: the kind chaos run seeds through http://rustdrive-api:8080 from inside the
        # cluster, which the CLI refuses unless the host is listed.
        os.environ["RUSTDRIVE_INSECURE_HTTP_HOSTS"] = "inherited.example"
        self.addCleanup(os.environ.pop, "RUSTDRIVE_INSECURE_HTTP_HOSTS", None)
        self.ls.write_text(json.dumps({"drive:/": []}))
        home = self.root / "home"
        seed.Cli(str(self.cli_path), "http://rustdrive-api:8080", home).run("ls", "drive:/")
        seed.Cli(str(self.cli_path), "http://rustdrive-api:8080/", home, insecure_http=True).run("ls", "drive:/")
        self.assertEqual([call["insecure_hosts"] for call in self.recorded()], [None, "rustdrive-api:8080"])

    def test_server_host_keeps_the_port_and_brackets_ipv6(self):
        self.assertEqual(seed.server_host("http://rustdrive-api:8080/"), "rustdrive-api:8080")
        self.assertEqual(seed.server_host("http://drive.test"), "drive.test")
        self.assertEqual(seed.server_host("http://[fd00::1]:9000"), "[fd00::1]:9000")
        with self.assertRaises(SystemExit):
            seed.server_host("not a url")

    def test_a_failing_command_names_it(self):
        self.cli_path.write_text("#!/bin/sh\necho 'not signed in' >&2\nexit 3\n")
        with self.assertRaises(SystemExit) as raised:
            self.cli().run("ls", "drive:/")
        self.assertIn("`rustdrive ls drive:/` failed (3): not signed in", str(raised.exception))


if __name__ == "__main__":
    unittest.main()
