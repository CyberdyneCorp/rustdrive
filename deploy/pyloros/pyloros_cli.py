"""Shared helpers for the Pyloros dev scripts: the `cyberauth` CLI wrapper and the env file.

Standard library only, so the scripts run on any Python 3.9+ without a virtualenv.
"""

from __future__ import annotations

import getpass
import json
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import urllib.parse
from pathlib import Path

DEPLOY_DIR = Path(__file__).resolve().parent.parent
DEFAULT_ENV_FILE = DEPLOY_DIR / ".env.local"
DEFAULT_PYLOROS_URL = "http://127.0.0.1:28000"
DEFAULT_ADMIN_EMAIL = "admin@rustdrive.example.com"

# Keys the scripts read from and write to the env file.
ENV_PYLOROS_URL = "RUSTDRIVE_PYLOROS_URL"
ENV_ADMIN_EMAIL = "RUSTDRIVE_DEV_ADMIN_EMAIL"
ENV_ADMIN_PASSWORD = "RUSTDRIVE_DEV_ADMIN_PASSWORD"


# What `cyberauth auth login` says when the account has an authenticator and no code was given.
OTP_REQUIRED = "requires a TOTP code"


class SetupError(Exception):
    """A failure the scripts report as one line and exit 1."""


def fail(message: str) -> None:
    print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def new_password() -> str:
    """A random password. The prefix holds every character class Pyloros requires (lower, upper,
    digit, symbol), since the random part may lack one."""
    return "Rd0-" + secrets.token_urlsafe(24)


def is_loopback(url: str) -> bool:
    host = urllib.parse.urlparse(url).hostname or ""
    return host in ("127.0.0.1", "localhost", "::1")


# --- env file -------------------------------------------------------------------------------


def read_env(path: Path) -> dict[str, str]:
    """Parses KEY=VALUE lines; blank lines and comments are skipped."""
    values: dict[str, str] = {}
    if not path.exists():
        return values
    for line in path.read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        values[key.strip()] = value.strip()
    return values


def update_env(path: Path, updates: dict[str, str]) -> bool:
    """Merges `updates` into the env file (mode 0600). Returns True when the file changed."""
    current = read_env(path)
    merged = {**current, **updates}
    if merged == current and path.exists():
        return False
    lines = [
        "# Written by deploy/pyloros scripts. Local only (git-ignored): holds dev secrets.",
        *(f"{key}={value}" for key, value in merged.items()),
    ]
    # A hidden temp file next to the target (git-ignored), removed if writing fails.
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.", suffix=".tmp")
    try:
        with os.fdopen(fd, "w") as handle:
            handle.write("\n".join(lines) + "\n")
        os.replace(tmp, path)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise
    return True


# --- cyberauth CLI --------------------------------------------------------------------------


def find_cyberauth() -> str:
    binary = os.environ.get("CYBERAUTH") or shutil.which("cyberauth")
    if not binary:
        raise SetupError(
            "cyberauth CLI not found: install it from the Pyloros repository "
            "(`cargo install --path cli --locked`) or set CYBERAUTH=/path/to/cyberauth"
        )
    return binary


class CliError(SetupError):
    def __init__(self, args: list[str], code: int, stderr: str):
        detail = "\n".join(
            line for line in stderr.splitlines() if not line.startswith("warning:")
        ).strip()
        super().__init__(f"`cyberauth {' '.join(args)}` failed (exit {code}): {detail}")
        self.code = code
        self.detail = detail


class Cyberauth:
    """Runs `cyberauth` against one Pyloros with a throwaway profile directory.

    The session lives in a temporary directory (file store), so the scripts never touch the
    operator's own cyberauth profiles or keychain. Use as a context manager.
    """

    def __init__(self, base_url: str):
        self.base_url = base_url.rstrip("/")
        self.binary = find_cyberauth()
        self._config_dir: str | None = None

    def __enter__(self) -> "Cyberauth":
        self._config_dir = tempfile.mkdtemp(prefix="rustdrive-cyberauth-")
        return self

    def __exit__(self, *exc) -> None:
        if self._config_dir:
            self.run("auth", "logout", check=False, parse=False)
            shutil.rmtree(self._config_dir, ignore_errors=True)

    def run(self, *args: str, stdin: str | None = None, check: bool = True, parse: bool = True):
        env = {
            **os.environ,
            "CYBERAUTH_CONFIG_DIR": self._config_dir or "",
            "CYBERAUTH_BASE_URL": self.base_url,
            "CYBERAUTH_OUTPUT": "json",
        }
        env.pop("CYBERAUTH_PROFILE", None)
        proc = subprocess.run(
            [self.binary, *args],
            input=stdin,
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        if proc.returncode != 0:
            if check:
                raise CliError(list(args), proc.returncode, proc.stderr)
            return None
        if not parse:
            return proc.stdout
        out = proc.stdout.strip()
        return json.loads(out) if out.startswith(("{", "[")) else out

    def login(self, email: str, password: str, otp: str | None = None) -> dict:
        self.run(
            "auth", "login", "--email", email, "--password-stdin", "--insecure-file-store",
            *(["--otp", otp] if otp else []),
            stdin=password, parse=False,
        )
        return self.run("auth", "status")

    def create_with_secret(self, *args: str) -> tuple[dict, str]:
        """Runs a create/rotate command whose response holds a one-time secret."""
        with tempfile.TemporaryDirectory(prefix="rustdrive-secret-") as tmp:
            secret_file = Path(tmp) / "secret"
            body = self.run(*args, "--secret-out", str(secret_file))
            return body, secret_file.read_text().strip()


def login_with_mfa(cli: Cyberauth, email: str, password: str) -> dict:
    """Signs in; an account with an authenticator is asked for its code (PYLOROS_ADMIN_OTP, or a
    prompt on a terminal), so nobody has to turn MFA off to run the setup."""
    otp = os.environ.get("PYLOROS_ADMIN_OTP")
    try:
        return cli.login(email, password, otp)
    except CliError as err:
        if otp or OTP_REQUIRED not in err.detail or not sys.stdin.isatty():
            raise
    return cli.login(email, password, getpass.getpass("Authenticator or recovery code: ").strip())


def admin_session(cli: Cyberauth, email: str, password: str | None) -> dict:
    """Signs in as the operator and stops unless the account is a Pyloros administrator."""
    if not password:
        raise SetupError(
            f"no password for Pyloros operator {email}: set PYLOROS_ADMIN_PASSWORD_FILE, "
            f"or run deploy/pyloros/seed-dev.sh on the dev stack first"
        )
    try:
        status = login_with_mfa(cli, email, password)
    except CliError as err:
        raise SetupError(
            f"cannot sign in to Pyloros as {email}: {err.detail} (after a stack reset, delete the "
            "env file and rerun deploy/pyloros/seed-dev.sh)"
        ) from None
    if not status.get("is_admin"):
        raise SetupError(
            f"{email} is not a Pyloros administrator: managing scopes, protected resources, "
            "clients and roles needs admin rights (add the email to ADMIN_EMAIL_LIST or run "
            "`cyberauth users admin grant`). Nothing was changed."
        )
    return status
