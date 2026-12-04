"""Seeds the local Pyloros with Rustdrive's dev tenant: one organization and three users.

Development stack only (refuses a non-loopback Pyloros). Steps, each idempotent:
1. Register the Pyloros operator account (its email must be in Pyloros' ADMIN_EMAIL_LIST).
2. Run setup.py (scopes, resources, clients, roles, env file).
3. Create the organization and the member and guest users, add all three users to it and
   grant one role each (admin, member, guest) bound to that organization.
Generated passwords are printed once and kept in the git-ignored env file.
"""

from __future__ import annotations

import argparse
import json
import os
import secrets
import sys
import urllib.error
import urllib.request
from pathlib import Path

import setup
from pyloros_cli import (
    DEFAULT_ADMIN_EMAIL,
    DEFAULT_ENV_FILE,
    DEFAULT_PYLOROS_URL,
    ENV_ADMIN_EMAIL,
    ENV_ADMIN_PASSWORD,
    ENV_PYLOROS_URL,
    Cyberauth,
    SetupError,
    admin_session,
    fail,
    is_loopback,
    read_env,
    update_env,
)

ORG_SHORT_NAME = "rustdrive-dev"
ORG_NAME = "Rustdrive Dev"
EMAIL_DOMAIN = "rustdrive.example.com"  # Pyloros rejects reserved TLDs such as .test

# role key -> env key prefix. The admin user is also the Pyloros operator.
USERS = {"admin": "RUSTDRIVE_DEV_ADMIN", "member": "RUSTDRIVE_DEV_MEMBER", "guest": "RUSTDRIVE_DEV_GUEST"}


def new_password() -> str:
    return "Rd-" + secrets.token_urlsafe(24)


def register_operator(url: str, email: str, password: str) -> None:
    """Self-registers the operator through Pyloros' public endpoint (no admin exists yet)."""
    request = urllib.request.Request(
        f"{url}/api/v1/auth/register",
        data=json.dumps({"email": email, "password": password}).encode(),
        headers={"content-type": "application/json"},
    )
    try:
        urllib.request.urlopen(request, timeout=30).close()
    except urllib.error.HTTPError as err:
        detail = err.read().decode(errors="replace")[:300]
        raise SetupError(
            f"cannot register operator {email} ({err.code}): {detail}. If the account already "
            f"exists, put its password in {ENV_ADMIN_PASSWORD} or reset the stack (down -v)"
        ) from None


def ensure_operator(url: str, env_file: Path, report: setup.Report) -> None:
    stored = read_env(env_file)
    if stored.get(ENV_ADMIN_PASSWORD):
        report.unchanged(f"operator {stored.get(ENV_ADMIN_EMAIL, DEFAULT_ADMIN_EMAIL)}")
        return
    email = os.environ.get("PYLOROS_ADMIN_EMAIL") or DEFAULT_ADMIN_EMAIL
    password = new_password()
    register_operator(url, email, password)
    update_env(env_file, {ENV_PYLOROS_URL: url, ENV_ADMIN_EMAIL: email, ENV_ADMIN_PASSWORD: password})
    report.changed(f"operator {email} registered")
    print(f"\n  admin  {email}  password: {password}  (shown once; also in {env_file})\n")


def ensure_org(cli: Cyberauth, report: setup.Report) -> str:
    for org in cli.run("orgs", "list", "--all")["organizations"]:
        if org.get("short_name") == ORG_SHORT_NAME:
            if not org.get("is_active"):
                cli.run("orgs", "update", org["id"], "--active", "true")
                report.changed(f"organization {ORG_SHORT_NAME} reactivated")
            else:
                report.unchanged(f"organization {ORG_SHORT_NAME} ({org['id']})")
            return org["id"]
    org = cli.run("orgs", "create", "--name", ORG_NAME, "--short-name", ORG_SHORT_NAME)
    report.changed(f"organization {ORG_SHORT_NAME} created ({org['id']})")
    return org["id"]


def find_user(cli: Cyberauth, email: str) -> dict | None:
    users = cli.run("users", "list", "--search", email, "--all")["users"]
    return next((u for u in users if u["email"].lower() == email.lower()), None)


def ensure_user(cli: Cyberauth, report: setup.Report, env_file: Path, role: str) -> str:
    """Creates the user (or gives it a known password) and returns its id."""
    stored = read_env(env_file)
    prefix = USERS[role]
    email = stored.get(f"{prefix}_EMAIL") or f"{role}@{EMAIL_DOMAIN}"
    user = find_user(cli, email)
    if user and stored.get(f"{prefix}_PASSWORD"):
        report.unchanged(f"user {email}")
        return user["id"]
    password = new_password()
    if user:  # exists, password unknown here: dev stack, so set a new one
        cli.run("users", "set-password", user["id"], "--password-stdin", "--yes", stdin=password)
        report.changed(f"user {email} password reset")
        user_id = user["id"]
    else:
        user_id = cli.run("users", "create", "--email", email, "--password-stdin", stdin=password)["user_id"]
        report.changed(f"user {email} created")
    update_env(env_file, {f"{prefix}_EMAIL": email, f"{prefix}_PASSWORD": password})
    print(f"\n  {role:<6} {email}  password: {password}  (shown once; also in {env_file})\n")
    return user_id


def ensure_membership(cli: Cyberauth, report: setup.Report, user_id: str, email: str, org_id: str) -> None:
    orgs = cli.run("users", "orgs", "list", user_id)["organizations"]
    is_member = any(o["id"] == org_id for o in orgs)
    is_primary = cli.run("users", "get", user_id).get("organization_id") == org_id
    if not is_member:
        cli.run("users", "orgs", "add", user_id, "--org", org_id, parse=False)
        report.changed(f"{email} added to {ORG_SHORT_NAME}")
    if not is_primary:
        cli.run("users", "orgs", "set-primary", user_id, "--org", org_id, parse=False)
        report.changed(f"{email} primary organization set to {ORG_SHORT_NAME}")
    if is_member and is_primary:
        report.unchanged(f"{email} member of {ORG_SHORT_NAME} (primary)")


def ensure_role(cli: Cyberauth, report: setup.Report, user_id: str, email: str, org_id: str, client_id: str, role: str) -> None:
    grants = cli.run("users", "roles", "list", user_id).get("org_roles", {}).get(org_id, [])
    if any(g["client_id"] == client_id and g["role_key"] == role for g in grants):
        report.unchanged(f"{email} has role {role} in {ORG_SHORT_NAME}")
        return
    cli.run("users", "roles", "grant", user_id, "--client", client_id, "--role", role, "--org", org_id)
    report.changed(f"{email} granted role {role} in {ORG_SHORT_NAME}")


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="seed-dev.sh", description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: $PYLOROS_URL, the env file, then {DEFAULT_PYLOROS_URL}")
    return parser.parse_args(argv)


def run(args: argparse.Namespace) -> int:
    stored = read_env(args.env_file)
    url = args.pyloros_url or os.environ.get("PYLOROS_URL") or stored.get(ENV_PYLOROS_URL) or DEFAULT_PYLOROS_URL
    if not is_loopback(url):
        raise SetupError(f"seed-dev only seeds a local development Pyloros, not {url}")

    print(f"Seeding dev tenant on {url}")
    report = setup.Report()
    ensure_operator(url, args.env_file, report)
    setup.run(setup.parse_args(["--env-file", str(args.env_file), "--pyloros-url", url]))

    print("Dev tenant")
    stored = read_env(args.env_file)
    service_client = stored["RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID"]
    with Cyberauth(url) as cli:
        admin_session(cli, stored[ENV_ADMIN_EMAIL], stored[ENV_ADMIN_PASSWORD])
        org_id = ensure_org(cli, report)
        if update_env(args.env_file, {"RUSTDRIVE_DEV_ORG_ID": org_id}):
            report.changed("env file: organization id written")
        for role in USERS:
            if role == "admin":
                email = stored[ENV_ADMIN_EMAIL]
                operator = find_user(cli, email)
                if operator is None:
                    raise SetupError(f"operator account {email} not found: run setup.sh first")
                user_id = operator["id"]
            else:
                user_id = ensure_user(cli, report, args.env_file, role)
                email = read_env(args.env_file)[f"{USERS[role]}_EMAIL"]
            ensure_membership(cli, report, user_id, email, org_id)
            ensure_role(cli, report, user_id, email, org_id, service_client, role)
    print(f"seed: {len(report.changes)} change(s)" if report.changes else "seed: no changes")
    return 0


def main(argv: list[str] | None = None) -> int:
    try:
        return run(parse_args(sys.argv[1:] if argv is None else argv))
    except SetupError as err:
        fail(str(err))
    return 1


if __name__ == "__main__":
    sys.exit(main())
