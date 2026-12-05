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
        self.assertIn("rustdrive-cli must not depend on Termite", found)

    def test_the_cli_may_not_reach_the_server_crates(self) -> None:
        found = violations(graph_with_cli({"rustdrive-client"}) | {
            "rustdrive-cli": ({"rustdrive-client", "rustdrive-domain"}, set()),
        }, {})
        self.assertEqual(found, ["rustdrive-cli must not depend on ['rustdrive-domain']"])


class TuiUsesOnlyTheClient(unittest.TestCase):
    def test_the_tui_may_not_reach_the_server_crates(self) -> None:
        graph = {"rustdrive-tui": ({"rustdrive-client", "rustdrive-application"}, set())}
        found = violations(graph, {})
        self.assertEqual(found, ["rustdrive-tui must not depend on ['rustdrive-application']"])


class ProtocolsUseOnlyTheCore(unittest.TestCase):
    def test_the_protocol_crates_may_not_reach_the_rest_api(self) -> None:
        graph = {
            "rustdrive-s3": ({"rustdrive-application", "rustdrive-http"}, set()),
            "rustdrive-webdav": ({"rustdrive-domain", "rustdrive-application"}, set()),
        }
        found = violations(graph, {"rustdrive-http": "interface"})
        self.assertEqual(
            found,
            [
                "rustdrive-s3 must not depend on ['rustdrive-http']",
                "rustdrive-s3 must not depend on interfaces ['rustdrive-http']",
            ],
        )


class McpStaysOnTheCore(unittest.TestCase):
    def test_the_core_crates_pass(self) -> None:
        core = {"rustdrive-application", "rustdrive-domain", "rustdrive-api-types"}
        self.assertEqual(violations({"rustdrive-mcp": (core, core)}, {}), [])

    def test_another_interface_fails(self) -> None:
        graph = {"rustdrive-mcp": ({"rustdrive-application", "rustdrive-http"}, set())}
        found = violations(graph, {"rustdrive-http": "interface", "rustdrive-mcp": "interface"})
        self.assertEqual(
            found,
            [
                "rustdrive-mcp must not depend on ['rustdrive-http']",
                "rustdrive-mcp must not depend on interfaces ['rustdrive-http']",
            ],
        )


if __name__ == "__main__":
    unittest.main()
