"""Tests for scripts/check_complexity_gate.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import unittest

from check_complexity_gate import eslint_setting_errors, unexplained_rust_exemptions


class RustExemptions(unittest.TestCase):
    def test_allow_and_expect_need_a_reason(self) -> None:
        self.assertEqual(unexplained_rust_exemptions("#[allow(clippy::cognitive_complexity)]"), 1)
        self.assertEqual(unexplained_rust_exemptions("#[expect(clippy::cognitive_complexity)]"), 1)
        self.assertEqual(unexplained_rust_exemptions("#![allow(clippy::cognitive_complexity)]"), 1)

    def test_cfg_attr_needs_a_reason(self) -> None:
        text = "#[cfg_attr(not(test), allow(clippy::cognitive_complexity))]"
        self.assertEqual(unexplained_rust_exemptions(text), 1)
        explained = '#[cfg_attr(not(test), expect(clippy::cognitive_complexity, reason = "x"))]'
        self.assertEqual(unexplained_rust_exemptions(explained), 0)

    def test_a_reason_with_parentheses_and_quotes_counts(self) -> None:
        text = '#[allow(\n    clippy::cognitive_complexity,\n    reason = "tracing (\\"macros\\") add 9"\n)]'
        self.assertEqual(unexplained_rust_exemptions(text), 0)

    def test_other_lints_are_ignored(self) -> None:
        self.assertEqual(unexplained_rust_exemptions("#[allow(dead_code)] #[expect(clippy::unwrap_used)]"), 0)


class EslintSettings(unittest.TestCase):
    def test_an_error_at_or_below_the_limit_passes(self) -> None:
        self.assertEqual(eslint_setting_errors("'sonarjs/cognitive-complexity': ['error', 12],"), [])
        self.assertEqual(eslint_setting_errors('"sonarjs/cognitive-complexity": ["error", 8]'), [])

    def test_a_missing_rule_fails(self) -> None:
        self.assertEqual(len(eslint_setting_errors("export default [];")), 1)

    def test_a_later_override_that_loosens_the_rule_fails(self) -> None:
        for loosened in ("'off'", "'warn'", "0", "['error', 20]", "['warn', 12]"):
            text = f"""[
              {{ rules: {{ 'sonarjs/cognitive-complexity': ['error', 12] }} }},
              {{ files: ['x.ts'], rules: {{ 'sonarjs/cognitive-complexity': {loosened} }} }},
            ]"""
            with self.subTest(loosened=loosened):
                self.assertEqual(len(eslint_setting_errors(text)), 1)


if __name__ == "__main__":
    unittest.main()
