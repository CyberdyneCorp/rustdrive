"""docs/ops/observability.md lists every metric of the contract and only those:
python3 -m unittest discover -s scripts"""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONTRACT = ROOT / "deploy" / "observability" / "metrics.yaml"
DOC = ROOT / "docs" / "ops" / "observability.md"


class ObservabilityDoc(unittest.TestCase):
    def test_the_metrics_table_matches_the_contract(self):
        contract = set(re.findall(r"^  - name: (rustdrive_\w+)$", CONTRACT.read_text(), re.M))
        documented = set(re.findall(r"^\| `(rustdrive_\w+)` \|", DOC.read_text(), re.M))
        self.assertTrue(contract, "no metric found in the contract")
        self.assertEqual(documented, contract)


if __name__ == "__main__":
    unittest.main()
