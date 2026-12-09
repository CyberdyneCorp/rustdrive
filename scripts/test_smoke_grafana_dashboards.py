"""Tests for scripts/smoke_grafana_dashboards.py: python3 -m unittest discover -s scripts -p 'test_*dashboards.py'

Docker is never called: subprocess.run is replaced, so these check only the compose lifecycle.
"""

import subprocess
import unittest
from unittest import mock

import smoke_grafana_dashboards as smoke


def compose_verb(call) -> str:
    return call.args[0][len(smoke.COMPOSE)]


class LifecycleTest(unittest.TestCase):
    def test_a_failed_up_still_tears_the_project_down(self) -> None:
        def run(args, **kwargs):
            if args[len(smoke.COMPOSE)] == "up":
                raise subprocess.CalledProcessError(1, args)
            return subprocess.CompletedProcess(args, 0)

        with mock.patch.object(smoke.subprocess, "run", side_effect=run) as fake, mock.patch.object(
            smoke, "checks"
        ) as checks:
            with self.assertRaises(subprocess.CalledProcessError):
                smoke.main()
        checks.assert_not_called()
        self.assertEqual([compose_verb(c) for c in fake.call_args_list], ["up", "down"])

    def test_failing_checks_tear_down_and_fail(self) -> None:
        with mock.patch.object(smoke.subprocess, "run") as fake, mock.patch.object(
            smoke, "checks", return_value=["rustdrive-api: not loaded"]
        ):
            self.assertEqual(smoke.main(), 1)
        self.assertEqual([compose_verb(c) for c in fake.call_args_list], ["up", "down"])


if __name__ == "__main__":
    unittest.main()
