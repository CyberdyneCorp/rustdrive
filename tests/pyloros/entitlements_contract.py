"""The entitlement listing Rustdrive's plan sync reads, against a running Pyloros (quotas task 3.7).

As the setup's Pyloros administrator it creates an organization and a user, grants the
organization `rustdrive` entitlements (`pro`, then `team`, then one expiring in ten minutes) and
the user a personal one, and reads them through the listing exactly as
`PylorosEntitlementDirectory` does (`GET /api/v1/admin/entitlements?organization_id=&product_key=
&page_size=200&page=1`): every field the adapter parses is checked, the personal grant must not
appear under the organization filter, and a revoked grant reads back `revoked` with
`revoked_at`. Last, it pins design Q4's gap: the Rustdrive service client's client-credentials
token is refused (401). When a new Pyloros pin accepts it, this test fails, and `pyloros` plan
source can be switched on (docs/pyloros.md).

Usage: python3 tests/pyloros/entitlements_contract.py [--env-file PATH] [--pyloros-url URL] [--keep]
Needs the operator's and the service client's credentials in the env file
(deploy/pyloros/seed-dev.sh writes them) and the cyberauth CLI (on PATH or $CYBERAUTH).
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import secrets
import sys
import urllib.error
import urllib.parse
import urllib.request
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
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
from rebac_contract import service_client  # noqa: E402
from test_rebac_model import Fixtures  # noqa: E402

PRODUCT = "rustdrive"
LISTING = "/api/v1/admin/entitlements"
# The fields PylorosEntitlementDirectory parses (crates/adapters/auth-pyloros/src/entitlements.rs).
PARSED = ("id", "product_key", "plan", "status", "user_id", "organization_id", "expires_at", "revoked_at")


def check(ok: bool, what: str, detail: object = "") -> None:
    if not ok:
        raise AssertionError(f"{what}: {detail}")
    print(f"ok - {what}")


def rfc3339(value: str | None) -> datetime | None:
    return None if value is None else datetime.fromisoformat(value.replace("Z", "+00:00"))


def listing(cli: Cyberauth, org: str) -> dict:
    """The organization's grants of the product, as the adapter asks for them."""
    query = [f"organization_id={org}", f"product_key={PRODUCT}", "page_size=200", "page=1"]
    args = ["api", "GET", LISTING]
    for q in query:
        args += ["-q", q]
    return cli.run(*args)


def grant(cli: Cyberauth, owner: tuple[str, str], plan: str, expires_at: str | None = None) -> dict:
    args = ["entitlements", "grant", f"--{owner[0]}", owner[1], "--product", PRODUCT, "--plan", plan]
    if expires_at:
        args += ["--expires-at", expires_at]
    return cli.run(*args)


def check_page(page: dict, org: str, plans: list[str], soon: datetime) -> dict[str, dict]:
    check(set(page) >= {"entitlements", "page", "page_size", "total"}, "the page carries its items and total", page.keys())
    items = page["entitlements"]
    check(page["total"] == len(items) == len(plans), "every organization grant and only those are listed", items)
    by_plan = {item["plan"]: item for item in items}
    check(sorted(by_plan) == sorted(plans), "the plans read back", sorted(by_plan))
    for item in items:
        missing = [f for f in PARSED if f not in item]
        check(not missing, f"grant {item['plan']} has every parsed field", missing)
        check(item["product_key"] == PRODUCT and item["organization_id"] == org, f"grant {item['plan']} is the organization's", item)
        check(item["user_id"] is None and item["status"] == "active", f"grant {item['plan']} is active and not personal", item)
        check(isinstance(item["id"], str) and item["revoked_at"] is None, f"grant {item['plan']} has an id and no revocation", item)
    expiry = rfc3339(by_plan["soon"]["expires_at"])
    check(expiry is not None and abs((expiry - soon).total_seconds()) < 1, "the expiry is RFC 3339 and exact", by_plan["soon"])
    check(by_plan["pro"]["expires_at"] is None, "a grant without expiry reads null", by_plan["pro"])
    return by_plan


def service_token(url: str, client: tuple[str, str]) -> str:
    """A client-credentials token of the Rustdrive service client (its `roles:read` scope)."""
    basic = base64.b64encode(f"{client[0]}:{client[1]}".encode()).decode()
    body = urllib.parse.urlencode({"grant_type": "client_credentials", "scope": "roles:read"}).encode()
    request = urllib.request.Request(
        f"{url}/api/v1/auth/oauth2/token", data=body, headers={"Authorization": f"Basic {basic}"}
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)["access_token"]


def service_status(url: str, token: str, org: str) -> int:
    query = urllib.parse.urlencode({"organization_id": org, "product_key": PRODUCT, "page_size": 200, "page": 1})
    request = urllib.request.Request(f"{url}{LISTING}?{query}", headers={"Authorization": f"Bearer {token}"})
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status
    except urllib.error.HTTPError as err:
        return err.code


def run(args: argparse.Namespace) -> int:
    env = read_env(args.env_file)
    url = (args.pyloros_url or os.environ.get("PYLOROS_URL") or env.get(ENV_PYLOROS_URL) or DEFAULT_PYLOROS_URL).rstrip("/")
    client = service_client(env)
    suffix = secrets.token_hex(4)
    print(f"entitlement listing contract against {url} (suffix {suffix})")
    with Cyberauth(url) as cli, ExitStack() as cleanup:
        admin_session(cli, env.get(ENV_ADMIN_EMAIL, ""), env.get(ENV_ADMIN_PASSWORD))
        fixtures = Fixtures(cli, suffix, ExitStack() if args.keep else cleanup)
        org = fixtures.organization()
        user = fixtures.user("entitlements")
        fixtures.join(user, org)

        soon = (datetime.now(timezone.utc) + timedelta(minutes=10)).replace(microsecond=0)
        grant(cli, ("org", org), "pro")
        grant(cli, ("org", org), "team")
        grant(cli, ("org", org), "soon", soon.strftime("%Y-%m-%dT%H:%M:%SZ"))
        personal = grant(cli, ("user", user), "personal")
        by_plan = check_page(listing(cli, org), org, ["pro", "team", "soon"], soon)
        check(personal.get("id") not in {item["id"] for item in by_plan.values()}, "a member's personal grant is not listed")

        cli.run("--yes", "entitlements", "revoke", by_plan["team"]["id"], parse=False)
        after = {item["plan"]: item for item in listing(cli, org)["entitlements"]}
        team = after["team"]
        check(team["status"] == "revoked" and rfc3339(team["revoked_at"]) is not None, "a revoked grant reads revoked with revoked_at", team)

        status = service_status(url, service_token(url, client), org)
        check(status == 401, "the service client's token is refused (design Q4; pyloros plan source waits for a Pyloros change)", status)
        if args.keep:
            print(f"kept: organization {org}, user {user}")
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: $PYLOROS_URL, the env file, then {DEFAULT_PYLOROS_URL}")
    parser.add_argument("--keep", action="store_true", help="keep the test organization, user and grants")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    try:
        return run(parse_args(sys.argv[1:] if argv is None else argv))
    except (SetupError, AssertionError, OSError) as err:
        print(f"error: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
