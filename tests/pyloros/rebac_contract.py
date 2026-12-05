"""Runs the ReBAC adapter contract suite against a running Pyloros (tasks 2.3, 2.4).

The suite (crates/application/src/rebac_contract.rs) grants to real accounts, which Pyloros
requires, so this script creates four users and an organization holding the first of them,
runs `cargo test -p rustdrive-auth-pyloros --test rebac_contract` against the Rustdrive service
client (whose graph holds the installed model), and removes the accounts again. Each case
writes to fresh object ids and deletes its relationships, so the dev graph is left as it was.

Usage: python3 tests/pyloros/rebac_contract.py [--env-file PATH] [--pyloros-url URL] [--keep]
       [--package NAME --test NAME] [-- test binary arguments, e.g. --nocapture or a test name]
`--package rustdrive --test sharing_nodes` runs the two-node sharing test (task 2.5) on the same
accounts instead; it also needs RUSTDRIVE_TEST_DATABASE_URL and RUSTDRIVE_CONFORMANCE_ENDPOINT, and
fails without them. That test deletes its folder, but the `organizer` and root `parent` tuples of
the two test users' personal drives stay in the dev graph.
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
    SetupError,
    admin_session,
    read_env,
)
from test_rebac_model import Fixtures  # noqa: E402

ENV_SERVICE_ID = "RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID"
ENV_SERVICE_SECRET = "RUSTDRIVE_PYLOROS_SERVICE_CLIENT_SECRET"
USERS = 4


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: $PYLOROS_URL, the env file, then {DEFAULT_PYLOROS_URL}")
    parser.add_argument("--keep", action="store_true", help="keep the test organization and users")
    parser.add_argument("--package", default="rustdrive-auth-pyloros", help="cargo package of the test")
    parser.add_argument("--test", default="rebac_contract", help="integration test target to run")
    parser.add_argument("test_args", nargs="*", help="passed to the test binary (after cargo test's --)")
    return parser.parse_args(argv)


def cargo_command(package: str, target: str, test_args: list[str]) -> list[str]:
    """`cargo test` for one target; `test_args` go to the test binary, as after `cargo test --`."""
    command = ["cargo", "test", "--locked", "-p", package, "--test", target]
    return [*command, "--", *test_args] if test_args else command


def service_client(env: dict[str, str]) -> tuple[str, str]:
    client_id, secret = env.get(ENV_SERVICE_ID), env.get(ENV_SERVICE_SECRET)
    if not client_id or not secret:
        raise SetupError(f"{ENV_SERVICE_ID} and {ENV_SERVICE_SECRET} are not in the env file: run deploy/pyloros/seed-dev.sh")
    return client_id, secret


def cargo_test(
    url: str, client: tuple[str, str], users: list[str], org: str, target: tuple[str, str], test_args: list[str]
) -> int:
    env = {
        **os.environ,
        "RUSTDRIVE_TEST_PYLOROS_URL": url,
        "RUSTDRIVE_TEST_PYLOROS_CLIENT_ID": client[0],
        "RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET": client[1],
        "RUSTDRIVE_TEST_PYLOROS_USERS": ",".join(users),
        "RUSTDRIVE_TEST_PYLOROS_ORG": org,
        "RUSTDRIVE_REQUIRE_PYLOROS": "1",
    }
    command = cargo_command(*target, test_args)
    print("+ " + " ".join(command), flush=True)
    return subprocess.run(command, cwd=ROOT, env=env, check=False).returncode


def run(args: argparse.Namespace) -> int:
    env = read_env(args.env_file)
    url = (args.pyloros_url or os.environ.get("PYLOROS_URL") or env.get(ENV_PYLOROS_URL) or DEFAULT_PYLOROS_URL).rstrip("/")
    client = service_client(env)
    suffix = secrets.token_hex(4)
    print(f"{args.package} --test {args.test} against {url} (suffix {suffix})")
    with Cyberauth(url) as cli, ExitStack() as cleanup:
        admin_session(cli, env.get(ENV_ADMIN_EMAIL, ""), env.get(ENV_ADMIN_PASSWORD))
        fixtures = Fixtures(cli, suffix, ExitStack() if args.keep else cleanup)
        org = fixtures.organization()
        users = [fixtures.user(f"adapter-{n}") for n in range(USERS)]
        fixtures.join(users[0], org)
        if args.keep:
            print(f"kept: organization {org}, users {' '.join(users)}")
        return cargo_test(url, client, users, org, (args.package, args.test), args.test_args)


def main(argv: list[str] | None = None) -> int:
    try:
        return run(parse_args(sys.argv[1:] if argv is None else argv))
    except Exception as err:  # SetupError and CLI failures: one line, not a traceback
        print(f"error: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
