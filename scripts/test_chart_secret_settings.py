"""The Helm chart's secret settings match the binary's (phase 7, task 4.2):
python3 -m unittest discover -s scripts

The chart mounts each secret of `secrets` as a file and passes `RUSTDRIVE_<SETTING>_FILE`
(templates/_config.tpl, rustdrive.secretSettings). Every such variable must name a setting the
binary reads, and every secret the binary refuses in its config file must be mountable, so a
setting renamed or added in phases 6 and 7 cannot drift from the chart unnoticed.
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHART_CONFIG = ROOT / "deploy" / "helm" / "rustdrive" / "templates" / "_config.tpl"
CONFIG = ROOT / "crates" / "bin" / "rustdrive" / "src" / "config.rs"
CONFIG_DIR = CONFIG.parent / "config"


def chart_secret_settings() -> set[str]:
    text = CHART_CONFIG.read_text()
    block = re.search(r'define "rustdrive\.secretSettings".*?\(list(.*?)\)', text, re.S)
    if block is None:
        raise AssertionError("rustdrive.secretSettings not found")
    return set(re.findall(r'"([a-z_.]+)"', block.group(1)))


def binary_secret_keys() -> set[str]:
    block = re.search(r"const SECRET_KEYS: &\[&str\] = &\[(.*?)\];", CONFIG.read_text(), re.S)
    if block is None:
        raise AssertionError("SECRET_KEYS not found in config.rs")
    return set(re.findall(r'"([a-z_.]+)"', block.group(1)))


def struct_fields(struct: str) -> dict[str, str]:
    """`field -> type` of `pub struct <struct>` in config.rs or config/*.rs."""
    for path in [CONFIG, *sorted(CONFIG_DIR.glob("*.rs"))]:
        found = re.search(rf"pub struct {struct} \{{(.*?)\n\}}", path.read_text(), re.S)
        if found:
            return dict(re.findall(r"pub (\w+): ([\w<>:]+)", found.group(1)))
    raise AssertionError(f"struct {struct} not found")


def file_setting_exists(setting: str) -> bool:
    """Whether `RUSTDRIVE_<SETTING>_FILE` names a field: `<key>_file` in the setting's section,
    found by following the field types from `Config`."""
    *sections, key = setting.split(".")
    struct = "Config"
    for section in sections:
        struct = struct_fields(struct).get(section, "")
        if not struct:
            return False
    return f"{key}_file" in struct_fields(struct)


class ChartSecretSettings(unittest.TestCase):
    def test_every_secret_the_binary_refuses_in_its_file_can_be_mounted(self):
        missing = binary_secret_keys() - chart_secret_settings()
        self.assertEqual(missing, set(), "secret settings the chart cannot mount")

    def test_every_mounted_secret_names_a_file_setting_of_the_binary(self):
        for setting in sorted(chart_secret_settings()):
            with self.subTest(setting=setting):
                self.assertTrue(file_setting_exists(setting), f"RUSTDRIVE_{setting}_FILE")

    def test_an_unknown_setting_is_caught(self):
        self.assertFalse(file_setting_exists("ipfs.cluster_secret"))
        self.assertFalse(file_setting_exists("nowhere.token"))

    def test_the_phase_6_and_7_secrets_are_among_them(self):
        settings = chart_secret_settings()
        for setting in ("ipfs.cluster_token", "arweave.wallet", "database.replica_url", "observability.sentry_dsn"):
            self.assertIn(setting, settings)


if __name__ == "__main__":
    unittest.main()
