"""Checks of client.yaml and values.yaml: python3 -m unittest discover -s loadtest/chaos"""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
IMAGE = re.compile(r"^\s*image:\s*(\S+)\s*$", re.MULTILINE)
PINNED = re.compile(r"^[\w./-]+:(?P<tag>[\w.-]+)@sha256:[0-9a-f]{64}$")
FLOATING = {"latest", "stable", "edge", "main", "nightly", "dev"}


class ClientManifestTest(unittest.TestCase):
    text = (HERE / "client.yaml").read_text()

    def test_every_image_is_pinned_by_tag_and_digest(self):
        images = IMAGE.findall(self.text)
        self.assertEqual(len(images), 3)
        for image in images:
            match = PINNED.match(image)
            self.assertIsNotNone(match, image)
            self.assertNotIn(match["tag"], FLOATING, image)

    def test_postgres_is_the_compose_image(self):
        compose = (HERE.parents[1] / "deploy" / "compose.yaml").read_text()
        postgres = next(image for image in IMAGE.findall(self.text) if image.startswith("postgres:"))
        self.assertIn(postgres, compose)

    def test_names_carry_the_phase_7_prefix(self):
        names = re.findall(r"^  name: (\S+)$", self.text, re.MULTILINE)
        self.assertEqual(names, ["rustdrive-p7-chaos-client", "rustdrive-p7-chaos-receiver"])

    def test_the_database_secret_is_filled_in_by_run_sh(self):
        self.assertIn("{name: __DATABASE_SECRET__, key: __DATABASE_KEY__}", self.text)
        self.assertIn("__DATABASE_SECRET__", (HERE / "run.sh").read_text())


class WorkflowTest(unittest.TestCase):
    workflow = (HERE.parents[1] / ".github" / "workflows" / "scale.yml").read_text()

    def test_run_steps_use_bash_with_pipefail(self):
        # Without `shell: bash` Actions runs `bash -e {0}`: no pipefail, so `cargo test | tee`
        # would pass whatever the test did.
        self.assertRegex(self.workflow, r"(?m)^defaults:\n  run:\n    shell: bash$")
        self.assertIn("| tee ", self.workflow)

    def test_pull_requests_run_the_harness_when_its_inputs_change(self):
        for path in ("loadtest/chaos/**", "tests/events/receiver.py", "deploy/compose.yaml", "docs/api/webhooks.md"):
            self.assertIn(f"      - {path}\n", self.workflow)


class ValuesTest(unittest.TestCase):
    def test_the_chaos_secret_is_the_one_scale_yml_creates(self):
        values = (HERE / "values.yaml").read_text()
        self.assertIn("{secretName: rustdrive-p7-chaos, key: pyloros_client_secret}", values)
        workflow = (HERE.parents[1] / ".github" / "workflows" / "scale.yml").read_text()
        self.assertIn("create secret generic rustdrive-p7-chaos", workflow)
        self.assertIn("--from-literal=pyloros_client_secret=", workflow)


if __name__ == "__main__":
    unittest.main()
