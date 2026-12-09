"""Every workflow that runs tests/arweave/check-lock.cjs sets the arlocal pins it reads, with
the values decentral.yml sets (publishing.yml once ran it without them and failed)."""

import unittest
from pathlib import Path

import yaml

WORKFLOWS = Path(__file__).resolve().parent.parent / ".github" / "workflows"
PINS = ("DECENTRAL_ARLOCAL_VERSION", "DECENTRAL_ARLOCAL_INTEGRITY")


def env_of(path: Path) -> dict:
    return yaml.safe_load(path.read_text()).get("env") or {}


class ArlocalPins(unittest.TestCase):
    def test_every_lock_check_has_the_decentral_pins(self) -> None:
        reference = env_of(WORKFLOWS / "decentral.yml")
        users = [p for p in WORKFLOWS.glob("*.yml") if "check-lock.cjs" in p.read_text()]
        self.assertIn(WORKFLOWS / "decentral.yml", users)
        for path in users:
            env = env_of(path)
            for pin in PINS:
                with self.subTest(workflow=path.name, pin=pin):
                    self.assertEqual(env.get(pin), reference[pin])


if __name__ == "__main__":
    unittest.main()
