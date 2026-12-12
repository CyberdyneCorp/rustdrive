"""Prints an access token for a seeded dev user, without a browser.

Pyloros has no password grant. The helper does what a browser would: a first-party password
sign-in (POST /api/v1/auth/login) for a session cookie, then the authorization-code flow with
PKCE for the trusted rustdrive-web client, which skips the consent screen. The redirect is
read from the Location header; nothing listens on the redirect URI.

Usage: deploy/pyloros/login.sh member            # prints the access token
       deploy/pyloros/login.sh guest --claims    # prints the decoded token claims as JSON
       deploy/pyloros/login.sh admin --admin-scope   # also asks for rustdrive:admin
       deploy/pyloros/login.sh member --mcp-resource https://rustdrive.localhost/mcp --read-only
                                         # a token for the MCP server (docs/mcp.md), rustdrive:read only
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.cookiejar
import json
import os
import secrets
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

from pyloros_cli import DEFAULT_ENV_FILE, ENV_PYLOROS_URL, SetupError, fail, read_env

SCOPE = "openid profile email roles offline_access rustdrive:read rustdrive:write rustdrive:share"
ADMIN_SCOPE = "rustdrive:admin"
# The /mcp resource takes the product scopes only (no `roles`, `profile` or `email`).
MCP_SCOPE = "openid offline_access rustdrive:read rustdrive:write rustdrive:share"
READ_ONLY_SCOPE = "openid rustdrive:read"


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def _post(opener, url: str, body: bytes, content_type: str) -> dict:
    request = urllib.request.Request(url, data=body, headers={"content-type": content_type})
    try:
        with opener.open(request, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as err:
        if err.code == 429:
            raise SetupError("Pyloros refused the sign-in: too many logins from this address (10 per minute by default); retry in a minute") from None
        raise SetupError(f"POST {url} -> {err.code}: {err.read().decode(errors='replace')[:300]}") from None


def get_token(
    base_url: str, client_id: str, redirect_uri: str, email: str, password: str, scope: str = SCOPE, resource: str | None = None
) -> dict:
    """`resource` (RFC 8707) asks for a token for that protected resource, such as the /mcp one
    (audience rustdrive-mcp); without it the token is for the client's own audience."""
    opener = sign_in(base_url, email, password)
    return authorize(opener, base_url, client_id, redirect_uri, scope, resource)


def sign_in(base_url: str, email: str, password: str) -> urllib.request.OpenerDirector:
    """A first-party password sign-in; the returned opener holds the session cookie, so one
    sign-in can buy several tokens (Pyloros limits sign-ins per address)."""
    opener = urllib.request.build_opener(
        urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()), _NoRedirect
    )
    _post(opener, f"{base_url}/api/v1/auth/login", json.dumps({"email": email, "password": password}).encode(), "application/json")
    return opener


def authorize(
    opener: urllib.request.OpenerDirector, base_url: str, client_id: str, redirect_uri: str, scope: str, resource: str | None = None
) -> dict:
    """The authorization-code flow with PKCE for a trusted client, in the session of `opener`."""
    verifier = secrets.token_urlsafe(48)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    state = secrets.token_urlsafe(16)
    query = urllib.parse.urlencode({
        "response_type": "code",
        "client_id": client_id,
        "redirect_uri": redirect_uri,
        "scope": scope,
        "state": state,
        "nonce": secrets.token_urlsafe(16),
        "code_challenge": challenge,
        "code_challenge_method": "S256",
        **({"resource": resource} if resource else {}),
    })
    try:
        opener.open(f"{base_url}/api/v1/auth/oauth2/authorize?{query}", timeout=30)
        raise SetupError("authorize did not redirect (is rustdrive-web a trusted client?)")
    except urllib.error.HTTPError as err:
        location = err.headers.get("location") or ""
    params = urllib.parse.parse_qs(urllib.parse.urlparse(location).query)
    if "code" not in params or params.get("state") != [state]:
        raise SetupError(f"authorize refused: {params.get('error_description') or params.get('error') or location}")

    form = urllib.parse.urlencode({
        "grant_type": "authorization_code",
        "code": params["code"][0],
        "redirect_uri": redirect_uri,
        "client_id": client_id,
        "code_verifier": verifier,
        **({"resource": resource} if resource else {}),
    }).encode()
    return _post(opener, f"{base_url}/api/v1/auth/oauth2/token", form, "application/x-www-form-urlencoded")


def decode_claims(jwt: str) -> dict:
    """Decodes the payload without verifying the signature (inspection only)."""
    payload = jwt.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="login.sh", description=__doc__.splitlines()[0])
    parser.add_argument("user", choices=["admin", "member", "guest"])
    parser.add_argument("--claims", action="store_true", help="print the decoded access-token claims instead")
    parser.add_argument("--admin-scope", action="store_true", help=f"also ask for {ADMIN_SCOPE} (admin endpoints need it)")
    parser.add_argument("--mcp-resource", metavar="URL", help="ask for a token for this /mcp protected resource (audience rustdrive-mcp)")
    parser.add_argument("--read-only", action="store_true", help=f"with --mcp-resource: ask for {READ_ONLY_SCOPE!r} only")
    parser.add_argument("--env-file", type=Path, default=Path(os.environ.get("RUSTDRIVE_ENV_FILE", DEFAULT_ENV_FILE)))
    args = parser.parse_args(argv)
    # A read-only token is for /mcp only: the REST API needs the role claims a read-only token
    # lacks, and the admin scope would be dropped silently.
    if args.read_only and not args.mcp_resource:
        parser.error("--read-only needs --mcp-resource")
    if args.read_only and args.admin_scope:
        parser.error("--read-only and --admin-scope exclude each other")
    return args


def scope_for(args: argparse.Namespace) -> str:
    """The scope to request: the product scopes, plus the admin scope with --admin-scope; for
    --mcp-resource the scopes the /mcp resource takes; only rustdrive:read with --read-only."""
    if args.read_only:
        return READ_ONLY_SCOPE
    if args.mcp_resource:
        return f"{MCP_SCOPE} {ADMIN_SCOPE}" if args.admin_scope else MCP_SCOPE
    return f"{SCOPE} {ADMIN_SCOPE}" if args.admin_scope else SCOPE


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    env = read_env(args.env_file)
    prefix = f"RUSTDRIVE_DEV_{args.user.upper()}"
    try:
        missing = [k for k in (f"{prefix}_EMAIL", f"{prefix}_PASSWORD", ENV_PYLOROS_URL, "RUSTDRIVE_PYLOROS_WEB_CLIENT_ID", "RUSTDRIVE_PYLOROS_WEB_REDIRECT_URI") if k not in env]
        if missing:
            raise SetupError(f"{args.env_file} lacks {', '.join(missing)}: run deploy/pyloros/seed-dev.sh first")
        token = get_token(
            env[ENV_PYLOROS_URL],
            env["RUSTDRIVE_PYLOROS_WEB_CLIENT_ID"],
            env["RUSTDRIVE_PYLOROS_WEB_REDIRECT_URI"],
            env[f"{prefix}_EMAIL"],
            env[f"{prefix}_PASSWORD"],
            scope_for(args),
            args.mcp_resource,
        )
    except SetupError as err:
        fail(str(err))
    access = token["access_token"]
    print(json.dumps(decode_claims(access), indent=2) if args.claims else access)
    return 0


if __name__ == "__main__":
    sys.exit(main())
