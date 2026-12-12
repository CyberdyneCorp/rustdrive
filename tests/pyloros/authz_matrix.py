"""Runs the role x endpoint authorization matrix and the perf budgets on a running Pyloros.

Tasks 3.1 and 3.7 (exit gates 8.1 and 8.3), and phase-3 task 6.6. The matrix (crates/interfaces/
http/tests/authz_matrix.rs) grants roles to real accounts, which Pyloros requires, so this script
creates six users, runs the matrix and the listing and search perf budgets (crates/bin/rustdrive/
tests/listing_perf.rs and search_perf.rs, which also need RUSTDRIVE_TEST_DATABASE_URL; the search
budget seeds 10,000 nodes unless RUSTDRIVE_SEARCH_PERF_NODES says otherwise) against the
Rustdrive service client (whose graph holds the installed model), and removes the users again.
Every matrix cell starts its object IDs at a random point and every test deletes the
relationships it wrote, so the dev graph is left as it was.

The operator table (tui-console K11, task A.9) runs on real tokens: the script creates a tenant
organization and an operator organization, one account per caller of the table (OPERATOR_CALLERS),
grants each its roles of the Rustdrive service client (the `operator` role, which setup.sh
defines with `drive.operator.read` alone, in the operator organization for the operator and in
its own organization for a tenant admin), signs each in through the trusted web client asking
for `rustdrive:admin` (the operator also without it), and hands the tokens to the table, which
verifies them with the real Pyloros verifier and claim mapper and expects 200 for the operator
alone. It prints each token's `org_permissions` (no token) for the record.

Usage: python3 tests/pyloros/authz_matrix.py [--env-file PATH] [--pyloros-url URL] [--keep]
       [-- test binary arguments, e.g. --nocapture or a test name]
       (`-- operator` runs the operator table alone)
Needs the operator's and the service client's credentials and the web client's id in the env
file (deploy/pyloros/seed-dev.sh writes them), setup.sh's `operator` role on the service client,
and the cyberauth CLI (on PATH or $CYBERAUTH).
"""

from __future__ import annotations

import argparse
import json
import os
import secrets
import subprocess
import sys
from contextlib import ExitStack
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "deploy" / "pyloros"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from login import ADMIN_SCOPE, SCOPE, authorize, decode_claims, sign_in  # noqa: E402
from pyloros_cli import (  # noqa: E402
    DEFAULT_ENV_FILE,
    DEFAULT_PYLOROS_URL,
    ENV_ADMIN_EMAIL,
    ENV_ADMIN_PASSWORD,
    ENV_PYLOROS_URL,
    Cyberauth,
    SetupError,
    admin_session,
    read_env,
)
from rebac_contract import cargo_command, service_client  # noqa: E402
from setup import API_AUDIENCE  # noqa: E402
from test_rebac_model import Fixtures  # noqa: E402

# The test targets: the matrix, and the listing and search perf budgets (which skip without
# RUSTDRIVE_TEST_DATABASE_URL).
TARGETS = (("rustdrive-http", "authz_matrix"), ("rustdrive", "listing_perf"), ("rustdrive", "search_perf"))

# The matrix's accounts, in the order of RUSTDRIVE_TEST_MATRIX_USERS.
USERS = ("drive-owner", "owner", "editor", "commenter", "viewer", "stranger")

# The operator table's callers (OperatorRole in authz_matrix.rs, by token name): their primary
# organization and roles there, then any other membership. "tenant" stands for any customer
# organization, "ops" for operator.org_id.
OPERATOR_CALLERS = {
    "guest": [("tenant", ["guest"])],
    "member": [("tenant", ["member"])],
    "tenant-admin": [("tenant", ["admin"])],
    "self-granted-admin": [("tenant", ["admin", "operator"])],
    "ops-admin": [("ops", ["admin"])],
    "operator": [("tenant", ["member"]), ("ops", ["operator"])],
}
# The operator's second token, without rustdrive:admin.
NO_ADMIN_SCOPE = "operator-without-admin-scope"


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: $PYLOROS_URL, the env file, then {DEFAULT_PYLOROS_URL}")
    parser.add_argument("--keep", action="store_true", help="keep the test users and organizations")
    parser.add_argument("test_args", nargs="*", help="passed to the test binary (after cargo test's --)")
    return parser.parse_args(argv)


@dataclass(frozen=True)
class OperatorTable:
    """What the operator table reads: the operator organization and one token per caller."""

    org_id: str
    tokens: dict[str, str]

    def env(self, issuer: str) -> dict[str, str]:
        return {
            "RUSTDRIVE_TEST_PYLOROS_ISSUER": issuer,
            "RUSTDRIVE_TEST_PYLOROS_AUDIENCE": API_AUDIENCE,
            "RUSTDRIVE_TEST_OPERATOR_ORG": self.org_id,
            "RUSTDRIVE_TEST_OPERATOR_TOKENS": json.dumps(self.tokens),
        }


class OperatorFixtures:
    """Creates the operator table's organizations and accounts and mints their tokens."""

    def __init__(self, cli: Cyberauth, fixtures: Fixtures, url: str, env: dict[str, str]):
        self.cli = cli
        self.fixtures = fixtures
        self.url = url
        self.service = env["RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID"]
        self.web = (env["RUSTDRIVE_PYLOROS_WEB_CLIENT_ID"], env["RUSTDRIVE_PYLOROS_WEB_REDIRECT_URI"])

    def require_operator_role(self) -> None:
        roles = {r["role_key"] for r in self.cli.run("clients", "roles", "list", self.service)["roles"]}
        if "operator" not in roles:
            raise SetupError("the service client has no `operator` role: run deploy/pyloros/setup.sh")

    def organization(self, kind: str) -> str:
        short = f"rd-matrix-{kind}-{self.fixtures.suffix}"
        org_id = self.cli.run("orgs", "create", "--name", short, "--short-name", short)["id"]
        self.fixtures.cleanup.callback(self.cli.run, "orgs", "delete", org_id, "--yes", check=False, parse=False)
        return org_id

    def account(self, name: str, memberships: list[tuple[str, list[str]]]) -> tuple[str, str]:
        """A user with a password, member of each organization with its roles there; the first
        organization is the primary one. Returns the email and password."""
        email = f"matrix-op-{name}-{self.fixtures.suffix}@rustdrive.example.com"
        password = "Rd-" + secrets.token_urlsafe(24)
        user_id = self.cli.run("users", "create", "--email", email, "--password-stdin", stdin=password)["user_id"]
        self.fixtures.cleanup.callback(self.cli.run, "users", "delete", user_id, "--yes", check=False, parse=False)
        for org_id, roles in memberships:
            self.cli.run("users", "orgs", "add", user_id, "--org", org_id, parse=False)
            for role in roles:
                self.cli.run("users", "roles", "grant", user_id, "--client", self.service, "--role", role, "--org", org_id)
        self.cli.run("users", "orgs", "set-primary", user_id, "--org", memberships[0][0], parse=False)
        return email, password

    def tokens(self, email: str, password: str, scopes: dict[str, str]) -> dict[str, str]:
        """One sign-in (Pyloros limits them per address), one token per named scope."""
        opener = sign_in(self.url, email, password)
        return {name: authorize(opener, self.url, *self.web, scope)["access_token"] for name, scope in scopes.items()}

    def table(self) -> OperatorTable:
        self.require_operator_role()
        orgs = {"tenant": self.organization("tenant"), "ops": self.organization("ops")}
        tokens: dict[str, str] = {}
        for name, memberships in OPERATOR_CALLERS.items():
            email, password = self.account(name, [(orgs[kind], roles) for kind, roles in memberships])
            scopes = {name: f"{SCOPE} {ADMIN_SCOPE}"}
            if name == "operator":
                scopes[NO_ADMIN_SCOPE] = SCOPE
            tokens |= self.tokens(email, password, scopes)
        for name, token in tokens.items():
            print(f"  INFO {name}: org_permissions = {json.dumps(decode_claims(token).get('org_permissions'))}")
        return OperatorTable(orgs["ops"], tokens)


def cargo_test(url: str, client: tuple[str, str], users: list[str], operator: dict[str, str], test_args: list[str]) -> int:
    env = {
        **os.environ,
        "RUSTDRIVE_TEST_PYLOROS_URL": url,
        "RUSTDRIVE_TEST_PYLOROS_CLIENT_ID": client[0],
        "RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET": client[1],
        "RUSTDRIVE_TEST_MATRIX_USERS": ",".join(users),
        "RUSTDRIVE_REQUIRE_PYLOROS": "1",
        **operator,
    }
    status = 0
    for package, target in TARGETS:
        command = cargo_command(package, target, test_args)
        print("+ " + " ".join(command), flush=True)
        status = subprocess.run(command, cwd=ROOT, env=env, check=False).returncode or status
    return status


def run(args: argparse.Namespace) -> int:
    env = read_env(args.env_file)
    url = (args.pyloros_url or os.environ.get("PYLOROS_URL") or env.get(ENV_PYLOROS_URL) or DEFAULT_PYLOROS_URL).rstrip("/")
    client = service_client(env)
    suffix = secrets.token_hex(4)
    print(f"Authorization matrix against {url} (suffix {suffix})")
    with Cyberauth(url) as cli, ExitStack() as cleanup:
        admin_session(cli, env.get(ENV_ADMIN_EMAIL, ""), env.get(ENV_ADMIN_PASSWORD))
        issuer = cli.run("discovery")["issuer"]
        fixtures = Fixtures(cli, suffix, ExitStack() if args.keep else cleanup)
        users = [fixtures.user(f"matrix-{name}") for name in USERS]
        operator = OperatorFixtures(cli, fixtures, url, env).table()
        if args.keep:
            print(f"kept: users {' '.join(users)}, the operator table's accounts and organizations")
        return cargo_test(url, client, users, operator.env(issuer), args.test_args)


def main(argv: list[str] | None = None) -> int:
    try:
        return run(parse_args(sys.argv[1:] if argv is None else argv))
    except Exception as err:  # SetupError and CLI failures: one line, not a traceback
        print(f"error: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
