"""Registers Rustdrive in Pyloros: scopes, protected resources, clients and the role catalog.

Idempotent: every object is read first and only created or updated when it is missing or
differs from the desired state below. A second run prints "no changes" and never rotates the
service client secret. Run it through deploy/pyloros/setup.sh.
"""

from __future__ import annotations

import argparse
import os
import sys
from dataclasses import dataclass, field
from pathlib import Path
from urllib.parse import urlsplit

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
    read_env,
    update_env,
)

API_AUDIENCE = "rustdrive-api"
MCP_AUDIENCE = "rustdrive-mcp"

PRODUCT_SCOPES = {
    "rustdrive:read": "Read Rustdrive files and folders",
    "rustdrive:write": "Create, change and delete Rustdrive files and folders",
    "rustdrive:share": "Share Rustdrive files and folders",
    "rustdrive:admin": "Administer a Rustdrive tenant",
}
REBAC_SCOPES = {
    "rebac:manage": "Manage relationships",
    "rebac:check": "Check relationships",
    "rebac:read": "Read relationships",
}
# Built-in Pyloros scopes the clients use; they are never created by this script.
OIDC_SCOPES = ["openid", "profile", "email", "roles", "offline_access"]

# Role keys are client-scoped slugs; tokens carry them as "<service client id>:<key>".
ROLES = {
    "admin": "Rustdrive tenant administrator",
    "member": "Rustdrive member",
    "guest": "Rustdrive guest (only what is shared with them)",
}

# The web app's dev server (npm run dev) and the compose `web` profile (deploy/web).
DEFAULT_WEB_ORIGINS = ["http://127.0.0.1:5173", "http://127.0.0.1:28080"]
CALLBACK_PATH = "/auth/callback"
# Where the SPA asks Pyloros to send the browser after sign-out (web/src/lib/models/auth/guard.ts).
SIGNED_OUT_PATH = "/signed-out"

SERVICE_SECRET_KEY = "RUSTDRIVE_PYLOROS_SERVICE_CLIENT_SECRET"
DEVICE_GRANT = "urn:ietf:params:oauth:grant-type:device_code"


@dataclass
class Report:
    changes: list[str] = field(default_factory=list)

    def changed(self, message: str) -> None:
        self.changes.append(message)
        print(f"  changed: {message}")

    def unchanged(self, message: str) -> None:
        print(f"  ok:      {message}")


def desired_resources(public_url: str) -> list[dict]:
    scopes = sorted(PRODUCT_SCOPES)
    return [
        {"resource": f"{public_url}/api", "name": "Rustdrive API", "audience": API_AUDIENCE, "scopes": scopes},
        {"resource": f"{public_url}/mcp", "name": "Rustdrive MCP", "audience": MCP_AUDIENCE, "scopes": scopes},
    ]


def post_logout_uris(redirect_uris: list[str]) -> list[str]:
    """The signed-out page on the origin of every web redirect URI."""
    origins = {f"{u.scheme}://{u.netloc}" for u in map(urlsplit, redirect_uris)}
    return sorted(origin + SIGNED_OUT_PATH for origin in origins)


def desired_clients(redirect_uris: list[str]) -> dict[str, dict]:
    user_scopes = sorted(OIDC_SCOPES + list(PRODUCT_SCOPES))
    return {
        "web": {
            "name": "rustdrive-web",
            "client_type": "public",
            "trusted": True,  # first-party SPA: no consent screen
            "grant_types": ["authorization_code", "refresh_token"],
            "allowed_scopes": user_scopes,
            "redirect_uris": sorted(redirect_uris),
            "post_logout_redirect_uris": post_logout_uris(redirect_uris),
            "access_token_audience": API_AUDIENCE,
        },
        "cli": {
            "name": "rustdrive-cli",
            "client_type": "public",
            "trusted": False,
            "grant_types": sorted([DEVICE_GRANT, "refresh_token"]),
            "allowed_scopes": user_scopes,
            "redirect_uris": None,
            "post_logout_redirect_uris": None,
            "access_token_audience": API_AUDIENCE,
        },
        "service": {
            "name": "rustdrive-service",
            "client_type": "confidential",
            "trusted": False,
            "grant_types": ["client_credentials"],
            "allowed_scopes": sorted([*REBAC_SCOPES, "roles:read"]),
            "redirect_uris": None,
            "post_logout_redirect_uris": None,
            # Sharing the API audience makes this client's role catalog appear in user tokens
            # minted for the web and CLI clients.
            "access_token_audience": API_AUDIENCE,
        },
    }


# --- reconcilers ----------------------------------------------------------------------------


def ensure_scopes(cli: Cyberauth, report: Report) -> None:
    existing = {s["name"]: s for s in cli.run("scopes", "list")["scopes"]}
    for name, description in {**PRODUCT_SCOPES, **REBAC_SCOPES}.items():
        current = existing.get(name)
        if current is None:
            cli.run("scopes", "create", name, "--description", description)
            report.changed(f"scope {name} created")
        elif current.get("source") == "builtin":
            report.unchanged(f"scope {name} (built-in)")
        elif current.get("description") != description or not current.get("active"):
            cli.run("scopes", "update", name, "--description", description, "--active", "true")
            report.changed(f"scope {name} updated")
        else:
            report.unchanged(f"scope {name}")


def ensure_resources(cli: Cyberauth, report: Report, public_url: str) -> None:
    existing = {r["resource"]: r for r in cli.run("resources", "list")["resources"]}
    for want in desired_resources(public_url):
        flags = ["--name", want["name"], "--audience", want["audience"], "--scope", ",".join(want["scopes"])]
        current = existing.get(want["resource"])
        if current is None:
            cli.run("resources", "create", want["resource"], *flags)
            report.changed(f"protected resource {want['resource']} created")
            continue
        same = (
            current.get("name") == want["name"]
            and current.get("audience") == want["audience"]
            and sorted(current.get("scopes") or []) == want["scopes"]
            and current.get("active")
        )
        if same:
            report.unchanged(f"protected resource {want['resource']}")
        elif current.get("source") != "admin":
            raise SetupError(
                f"protected resource {want['resource']} is defined by the deployment "
                "(OAUTH_PROTECTED_RESOURCES) and differs from what Rustdrive needs; fix it there"
            )
        else:
            cli.run("resources", "update", current["id"], *flags, "--active", "true")
            report.changed(f"protected resource {want['resource']} updated")


def client_flags(want: dict) -> list[str]:
    flags = [
        "--name", want["name"],
        "--client-type", want["client_type"],
        "--grant", ",".join(want["grant_types"]),
        "--scope", ",".join(want["allowed_scopes"]),
        "--access-token-audience", want["access_token_audience"],
    ]
    for uri in want["redirect_uris"] or []:
        flags += ["--redirect-uri", uri]
    for uri in want["post_logout_redirect_uris"] or []:
        flags += ["--post-logout-redirect-uri", uri]
    return flags


def client_matches(current: dict, want: dict) -> bool:
    return (
        current.get("client_type") == want["client_type"]
        and bool(current.get("trusted")) == want["trusted"]
        and sorted(current.get("grant_types") or []) == want["grant_types"]
        and sorted(current.get("allowed_scopes") or []) == want["allowed_scopes"]
        and sorted(current.get("redirect_uris") or []) == sorted(want["redirect_uris"] or [])
        and sorted(current.get("post_logout_redirect_uris") or []) == (want["post_logout_redirect_uris"] or [])
        and current.get("access_token_audience") == want["access_token_audience"]
        and current.get("active")
    )


def ensure_client(cli: Cyberauth, report: Report, want: dict, current: dict | None) -> tuple[str, str | None]:
    """Creates or corrects one client. Returns (client_id, new secret if it was just created)."""
    if current is None:
        trusted = ["--trusted"] if want["trusted"] else []
        body, secret = cli.create_with_secret("clients", "create", *client_flags(want), *trusted)
        client_id = body["client"]["client_id"]
        report.changed(f"client {want['name']} created ({client_id})")
        return client_id, secret
    client_id = current["client_id"]
    if client_matches(current, want):
        report.unchanged(f"client {want['name']} ({client_id})")
    else:
        trusted = ["--trusted", "true" if want["trusted"] else "false"]
        cli.run("clients", "update", client_id, *client_flags(want), *trusted, "--active", "true")
        report.changed(f"client {want['name']} updated")
    return client_id, None


def ensure_clients(
    cli: Cyberauth, report: Report, redirect_uris: list[str], known_secret: str | None, rotate: bool
) -> tuple[dict[str, str], str]:
    """Returns ({kind: client_id}, service client secret). Never rotates unless asked."""
    existing: dict[str, dict] = {}
    for client in cli.run("clients", "list", "--all")["clients"]:
        if client.get("registration_source") == "admin":
            existing.setdefault(client["name"], client)
    ids: dict[str, str] = {}
    secret = known_secret
    for kind, want in desired_clients(redirect_uris).items():
        ids[kind], new_secret = ensure_client(cli, report, want, existing.get(want["name"]))
        if kind == "service" and new_secret:
            secret = new_secret  # public clients get a secret too; with PKCE it stays unused
    if rotate:
        _, secret = cli.create_with_secret("clients", "rotate-secret", ids["service"], "--grace-seconds", "0", "--yes")
        report.changed("client rustdrive-service secret rotated")
    elif not secret:
        raise SetupError(
            f"client rustdrive-service ({ids['service']}) exists but its secret is not in the env "
            "file; rerun with --rotate-service-secret to issue a new one"
        )
    return ids, secret


def ensure_roles(cli: Cyberauth, report: Report, service_client_id: str) -> None:
    existing = {r["role_key"] for r in cli.run("clients", "roles", "list", service_client_id)["roles"]}
    for key, description in ROLES.items():
        if key in existing:
            report.unchanged(f"role {key} on rustdrive-service")
        else:
            cli.run("clients", "roles", "create", service_client_id, key, "--description", description)
            report.changed(f"role {key} on rustdrive-service created")


# --- entry point ----------------------------------------------------------------------------


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="setup.sh", description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: $PYLOROS_URL, the env file, then {DEFAULT_PYLOROS_URL}")
    parser.add_argument(
        "--public-url",
        default=os.environ.get("RUSTDRIVE_PUBLIC_URL", "https://rustdrive.localhost"),
        help="https base of the protected resources /api and /mcp",
    )
    parser.add_argument(
        "--web-redirect-uri",
        action="append",
        help=(
            "web client redirect URI (repeatable; default the callbacks of "
            f"{' and '.join(DEFAULT_WEB_ORIGINS)}). The post-logout redirect URI "
            f"<origin>{SIGNED_OUT_PATH} is registered for each origin"
        ),
    )
    parser.add_argument("--rotate-service-secret", action="store_true", help="issue a new service client secret")
    return parser.parse_args(argv)


def run(args: argparse.Namespace) -> int:
    stored = read_env(args.env_file)
    url = args.pyloros_url or os.environ.get("PYLOROS_URL") or stored.get(ENV_PYLOROS_URL) or DEFAULT_PYLOROS_URL
    email = os.environ.get("PYLOROS_ADMIN_EMAIL") or stored.get(ENV_ADMIN_EMAIL) or DEFAULT_ADMIN_EMAIL
    password_file = os.environ.get("PYLOROS_ADMIN_PASSWORD_FILE")
    password = Path(password_file).read_text().strip() if password_file else stored.get(ENV_ADMIN_PASSWORD)
    redirect_uris = args.web_redirect_uri or [origin + CALLBACK_PATH for origin in DEFAULT_WEB_ORIGINS]
    if not args.public_url.startswith("https://"):
        raise SetupError("--public-url must be https (Pyloros only accepts https protected resources)")

    print(f"Pyloros setup against {url}")
    report = Report()
    with Cyberauth(url) as cli:
        admin_session(cli, email, password)  # stops here, before any change, without admin rights
        issuer = cli.run("discovery")["issuer"]
        ensure_scopes(cli, report)
        ensure_resources(cli, report, args.public_url.rstrip("/"))
        ids, secret = ensure_clients(
            cli, report, redirect_uris, stored.get(SERVICE_SECRET_KEY), args.rotate_service_secret
        )
        # Persist the ids and the one-time secret before anything else can fail.
        outputs = {
            ENV_PYLOROS_URL: url,
            "RUSTDRIVE_IDENTITY__ISSUER": issuer,
            "RUSTDRIVE_PYLOROS_AUDIENCE": API_AUDIENCE,
            "RUSTDRIVE_PYLOROS_WEB_CLIENT_ID": ids["web"],
            "RUSTDRIVE_PYLOROS_WEB_REDIRECT_URI": redirect_uris[0],
            "RUSTDRIVE_PYLOROS_CLI_CLIENT_ID": ids["cli"],
            "RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID": ids["service"],
            SERVICE_SECRET_KEY: secret,
        }
        if update_env(args.env_file, outputs):
            report.changed(f"env file {args.env_file} written")
        else:
            report.unchanged(f"env file {args.env_file}")
        ensure_roles(cli, report, ids["service"])
    print(f"setup: {len(report.changes)} change(s)" if report.changes else "setup: no changes")
    return 0


def main(argv: list[str] | None = None) -> int:
    try:
        return run(parse_args(sys.argv[1:] if argv is None else argv))
    except SetupError as err:
        fail(str(err))
    return 1


if __name__ == "__main__":
    sys.exit(main())
