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


class TermiteStaysOutOfTheServerAndTheClient(unittest.TestCase):
    def test_the_cli_may_use_termite(self) -> None:
        self.assertEqual(violations(graph_with_cli({"rustdrive-client", "termite-tui"}), {}), [])

    def test_the_cli_still_may_not_use_the_tui_crate(self) -> None:
        found = violations(graph_with_cli({"rustdrive-client", "rustdrive-tui"}), {})
        self.assertEqual(found, ["rustdrive-cli must not depend on ['rustdrive-tui']"])

    def test_the_client_and_the_core_may_not_use_termite(self) -> None:
        graph = {
            "rustdrive-client": (set(), {"termite-tui"}),
            "rustdrive-domain": (set(), {"termite-render"}),
        }
        self.assertEqual(
            violations(graph, {}),
            [
                "rustdrive-client must not depend on Termite",
                "rustdrive-domain must not depend on Termite",
            ],
        )

    def test_adapters_and_interfaces_may_not_use_termite(self) -> None:
        graph = {
            "rustdrive-s3x": (set(), {"termite-tui"}),
            "rustdrive-httpx": (set(), {"rustdrive-tui"}),
        }
        kinds = {"rustdrive-s3x": "adapter", "rustdrive-httpx": "interface"}
        self.assertEqual(
            violations(graph, kinds),
            [
                "rustdrive-httpx must not depend on Termite",
                "rustdrive-s3x must not depend on Termite",
            ],
        )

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


class HooksKeepWasmtimeOffTheApiNodes(unittest.TestCase):
    KINDS = {
        "rustdrive-hooks-protocol": "adapter",
        "rustdrive-hooks-wasmtime": "adapter",
        "rustdrive-hooks-client": "adapter",
        "rustdrive-egress": "adapter",
    }

    def test_both_ends_may_share_the_protocol(self) -> None:
        graph = {
            "rustdrive-hooks-protocol": (set(), {"serde", "tokio-util"}),
            "rustdrive-hooks-wasmtime": ({"rustdrive-hooks-protocol"}, {"wasmtime"}),
            "rustdrive-hooks-client": (
                {"rustdrive-application", "rustdrive-hooks-protocol"},
                {"rustdrive-application", "rustdrive-hooks-protocol"},
            ),
        }
        self.assertEqual(violations(graph, self.KINDS), [])

    def test_the_hooks_role_may_not_reach_the_use_cases(self) -> None:
        graph = {"rustdrive-hooks-wasmtime": ({"rustdrive-application"}, {"wasmtime"})}
        found = violations(graph, self.KINDS)
        self.assertEqual(
            found, ["rustdrive-hooks-wasmtime must not depend on ['rustdrive-application']"]
        )

    def test_only_the_hooks_role_links_wasmtime(self) -> None:
        graph = {
            "rustdrive-hooks-client": ({"rustdrive-application"}, {"wasmtime"}),
            "rustdrive-http": (set(), {"wasmtime-wasi"}),
        }
        found = violations(graph, self.KINDS)
        self.assertEqual(
            found,
            [
                "rustdrive-hooks-client must not depend on wasmtime",
                "rustdrive-http must not depend on wasmtime",
            ],
        )

    def test_the_thumbnail_renderer_links_wasmtime_and_only_the_port(self) -> None:
        kinds = {**self.KINDS, "rustdrive-thumbnails-wasmtime": "adapter"}
        allowed = {
            "rustdrive-thumbnails-wasmtime": (
                {"rustdrive-application", "rustdrive-domain"},
                {"wasmtime"},
            )
        }
        self.assertEqual(violations(allowed, kinds), [])
        reaching = {
            "rustdrive-thumbnails-wasmtime": (
                {"rustdrive-application", "rustdrive-domain", "rustdrive-postgres"},
                {"wasmtime"},
            )
        }
        self.assertEqual(
            violations(reaching, kinds),
            ["rustdrive-thumbnails-wasmtime must not depend on ['rustdrive-postgres']"],
        )

    def test_the_egress_guard_may_not_use_another_adapter(self) -> None:
        graph = {"rustdrive-egress": ({"rustdrive-application", "rustdrive-hooks-client"}, set())}
        found = violations(graph, self.KINDS)
        self.assertEqual(
            found,
            [
                "rustdrive-egress must not depend on ['rustdrive-hooks-client']",
                "rustdrive-egress must not depend on adapters ['rustdrive-hooks-client']",
            ],
        )



class PublishingCratesUseOnlyTheCore(unittest.TestCase):
    def test_the_sites_role_may_not_reach_the_rest_api(self) -> None:
        graph = {
            "rustdrive-sites": ({"rustdrive-application", "rustdrive-http"}, set()),
            "rustdrive-arweave": ({"rustdrive-application", "rustdrive-domain"}, set()),
        }
        found = violations(graph, {"rustdrive-http": "interface"})
        self.assertEqual(
            found,
            [
                "rustdrive-sites must not depend on ['rustdrive-http']",
                "rustdrive-sites must not depend on interfaces ['rustdrive-http']",
            ],
        )

    def test_the_ipfs_adapter_may_not_use_another_adapter(self) -> None:
        graph = {"rustdrive-ipfs-kubo": ({"rustdrive-application", "rustdrive-egress"}, set())}
        found = violations(graph, {"rustdrive-egress": "adapter"})
        self.assertIn("rustdrive-ipfs-kubo must not depend on ['rustdrive-egress']", found)


class TheModelGatewayUsesOnlyItsPort(unittest.TestCase):
    def test_it_may_not_reach_what_reads_files(self) -> None:
        allowed = {"rustdrive-ai-gateway": ({"rustdrive-application", "rustdrive-domain"}, set())}
        kinds = {"rustdrive-ai-gateway": "adapter", "rustdrive-s3": "adapter"}
        self.assertEqual(violations(allowed, kinds), [])
        reaching = {"rustdrive-ai-gateway": ({"rustdrive-application", "rustdrive-s3"}, set())}
        self.assertIn("rustdrive-ai-gateway must not depend on ['rustdrive-s3']", violations(reaching, kinds))


if __name__ == "__main__":
    unittest.main()
