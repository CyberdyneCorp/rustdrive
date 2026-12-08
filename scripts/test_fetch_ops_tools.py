"""Tests for scripts/fetch_ops_tools.sh and deploy/ops-tools.env: python3 -m unittest discover -s scripts

The script runs against fake downloads served by a local HTTP server that counts requests, so
the tests need no network: a pins file of their own points every tool at it.
"""

from __future__ import annotations

import hashlib
import http.server
import io
import os
import re
import subprocess
import tarfile
import tempfile
import threading
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "fetch_ops_tools.sh"
REPO_PINS = ROOT / "deploy" / "ops-tools.env"
PLATFORMS = ("LINUX_AMD64", "DARWIN_ARM64")
EXECUTABLE = b"#!/bin/sh\necho fake-tool\n"


def tar_gz(members: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o755
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def zip_file(members: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, data in members.items():
            archive.writestr(name, data)
    return buffer.getvalue()


# One fake download per kind the real pins use: a tarball with the binary in a directory, a zip,
# a bare executable and the helm-unittest plugin tarball.
FAKE_DOWNLOADS = {
    "k6": ("k6-v9.9.9-linux-amd64.tar.gz", tar_gz({"k6-v9.9.9-linux-amd64/k6": EXECUTABLE})),
    "kind": ("kind-linux-amd64", EXECUTABLE),
    "helm-unittest": (
        "helm-unittest-linux-amd64-9.9.9.tgz",
        tar_gz({"plugin.yaml": b"name: unittest\n", "untt-linux-amd64": EXECUTABLE}),
    ),
    "promtool": ("prometheus-9.9.9.linux-amd64.zip", zip_file({"prometheus-9.9.9/promtool": EXECUTABLE})),
}


class CountingHandler(http.server.SimpleHTTPRequestHandler):
    requests: list[str] = []

    def do_GET(self) -> None:  # noqa: N802 (http.server naming)
        CountingHandler.requests.append(self.path)
        super().do_GET()

    def log_message(self, *args: object) -> None:
        pass


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def parse_pins(text: str) -> dict[str, str]:
    pins = {}
    for line in text.splitlines():
        if line.strip() and not line.lstrip().startswith("#"):
            key, _, value = line.partition("=")
            pins[key] = value
    return pins


class FetchOpsTools(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="ops-tools-test-"))
        served = self.tmp / "served"
        served.mkdir()
        for filename, data in FAKE_DOWNLOADS.values():
            (served / filename).write_bytes(data)
        handler = lambda *a, **kw: CountingHandler(*a, directory=str(served), **kw)  # noqa: E731
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        CountingHandler.requests = []
        self.dir = self.tmp / "compat"
        self.pins = self.tmp / "pins.env"
        self.pins.write_text(self.pins_text())

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        subprocess.run(["rm", "-rf", str(self.tmp)], check=True)

    def pins_text(self) -> str:
        base = f"http://127.0.0.1:{self.server.server_address[1]}"
        lines = [f"OPS_TOOLS={' '.join(FAKE_DOWNLOADS)}"]
        for tool, (filename, data) in FAKE_DOWNLOADS.items():
            key = "OPS_" + tool.upper().replace("-", "_")
            name = "PLUGIN=unittest" if tool == "helm-unittest" else f"BIN={tool}"
            lines += [
                f"{key}_VERSION=v9.9.9",
                f"{key}_{name}",
                f"{key}_URL_LINUX_AMD64={base}/{filename}",
                f"{key}_SHA256_LINUX_AMD64={sha256(data)}",
            ]
        return "\n".join(lines) + "\n"

    def run_script(self, *tools: str, **env: str) -> subprocess.CompletedProcess[str]:
        clean = {k: v for k, v in os.environ.items() if not k.startswith("OPS_")}
        clean.update(
            OPS_TOOLS_ENV_FILE=str(self.pins),
            OPS_TOOLS_DIR=str(self.dir),
            OPS_TOOLS_PLATFORM="linux-amd64",
            TMPDIR=str(self.tmp),
        )
        clean.update(env)
        return subprocess.run(["bash", str(SCRIPT), *tools], env=clean, capture_output=True, text=True)

    def assert_ok(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_downloads_every_tool_and_a_second_run_downloads_nothing(self) -> None:
        self.assert_ok(self.run_script())
        self.assertEqual(len(CountingHandler.requests), len(FAKE_DOWNLOADS))
        for tool in ("k6", "kind", "promtool"):
            binary = self.dir / "tools" / f"{tool}-v9.9.9" / tool
            self.assertTrue(os.access(binary, os.X_OK), binary)
            linked = subprocess.run([str(self.dir / "tools" / "bin" / tool)], capture_output=True, text=True)
            self.assertEqual(linked.stdout.strip(), "fake-tool")
        plugin = self.dir / "helm-plugins" / "unittest"
        self.assertTrue((plugin / "plugin.yaml").is_file())
        self.assertTrue(os.access(plugin / "untt-linux-amd64", os.X_OK))

        second = self.run_script()
        self.assert_ok(second)
        self.assertEqual(len(CountingHandler.requests), len(FAKE_DOWNLOADS))
        self.assertNotIn("downloading", second.stderr)

    def test_a_wrong_checksum_fails_before_extraction(self) -> None:
        result = self.run_script("promtool", OPS_PROMTOOL_SHA256_LINUX_AMD64=sha256(b"something else"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checksum mismatch", result.stderr)
        self.assertEqual(len(CountingHandler.requests), 1)
        self.assertFalse((self.dir / "tools" / "promtool-v9.9.9").exists())
        self.assertFalse((self.dir / "tools" / "bin" / "promtool").exists())
        self.assertEqual(list((self.dir / "downloads").iterdir()), [])
        self.assertEqual([p for p in self.tmp.iterdir() if p.name.startswith("ops-tools.")], [])

    def test_a_kept_download_is_reverified_and_reused(self) -> None:
        self.assert_ok(self.run_script("kind"))
        subprocess.run(["rm", "-rf", str(self.dir / "tools" / "kind-v9.9.9")], check=True)
        self.assert_ok(self.run_script("kind"))
        self.assertEqual(len(CountingHandler.requests), 1)
        self.assertTrue((self.dir / "tools" / "kind-v9.9.9" / "kind").is_file())

    def test_a_deleted_symlink_is_recreated_without_a_download(self) -> None:
        self.assert_ok(self.run_script("kind"))
        subprocess.run(["rm", "-rf", str(self.dir / "tools" / "bin")], check=True)
        self.assert_ok(self.run_script("kind"))
        self.assertEqual(len(CountingHandler.requests), 1)
        linked = subprocess.run([str(self.dir / "tools" / "bin" / "kind")], capture_output=True, text=True)
        self.assertEqual(linked.stdout.strip(), "fake-tool")

    def test_a_deleted_binary_is_installed_again(self) -> None:
        self.assert_ok(self.run_script("kind"))
        (self.dir / "tools" / "kind-v9.9.9" / "kind").unlink()
        result = self.run_script("kind")
        self.assert_ok(result)
        self.assertIn("installed", result.stderr)
        self.assertTrue(os.access(self.dir / "tools" / "kind-v9.9.9" / "kind", os.X_OK))

    def test_a_plugin_without_plugin_yaml_is_installed_again(self) -> None:
        self.assert_ok(self.run_script("helm-unittest"))
        (self.dir / "helm-plugins" / "unittest" / "plugin.yaml").unlink()
        self.assert_ok(self.run_script("helm-unittest"))
        self.assertTrue((self.dir / "helm-plugins" / "unittest" / "plugin.yaml").is_file())

    def test_a_tampered_kept_download_is_fetched_again(self) -> None:
        self.assert_ok(self.run_script("kind"))
        subprocess.run(["rm", "-rf", str(self.dir / "tools" / "kind-v9.9.9")], check=True)
        (self.dir / "downloads" / "kind-linux-amd64").write_bytes(b"tampered")
        self.assert_ok(self.run_script("kind"))
        self.assertEqual(len(CountingHandler.requests), 2)

    def test_a_changed_pin_installs_again(self) -> None:
        self.assert_ok(self.run_script("kind"))
        release = b"#!/bin/sh\necho new-release\n"
        (self.tmp / "served" / "kind-new").write_bytes(release)
        url = f"http://127.0.0.1:{self.server.server_address[1]}/kind-new"
        self.assert_ok(self.run_script("kind", OPS_KIND_URL_LINUX_AMD64=url, OPS_KIND_SHA256_LINUX_AMD64=sha256(release)))
        self.assertEqual(len(CountingHandler.requests), 2)
        linked = subprocess.run([str(self.dir / "tools" / "bin" / "kind")], capture_output=True, text=True)
        self.assertEqual(linked.stdout.strip(), "new-release")

    def test_an_unpinned_platform_names_the_missing_variable(self) -> None:
        result = self.run_script(OPS_TOOLS_PLATFORM="darwin-arm64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("OPS_K6_URL_DARWIN_ARM64 is not pinned", result.stderr)
        self.assertEqual(CountingHandler.requests, [])

    def test_an_unknown_tool_fails(self) -> None:
        result = self.run_script("wget")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unknown tool 'wget'", result.stderr)


class RepositoryPins(unittest.TestCase):
    """deploy/ops-tools.env pins every tool for both platforms by version and SHA-256."""

    def setUp(self) -> None:
        self.text = REPO_PINS.read_text()
        self.pins = parse_pins(self.text)

    def test_lines_are_plain_ops_assignments(self) -> None:
        for key, value in self.pins.items():
            self.assertRegex(key, r"^OPS_[A-Z0-9_]+$")
            self.assertNotRegex(value, r"[\"'$`\s]" if key != "OPS_TOOLS" else r"[\"'$`]", key)

    def test_every_tool_is_pinned_for_every_platform(self) -> None:
        tools = self.pins["OPS_TOOLS"].split()
        self.assertEqual(set(tools), {"k6", "kind", "kubectl", "helm", "helm-unittest", "promtool"})
        for tool in tools:
            key = "OPS_" + tool.upper().replace("-", "_")
            version = self.pins[f"{key}_VERSION"]
            self.assertRegex(version, r"^v\d+\.\d+\.\d+$")
            self.assertTrue(f"{key}_BIN" in self.pins or f"{key}_PLUGIN" in self.pins, tool)
            for platform in PLATFORMS:
                url = self.pins[f"{key}_URL_{platform}"]
                self.assertTrue(url.startswith("https://"), url)
                self.assertIn(version.lstrip("v"), url)
                self.assertRegex(self.pins[f"{key}_SHA256_{platform}"], r"^[0-9a-f]{64}$")

    def test_kind_node_image_is_pinned_by_tag_and_digest(self) -> None:
        image = self.pins["OPS_KIND_NODE_IMAGE"]
        self.assertRegex(image, r"^kindest/node:v\d+\.\d+\.\d+@sha256:[0-9a-f]{64}$")
        self.assertIn(self.pins["OPS_KUBECTL_VERSION"], image)

    def test_no_key_uses_a_tool_prefix(self) -> None:
        self.assertEqual([k for k in self.pins if re.match(r"^(K6|HELM|KIND|KUBE)", k)], [])


if __name__ == "__main__":
    unittest.main()
