"""Contract test of the /mcp protected resource on a running Pyloros (phase 4b task 2.7).

It proves what the MCP server (design D-4b.5 C3, C4) assumes of the pinned Pyloros:
- the `/mcp` resource is registered and active with audience `rustdrive-mcp` and exactly the
  four product scopes, and discovery advertises dynamic client registration;
- an MCP client registers itself (public, no secret, loopback redirect URI) and is offered the
  four product scopes;
- a seeded user signs in, approves the consent page, and the authorization-code flow with PKCE
  and `resource=<the /mcp URL>` yields an access token with `aud` `rustdrive-mcp`, the client's
  id and the product scopes; a replayed code and a wrong PKCE verifier are refused;
- that token, and the one a refresh returns, carry everything Rustdrive's authenticator reads:
  the dev organization as primary `org` and in `orgs` (what `select_org` needs) and the user's
  organization role claims (`org_roles` holds `<rustdrive-service id>:<role>` for it), which
  settles open question 1 of the 4b streams. `org_permissions` is
  printed, not asserted: Pyloros fills it only for an audience some admin client also uses,
  and Rustdrive derives product permissions from the role (decision A4).

Isolation: the test registers one dynamic client and deletes it at the end (`--keep` leaves it).
The consent it records belongs to that client. Pyloros allows 10 registrations per address and
hour by default (RATELIMIT_DCR_PER_HOUR), so rerun it sparingly.

Usage: python3 tests/pyloros/test_mcp_resource.py [--env-file PATH] [--pyloros-url URL]
                                                  [--user member|admin|guest] [--keep]
Needs the env file deploy/pyloros/seed-dev.sh writes (operator, service client, dev
organization and users) and the cyberauth CLI (on PATH or $CYBERAUTH).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.cookiejar
import json
import os
import re
import secrets
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path

DEPLOY = Path(__file__).resolve().parents[2] / "deploy" / "pyloros"
sys.path.insert(0, str(DEPLOY))

from login import decode_claims  # noqa: E402
from pyloros_cli import (  # noqa: E402
    DEFAULT_ENV_FILE,
    DEFAULT_PYLOROS_URL,
    ENV_ADMIN_EMAIL,
    ENV_ADMIN_PASSWORD,
    ENV_PYLOROS_URL,
    CliError,
    Cyberauth,
    admin_session,
    read_env,
)
from setup import MCP_AUDIENCE, PRODUCT_SCOPES  # noqa: E402

OAUTH = "/api/v1/auth/oauth2"
# Nothing listens here: the test reads the code from the Location header, like a native client
# would read it from its loopback listener.
REDIRECT_URI = "http://127.0.0.1:47123/callback"
PRODUCT = sorted(PRODUCT_SCOPES)
TICKET = re.compile(r'name="ticket"\s+value="([^"]+)"')


def check(condition: bool, message: str, detail: object = None) -> None:
    if not condition:
        raise AssertionError(f"{message}: {detail}" if detail is not None else message)
    print(f"  PASS {message}")


@dataclass
class Reply:
    status: int
    headers: dict[str, str]
    body: str

    def json(self) -> dict:
        return json.loads(self.body) if self.body else {}

    def location(self) -> str:
        return self.headers.get("location", "")


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class Browser:
    """A cookie-keeping HTTP client that never follows redirects."""

    def __init__(self, base_url: str):
        self.base_url = base_url.rstrip("/")
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()), _NoRedirect
        )

    def send(self, method: str, path: str, body: bytes | None = None, content_type: str | None = None) -> Reply:
        url = path if path.startswith("http") else self.base_url + path
        headers = {"content-type": content_type} if content_type else {}
        request = urllib.request.Request(url, data=body, method=method, headers=headers)
        try:
            with self.opener.open(request, timeout=30) as resp:
                return Reply(resp.status, {k.lower(): v for k, v in resp.headers.items()}, resp.read().decode())
        except urllib.error.HTTPError as err:
            return Reply(err.code, {k.lower(): v for k, v in err.headers.items()}, err.read().decode(errors="replace"))

    def get(self, path: str) -> Reply:
        return self.send("GET", path)

    def post_json(self, path: str, body: dict) -> Reply:
        return self.send("POST", path, json.dumps(body).encode(), "application/json")

    def post_form(self, path: str, fields: dict) -> Reply:
        return self.send("POST", path, urllib.parse.urlencode(fields).encode(), "application/x-www-form-urlencoded")


def pkce_pair() -> tuple[str, str]:
    verifier = secrets.token_urlsafe(48)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    return verifier, challenge


def query_of(location: str) -> dict[str, str]:
    return {k: v[0] for k, v in urllib.parse.parse_qs(urllib.parse.urlsplit(location).query).items()}


def audiences(claims: dict) -> list[str]:
    aud = claims.get("aud")
    return aud if isinstance(aud, list) else [aud]


# --- steps ----------------------------------------------------------------------------------


def mcp_resource(cli: Cyberauth) -> str:
    """The registered /mcp resource, checked against what setup.py registers. Returns its URL."""
    found = [r for r in cli.run("resources", "list")["resources"] if r.get("audience") == MCP_AUDIENCE]
    check(len(found) == 1, f"exactly one protected resource has audience {MCP_AUDIENCE}", found)
    resource = found[0]
    check(resource["resource"].endswith("/mcp"), "the rustdrive-mcp resource is the /mcp URL", resource["resource"])
    check(bool(resource.get("active")), "the /mcp resource is active", resource)
    check(sorted(resource.get("scopes") or []) == PRODUCT, f"the /mcp resource offers exactly {PRODUCT}", resource.get("scopes"))
    return resource["resource"]


def register(browser: Browser) -> Reply:
    """Registers the test's MCP client. The caller keeps its id before checking the reply, so
    the client is deleted even when a later check fails."""
    discovery = browser.get("/.well-known/openid-configuration").json()
    endpoint = discovery.get("registration_endpoint")
    check(
        endpoint == f"{discovery['issuer']}{OAUTH}/register",
        "discovery advertises dynamic client registration (OAUTH_DCR_ENABLED, see docs/pyloros.md)",
        endpoint,
    )
    return browser.post_json(endpoint, {
        "client_name": "rustdrive-mcp-contract",
        "redirect_uris": [REDIRECT_URI],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "scope": " ".join(["openid", "offline_access", *PRODUCT]),
    })


def check_registration(reply: Reply) -> None:
    check(reply.status == 201, "an MCP client registers itself", (reply.status, reply.body))
    client = reply.json()
    check(client.get("token_endpoint_auth_method") == "none", "the registered client is public (PKCE, no secret)", client)
    offered = set(client.get("scope", "").split())
    check(set(PRODUCT) <= offered, "the registered client may ask for the four product scopes", client.get("scope"))


def sign_in(browser: Browser, email: str, password: str) -> None:
    reply = browser.post_json("/api/v1/auth/login", {"email": email, "password": password})
    check(reply.status == 200, f"{email} signs in", (reply.status, reply.body[:200]))


def authorize_query(client_id: str, resource: str, challenge: str | None, state: str) -> str:
    params = {
        "response_type": "code",
        "client_id": client_id,
        "redirect_uri": REDIRECT_URI,
        "scope": " ".join(["openid", "offline_access", *PRODUCT]),
        "state": state,
        "resource": resource,
    }
    if challenge:
        params |= {"code_challenge": challenge, "code_challenge_method": "S256"}
    return f"{OAUTH}/authorize?{urllib.parse.urlencode(params)}"


def check_pkce_refusal(reply: Reply) -> None:
    """Pyloros redirects with `error=invalid_request` and "PKCE required: code_challenge + ...";
    any other refusal (login, scope, resource) would not prove PKCE is enforced."""
    refusal = query_of(reply.location())
    check(
        reply.status in (302, 303)
        and refusal.get("error") == "invalid_request"
        and "code_challenge" in refusal.get("error_description", ""),
        "authorize without a PKCE challenge is refused for the missing challenge",
        (reply.status, reply.location()),
    )


def code_from(reply: Reply, state: str) -> str:
    check(reply.status in (302, 303), "authorize redirects to the client", (reply.status, reply.body[:300]))
    params = query_of(reply.location())
    check(reply.location().startswith(REDIRECT_URI), "the redirect goes to the registered loopback URI", reply.location())
    check(params.get("state") == state and "code" in params, "the redirect carries a code and the state", params)
    return params["code"]


def approve_consent(browser: Browser, page: Reply, resource: str, state: str) -> str:
    """Submits the consent page's form with `approve`; returns the code it leads to."""
    check(page.status == 200 and resource in page.body, "a new client gets the consent page naming /mcp", (page.status, page.body[:300]))
    ticket = TICKET.search(page.body)
    check(ticket is not None, "the consent page holds a signed ticket")
    decision = browser.post_form(f"{OAUTH}/authorize/consent", {"ticket": ticket.group(1), "decision": "approve"})
    check(decision.status == 303, "approving the consent returns to authorize", (decision.status, decision.body[:300]))
    return code_from(browser.get(decision.location()), state)


def exchange(browser: Browser, fields: dict) -> Reply:
    return browser.post_form(f"{OAUTH}/token", fields)


def code_fields(client_id: str, code: str, verifier: str, resource: str) -> dict:
    return {
        "grant_type": "authorization_code",
        "code": code,
        "redirect_uri": REDIRECT_URI,
        "client_id": client_id,
        "code_verifier": verifier,
        "resource": resource,
    }


def check_token(claims: dict, client_id: str, label: str) -> None:
    check(audiences(claims) == [MCP_AUDIENCE], f"{label} has aud {MCP_AUDIENCE}", claims.get("aud"))
    check(claims.get("client_id") == client_id, f"{label} names the registered client", claims.get("client_id"))
    scopes = set(str(claims.get("scope", "")).split())
    check(set(PRODUCT) <= scopes, f"{label} carries the four product scopes", claims.get("scope"))


def check_org_claims(claims: dict, org_id: str, label: str) -> None:
    """What `select_org` reads before any role: the primary `org` (no `X-Rustdrive-Tenant`)
    and the `orgs` memberships (with it)."""
    primary = (claims.get("org") or {}).get("id")
    check(primary == org_id, f"{label} names the dev organization as its primary org", claims.get("org"))
    members = [o.get("id") for o in claims.get("orgs") or []]
    check(org_id in members, f"{label} lists the dev organization in orgs", claims.get("orgs"))


def check_role_claims(claims: dict, org_id: str, role: str, label: str) -> None:
    check_org_claims(claims, org_id, label)
    org_roles = claims.get("org_roles")
    check(isinstance(org_roles, dict), f"{label} carries org_roles", org_roles)
    check(role in (org_roles.get(org_id) or []), f"{label} holds {role} in the dev organization", org_roles)
    print(f"  INFO {label}: org_permissions = {json.dumps(claims.get('org_permissions'))}")


@dataclass
class Account:
    email: str
    password: str
    org_id: str
    role: str  # as tokens carry it: "<rustdrive-service id>:<role>"


def token_flow(base_url: str, client_id: str, resource: str, account: Account) -> None:
    browser = Browser(base_url)
    sign_in(browser, account.email, account.password)

    check_pkce_refusal(browser.get(authorize_query(client_id, resource, None, "s0")))

    verifier, challenge = pkce_pair()
    code = approve_consent(browser, browser.get(authorize_query(client_id, resource, challenge, "s1")), resource, "s1")
    reply = exchange(browser, code_fields(client_id, code, verifier, resource))
    check(reply.status == 200, "the code and its PKCE verifier buy a token", (reply.status, reply.body[:300]))
    tokens = reply.json()
    claims = decode_claims(tokens["access_token"])
    check_token(claims, client_id, "the access token")
    check_role_claims(claims, account.org_id, account.role, "the access token")

    check("refresh_token" in tokens, "offline_access yields a refresh token", sorted(tokens))
    refreshed = exchange(browser, {"grant_type": "refresh_token", "refresh_token": tokens["refresh_token"], "client_id": client_id})
    check(refreshed.status == 200, "the refresh token buys a new token", (refreshed.status, refreshed.body[:300]))
    claims = decode_claims(refreshed.json()["access_token"])
    check_token(claims, client_id, "the refreshed token")
    check_role_claims(claims, account.org_id, account.role, "the refreshed token")

    replay = exchange(browser, code_fields(client_id, code, verifier, resource))
    check(replay.status == 400 and replay.json().get("error") == "invalid_grant", "a used code is refused", replay.body[:200])
    rotated = refreshed.json().get("refresh_token")
    revoked = exchange(browser, {"grant_type": "refresh_token", "refresh_token": rotated, "client_id": client_id})
    check(revoked.status == 400, "replaying the code ends the session it started", (revoked.status, revoked.body[:200]))

    _, other_challenge = pkce_pair()
    second = code_from(browser.get(authorize_query(client_id, resource, other_challenge, "s2")), "s2")
    wrong = exchange(browser, code_fields(client_id, second, verifier, resource))
    check(wrong.status == 400 and wrong.json().get("error") == "invalid_grant", "a wrong PKCE verifier is refused", wrong.body[:200])


# --- entry point ----------------------------------------------------------------------------


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    parser.add_argument("--pyloros-url", help=f"default: the env file, then {DEFAULT_PYLOROS_URL}")
    parser.add_argument("--user", choices=["admin", "member", "guest"], default="member", help="seeded user who signs in")
    parser.add_argument("--keep", action="store_true", help="leave the registered client in place")
    return parser.parse_args(argv)


def account(env: dict[str, str], user: str) -> Account:
    prefix = f"RUSTDRIVE_DEV_{user.upper()}"
    keys = [f"{prefix}_EMAIL", f"{prefix}_PASSWORD", "RUSTDRIVE_DEV_ORG_ID", "RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID"]
    missing = [k for k in keys if k not in env]
    if missing:
        raise SystemExit(f"error: the env file lacks {', '.join(missing)}: run deploy/pyloros/seed-dev.sh first")
    role = f"{env['RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID']}:{user}"
    return Account(env[f"{prefix}_EMAIL"], env[f"{prefix}_PASSWORD"], env["RUSTDRIVE_DEV_ORG_ID"], role)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    env = read_env(args.env_file)
    url = (args.pyloros_url or env.get(ENV_PYLOROS_URL) or DEFAULT_PYLOROS_URL).rstrip("/")
    user = account(env, args.user)
    print(f"/mcp contract test against {url} as {user.email}")
    with Cyberauth(url) as cli:
        admin_session(cli, env.get(ENV_ADMIN_EMAIL, ""), env.get(ENV_ADMIN_PASSWORD))
        resource = mcp_resource(cli)
        reply = register(Browser(url))
        client_id = reply.json().get("client_id") if reply.status == 201 else None
        try:
            check_registration(reply)
            token_flow(url, client_id, resource, user)
        finally:
            if client_id and not args.keep:
                delete_client(cli, client_id)
    print("mcp resource contract: all checks passed")
    return 0


def delete_client(cli: Cyberauth, client_id: str) -> None:
    """A failed delete fails the run, so no dynamic client is left behind unnoticed."""
    try:
        cli.run("clients", "delete", client_id, "--yes", parse=False)
    except CliError as err:
        raise SystemExit(f"error: could not delete the dynamic client {client_id}: {err}") from err


if __name__ == "__main__":
    sys.exit(main())
