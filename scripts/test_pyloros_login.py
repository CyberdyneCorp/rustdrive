"""The administrator's sign-in of deploy/pyloros/setup.sh, with and without an authenticator."""

import os
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "deploy" / "pyloros"))

import pyloros_cli  # noqa: E402

NEEDS_CODE = "error: this account requires a TOTP code: pass --otp"


class FakeCli:
    """Signs in when the code matches `otp` (None: the account has no authenticator)."""

    def __init__(self, otp: str | None = None):
        self.otp = otp
        self.codes: list[str | None] = []

    def login(self, email: str, password: str, otp: str | None = None) -> dict:
        self.codes.append(otp)
        if self.otp is not None and otp != self.otp:
            detail = "error: invalid code" if otp else NEEDS_CODE
            raise pyloros_cli.CliError(["auth", "login"], 2, detail)
        return {"is_admin": True}


class AdminLoginTest(unittest.TestCase):
    def sign_in(self, cli: FakeCli, *, terminal: bool, typed: str = "", env: dict | None = None):
        with (
            mock.patch.dict(os.environ, env or {}),
            mock.patch.object(pyloros_cli.sys.stdin, "isatty", return_value=terminal),
            mock.patch.object(pyloros_cli.getpass, "getpass", return_value=typed) as prompt,
        ):
            if not env:
                os.environ.pop("PYLOROS_ADMIN_OTP", None)
            try:
                return pyloros_cli.admin_session(cli, "a@example.com", "secret")
            finally:
                self.prompts = prompt.call_count

    def test_an_account_without_an_authenticator_is_not_asked(self):
        cli = FakeCli()
        self.assertTrue(self.sign_in(cli, terminal=True)["is_admin"])
        self.assertEqual((cli.codes, self.prompts), ([None], 0))

    def test_an_account_with_an_authenticator_is_asked_once(self):
        cli = FakeCli(otp="123456")
        self.assertTrue(self.sign_in(cli, terminal=True, typed=" 123456 ")["is_admin"])
        self.assertEqual((cli.codes, self.prompts), ([None, "123456"], 1))

    def test_a_wrong_code_stops_the_setup(self):
        with self.assertRaisesRegex(pyloros_cli.SetupError, "invalid code"):
            self.sign_in(FakeCli(otp="123456"), terminal=True, typed="000000")

    def test_without_a_terminal_the_code_comes_from_the_environment(self):
        cli = FakeCli(otp="123456")
        self.sign_in(cli, terminal=False, env={"PYLOROS_ADMIN_OTP": "123456"})
        self.assertEqual((cli.codes, self.prompts), (["123456"], 0))

    def test_without_a_terminal_or_a_code_it_says_what_is_missing(self):
        with self.assertRaisesRegex(pyloros_cli.SetupError, "requires a TOTP code"):
            self.sign_in(FakeCli(otp="123456"), terminal=False)
        self.assertEqual(self.prompts, 0)


if __name__ == "__main__":
    unittest.main()
