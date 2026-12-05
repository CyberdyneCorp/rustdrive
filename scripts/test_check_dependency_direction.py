"""Tests for scripts/check_dependency_direction.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import unittest

from check_dependency_direction import violations


def graph_with_cli(deps: set[str]) -> dict[str, tuple[set[str], set[str]]]:
    workspace = {"rustdrive-client", "rustdrive-tui"}
    return {
        "rustdrive-cli": (deps & workspace, deps),
        "rustdrive-tui": ({"rustdrive-client"}, {"rustdrive-client", "termite-tui"}),
        "rustdrive-client": (set(), set()),
    }


class CliStaysTermiteFree(unittest.TestCase):
    def test_a_client_only_cli_passes(self) -> None:
        self.assertEqual(violations(graph_with_cli({"rustdrive-client", "clap"}), {}), [])

    def test_a_direct_termite_dependency_fails(self) -> None:
        found = violations(graph_with_cli({"rustdrive-client", "termite-tui"}), {})
        self.assertEqual(found, ["rustdrive-cli must not depend on Termite"])

    def test_termite_through_the_tui_crate_fails(self) -> None:
        found = violations(graph_with_cli({"rustdrive-client", "rustdrive-tui"}), {})
        self.assertEqual(found, ["rustdrive-cli must not depend on Termite"])


class TuiUsesOnlyTheClient(unittest.TestCase):
    def test_the_tui_may_not_reach_the_server_crates(self) -> None:
        graph = {"rustdrive-tui": ({"rustdrive-client", "rustdrive-application"}, set())}
        found = violations(graph, {})
        self.assertEqual(found, ["rustdrive-tui must not depend on ['rustdrive-application']"])


if __name__ == "__main__":
    unittest.main()
