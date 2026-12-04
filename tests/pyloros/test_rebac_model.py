"""Contract test of deploy/pyloros/rebac-model.json against a running Pyloros (task 1.1).

It proves the assumptions of design D-2.2 on the pinned Pyloros:
- a variant of the model whose `drive` lacks `write` is rejected with 422 and installs nothing;
- the model installs (204) and reads back with the same digest;
- organizer -> drive -> folder -> file yields `manage` on the file, and nothing elsewhere;
- a drive's group members get `read` (not `write`) on a file below it;
- a file at the 14-level nesting cap is readable through organization membership and through a
  drive group (the 16-hop path), an outsider gets an explicit denial there, and one level
  deeper Pyloros answers 503 (see test_depth).

Isolation: the test registers its own confidential client (each client has its own graph and
model), organization and two users, all with a random suffix, and removes them at the end
(users are erased; Pyloros keeps deleted clients and organizations as inactive rows). The dev
tenant and rustdrive-service are untouched.

Usage: python3 tests/pyloros/test_rebac_model.py [--env-file PATH] [--pyloros-url URL] [--keep]
Needs the Pyloros operator's credentials in the env file (deploy/pyloros/seed-dev.sh writes
them) and the cyberauth CLI (on PATH or $CYBERAUTH).
"""

from __future__ import annotations

import argparse
import copy
import os
import secrets
import sys
from contextlib import ExitStack
from pathlib import Path

DEPLOY = Path(__file__).resolve().parents[2] / "deploy" / "pyloros"
sys.path.insert(0, str(DEPLOY))

import rebac  # noqa: E402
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

REBAC = "/api/v1/clients/me/rebac"
NESTING_CAP = 14  # folder levels below a drive root (phase 1)


def check(condition: bool, message: str, detail: object = None) -> None:
    if not condition:
        raise AssertionError(f"{message}: {detail}" if detail is not None else message)
    print(f"  PASS {message}")


def ref(kind: str, ident: str) -> dict:
    return {"type": kind, "id": ident}


def tuple_(obj: dict, relation: str, subject: dict) -> dict:
    return {"object": obj, "relation": relation, "subject": subject}


class Graph:
    """The test client's view of Pyloros: model, relationship writes and checks."""

    def __init__(self, url: str, token: str):
        self.url = url
        self.token = token

    def put_model(self, model: dict) -> rebac.Response:
        return rebac.install_model(self.url, self.token, model)

    def model(self) -> dict | None:
        return rebac.installed_model(self.url, self.token)

    def write(self, writes: list[dict]) -> None:
        resp = rebac.request("POST", f"{self.url}{REBAC}/relationships/batch", self.token, {"writes": writes})
        check(resp.status == 204, f"relationship batch of {len(writes)} writes accepted", resp.body)

    def check(self, user: str, permission: str, obj: dict) -> rebac.Response:
        body = {"user_id": user, "object": obj, "permission": permission}
        return rebac.request("POST", f"{self.url}{REBAC}/check", self.token, body)

    def allowed(self, user: str, permission: str, obj: dict) -> bool:
        resp = self.check(user, permission, obj)
        if resp.status != 200 or not isinstance(resp.body, dict):
            raise AssertionError(f"check {permission} on {obj} -> {resp.status}: {resp.body}")
        return resp.body["allowed"] is True


# --- fixtures -------------------------------------------------------------------------------


class Fixtures:
    """Creates the test client, organization and users, and undoes that on close."""

    def __init__(self, cli: Cyberauth, suffix: str, cleanup: ExitStack):
        self.cli = cli
        self.suffix = suffix
        self.cleanup = cleanup

    def client(self) -> tuple[str, str]:
        body, secret = self.cli.create_with_secret(
            "clients", "create",
            "--name", f"rustdrive-rebac-contract-{self.suffix}",
            "--client-type", "confidential",
            "--grant", "client_credentials",
            "--scope", "rebac:manage,rebac:check,rebac:read",
        )
        client_id = body["client"]["client_id"]
        self.cleanup.callback(self.cli.run, "clients", "delete", client_id, "--yes", check=False, parse=False)
        return client_id, secret

    def organization(self) -> str:
        short = f"rd-contract-{self.suffix}"
        org_id = self.cli.run("orgs", "create", "--name", short, "--short-name", short)["id"]
        self.cleanup.callback(self.cli.run, "orgs", "delete", org_id, "--yes", check=False, parse=False)
        return org_id

    def user(self, name: str) -> str:
        email = f"{name}-{self.suffix}@rustdrive.example.com"
        password = "Rd-" + secrets.token_urlsafe(24)
        user_id = self.cli.run("users", "create", "--email", email, "--password-stdin", stdin=password)["user_id"]
        self.cleanup.callback(self.cli.run, "users", "delete", user_id, "--yes", check=False, parse=False)
        return user_id

    def join(self, user_id: str, org_id: str) -> None:
        self.cli.run("users", "orgs", "add", user_id, "--org", org_id, parse=False)


# --- cases ----------------------------------------------------------------------------------


def without_drive_write(model: dict) -> dict:
    variant = copy.deepcopy(model)
    del variant["types"]["drive"]["permissions"]["write"]
    return variant


def test_install(graph: Graph, model: dict) -> None:
    resp = graph.put_model(without_drive_write(model))
    check(resp.status == 422, "a model whose drive lacks write is rejected with 422", resp.status)
    check(graph.model() is None, "the rejected model installed nothing")
    resp = graph.put_model(model)
    check(resp.status == 204, "the repo model installs (204)", resp.body)
    check(rebac.digest(graph.model()) == rebac.digest(model), "the installed model reads back with the repo digest")
    check(graph.put_model(model).status == 204, "installing the same model again is accepted (204)")


def test_inheritance(graph: Graph, s: str, alice: str, bob: str) -> None:
    drive, folder, file = ref("drive", f"d-{s}"), ref("folder", f"f-{s}"), ref("file", f"x-{s}")
    group = ref("group", f"g-{s}")
    graph.write([
        tuple_(drive, "organizer", ref("user", alice)),
        tuple_(folder, "parent", drive),
        tuple_(file, "parent", folder),
        tuple_(group, "member", ref("user", bob)),
        tuple_(drive, "member_group", group),
    ])
    check(graph.allowed(alice, "manage", file), "organizer -> drive -> folder -> file yields manage on the file")
    check(not graph.allowed(alice, "manage", ref("file", f"other-{s}")), "the organizer has nothing on an unrelated file")
    check(graph.allowed(bob, "read", file), "a member of the drive's group reads the file")
    check(not graph.allowed(bob, "write", file), "a member of the drive's group cannot write the file")


def chain(graph: Graph, name: str, relation: str, subject: dict, levels: int) -> dict:
    """drive -relation-> subject, then `levels` nested folders, then a file. Returns the file."""
    drive = ref("drive", name)
    writes = [tuple_(drive, relation, subject)]
    parent = drive
    for level in range(1, levels + 1):
        folder = ref("folder", f"{name}-{level}")
        writes.append(tuple_(folder, "parent", parent))
        parent = folder
    file = ref("file", f"{name}-file")
    writes.append(tuple_(file, "parent", parent))
    graph.write(writes)
    return file


def expect(graph: Graph, user: str, file: dict, want: object, message: str) -> None:
    resp = graph.check(user, "read", file)
    got = resp.body.get("allowed") if resp.status == 200 and isinstance(resp.body, dict) else resp.status
    check(got == want, message, (resp.status, resp.body))


def test_depth(graph: Graph, s: str, org_id: str, member: str, outsider: str) -> None:
    """The longest path a Rustdrive check walks: file -> 14 folders -> drive -> group or org.

    Pyloros resolves organization membership on the drive itself, while a group is one more
    object (file 0, folders 1-14, drive 15, group 16). The group path is therefore the one
    that meets the 16-hop limit exactly at the nesting cap; the org path reaches it one folder
    deeper. Both boundaries are pinned so a Pyloros upgrade that counts hops differently fails here.
    """
    group = ref("group", f"deep-{s}")
    graph.write([tuple_(group, "member", ref("user", member))])
    org = ref("organization", org_id)
    by_org = chain(graph, f"org{NESTING_CAP}-{s}", "org", org, NESTING_CAP)
    expect(graph, member, by_org, True, f"a file {NESTING_CAP} folders deep is readable through org membership (200 allow)")
    expect(graph, outsider, by_org, False, "an outsider gets an explicit denial at the cap (200 deny)")
    # The org path is one hop shorter than the group path: pin where it ends (docs/pyloros.md).
    org_last = chain(graph, f"org{NESTING_CAP + 1}-{s}", "org", org, NESTING_CAP + 1)
    expect(graph, member, org_last, True, f"{NESTING_CAP + 1} folders deep through org membership (16 hops) is allowed (200 allow)")
    org_over = chain(graph, f"org{NESTING_CAP + 2}-{s}", "org", org, NESTING_CAP + 2)
    expect(graph, member, org_over, 503, f"{NESTING_CAP + 2} folders deep through org membership (17 hops) is undecided (503)")
    by_group = chain(graph, f"group{NESTING_CAP}-{s}", "member_group", group, NESTING_CAP)
    expect(graph, member, by_group, True, f"a file {NESTING_CAP} folders deep is readable through a drive group (16 hops, 200 allow)")
    too_deep = chain(graph, f"group{NESTING_CAP + 1}-{s}", "member_group", group, NESTING_CAP + 1)
    expect(graph, member, too_deep, 503, f"{NESTING_CAP + 1} folders deep through a group (17 hops) is undecided (503), never a denial")


# --- entry point ----------------------------------------------------------------------------


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: $PYLOROS_URL, the env file, then {DEFAULT_PYLOROS_URL}")
    parser.add_argument("--keep", action="store_true", help="keep the test client, organization and users")
    return parser.parse_args(argv)


def run(args: argparse.Namespace) -> None:
    env = read_env(args.env_file)
    url = (args.pyloros_url or os.environ.get("PYLOROS_URL") or env.get(ENV_PYLOROS_URL) or DEFAULT_PYLOROS_URL).rstrip("/")
    suffix = secrets.token_hex(4)
    model = rebac.load_model()
    print(f"ReBAC model contract test against {url} (suffix {suffix})")
    with Cyberauth(url) as cli, ExitStack() as cleanup:
        admin_session(cli, env.get(ENV_ADMIN_EMAIL, ""), env.get(ENV_ADMIN_PASSWORD))
        fixtures = Fixtures(cli, suffix, ExitStack() if args.keep else cleanup)
        client_id, secret = fixtures.client()
        org_id = fixtures.organization()
        # alice is in the organization; bob is not (he only joins a group in test_inheritance).
        alice, bob = fixtures.user("contract-alice"), fixtures.user("contract-bob")
        fixtures.join(alice, org_id)
        graph = Graph(url, rebac.service_token(url, client_id, secret, "rebac:manage rebac:check rebac:read"))
        test_install(graph, model)
        test_inheritance(graph, suffix, alice, bob)
        test_depth(graph, suffix, org_id, alice, bob)
    print("ALL PASSED")


def main(argv: list[str] | None = None) -> int:
    try:
        run(parse_args(sys.argv[1:] if argv is None else argv))
    except AssertionError as err:
        print(f"FAIL {err}", file=sys.stderr)
        return 1
    except Exception as err:  # SetupError and CLI failures: one line, not a traceback
        print(f"error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
