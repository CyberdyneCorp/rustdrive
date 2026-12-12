"""Tests of online.sh's shell helpers against a fake kubectl: python3 -m unittest discover -s loadtest/chaos"""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent

# A fake kubectl for one pod: `get pod -o jsonpath` answers the postgres container's restart count
# or the Ready condition, `exec … kill -QUIT 1` restarts the container (unless `restarts_on_kill`
# is false), and every call is logged.
FAKE_KUBECTL = r'''
import json, sys
path = sys.argv[1]
args = sys.argv[2:]
state = json.loads(open(path).read())
state["log"].append(" ".join(args))
if "exec" in args:
    if state.get("restarts_on_kill", True):
        state["restarts"] += 1
elif "get" in args:
    query = next(a for a in args if a.startswith("jsonpath="))
    print(state["restarts"] if "restartCount" in query else "True", end="")
open(path, "w").write(json.dumps(state))
'''


class OnlineHelpersTest(unittest.TestCase):
    def setUp(self):
        self.work = Path(tempfile.mkdtemp())
        self.state = self.work / "state.json"
        fake = self.work / "fake_kubectl.py"
        fake.write_text(FAKE_KUBECTL)
        bin_dir = self.work / "bin"
        bin_dir.mkdir()
        shim = bin_dir / "kubectl"
        shim.write_text(f'#!/bin/sh\nexec python3 "{fake}" "{self.state}" "$@"\n')
        shim.chmod(0o755)
        self.env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            CHAOS_NAMESPACE="rustdrive",
            CHAOS_RECOVERY_SECONDS="2",
        )

    def run_helper(self, call, state=None):
        self.state.write_text(json.dumps(dict({"restarts": 0, "log": []}, **(state or {}))))
        script = f'set -euo pipefail; . "{HERE}/lib.sh"; . "{HERE}/kube.sh"; . "{HERE}/online.sh"; {call}'
        done = subprocess.run(["bash", "-c", script], env=self.env, capture_output=True, text=True, timeout=60)
        return done, json.loads(self.state.read_text())

    def test_the_subscriber_crashes_in_its_pod_and_is_waited_for(self):
        # A force-deleted StatefulSet pod could be replaced on its volume while its container
        # still stops: the server is crashed in place and the kubelet restarts it.
        done, state = self.run_helper("crash_server postgres-s1-0")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("-n rustdrive exec postgres-s1-0 -c postgres -- kill -QUIT 1", state["log"])
        self.assertFalse([call for call in state["log"] if " delete " in f" {call} "])
        self.assertEqual(state["restarts"], 1)

    def test_a_server_that_does_not_come_back_fails(self):
        done, _ = self.run_helper("crash_server postgres-s1-0", {"restarts_on_kill": False})
        self.assertEqual(done.returncode, 1)

    def test_stepper_steps_are_quoted_online_steps(self):
        done, _ = self.run_helper('stepper_steps "syncing fencing cutting_over"')
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.strip(), "'syncing','fencing','cutting_over'")

    def test_an_unknown_or_quoted_step_is_refused(self):
        for steps in ("syncing fencng", "fencing'); DROP TABLE x; --", ""):
            done, _ = self.run_helper(f'stepper_steps "{steps}"')
            self.assertEqual(done.returncode, 1, steps)
            self.assertEqual(done.stdout, "", steps)


if __name__ == "__main__":
    unittest.main()
