"""Runs the role x endpoint authorization matrix and the perf budgets on a running Pyloros.

Tasks 3.1 and 3.7 (exit gates 8.1 and 8.3), and phase-3 task 6.6. The matrix (crates/interfaces/
http/tests/authz_matrix.rs) grants roles to real accounts, which Pyloros requires, so this script
creates six users, runs the matrix and the listing and search perf budgets (crates/bin/rustdrive/
tests/listing_perf.rs and search_perf.rs, which also need RUSTDRIVE_TEST_DATABASE_URL; the search
budget seeds 10,000 nodes unless RUSTDRIVE_SEARCH_PERF_NODES says otherwise) against the
Rustdrive service client (whose graph holds the installed model), and removes the users again.
Every matrix cell starts its object IDs at a random point and every test deletes the
relationships it wrote, so the dev graph is left as it was.

The operator table (tui-console K11) runs on every pass but never on the graph: its permission,
`drive.operator.read`, arrives in the token's `org_permissions` for the operator organization,
so no matrix account needs it. deploy/pyloros/test_setup.py checks that setup.sh grants it to the
`operator` role and to no other.

Usage: python3 tests/pyloros/authz_matrix.py [--env-file PATH] [--pyloros-url URL] [--keep]
       [-- test binary arguments, e.g. --nocapture or a test name]
Needs the operator's and the service client's credentials in the env file
(deploy/pyloros/seed-dev.sh writes them) and the cyberauth CLI (on PATH or $CYBERAUTH).
"""

from __future__ import annotations

import argparse
import os
import secrets
import subprocess
import sys
from contextlib import ExitStack
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "deploy" / "pyloros"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from pyloros_cli import (  # noqa: E402
    DEFAULT_ENV_FILE,
    DEFAULT_PYLOROS_URL,
    ENV_ADMIN_EMAIL,
    ENV_ADMIN_PASSWORD,
    ENV_PYLOROS_URL,
    Cyberauth,
    admin_session,
    read_env,
)
from rebac_contract import cargo_command, service_client  # noqa: E402
from test_rebac_model import Fixtures  # noqa: E402

# The test targets: the matrix, and the listing and search perf budgets (which skip without
# RUSTDRIVE_TEST_DATABASE_URL).
TARGETS = (("rustdrive-http", "authz_matrix"), ("rustdrive", "listing_perf"), ("rustdrive", "search_perf"))

# The matrix's accounts, in the order of RUSTDRIVE_TEST_MATRIX_USERS.
USERS = ("drive-owner", "owner", "editor", "commenter", "viewer", "stranger")


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: $PYLOROS_URL, the env file, then {DEFAULT_PYLOROS_URL}")
    parser.add_argument("--keep", action="store_true", help="keep the test users")
    parser.add_argument("test_args", nargs="*", help="passed to the test binary (after cargo test's --)")
    return parser.parse_args(argv)


def cargo_test(url: str, client: tuple[str, str], users: list[str], test_args: list[str]) -> int:
    env = {
        **os.environ,
        "RUSTDRIVE_TEST_PYLOROS_URL": url,
        "RUSTDRIVE_TEST_PYLOROS_CLIENT_ID": client[0],
        "RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET": client[1],
        "RUSTDRIVE_TEST_MATRIX_USERS": ",".join(users),
        "RUSTDRIVE_REQUIRE_PYLOROS": "1",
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
        fixtures = Fixtures(cli, suffix, ExitStack() if args.keep else cleanup)
        users = [fixtures.user(f"matrix-{name}") for name in USERS]
        if args.keep:
            print(f"kept: users {' '.join(users)}")
        return cargo_test(url, client, users, args.test_args)


def main(argv: list[str] | None = None) -> int:
    try:
        return run(parse_args(sys.argv[1:] if argv is None else argv))
    except Exception as err:  # SetupError and CLI failures: one line, not a traceback
        print(f"error: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
