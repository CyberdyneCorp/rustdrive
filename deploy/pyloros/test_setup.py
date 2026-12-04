"""End-to-end test of the Pyloros scripts against a throwaway Pyloros from deploy/compose.yaml.

Starts its own compose project (Postgres + Pyloros only, separate ports and volumes), then:
- seed-dev.sh on an empty tenant creates everything (scopes, resources, clients, roles, users);
- the web client has callback and post-logout redirect URIs for both web origins;
- setup.sh run again reports "no changes" and keeps the service secret and the env file;
- setup.sh as a non-admin stops before any change and names the missing permission;
- setup.sh as the admin repairs drift (a deactivated scope);
- Pyloros answers a CORS preflight to its token endpoint for both web origins, and no other;
- the default CORS origin of the web app follows RUSTDRIVE_WEB_HOST_PORT;
- login.sh returns, for each seeded user, a token with aud rustdrive-api and the right role.
The project is removed with its volumes at the end (unless --keep).

Usage: python3 deploy/pyloros/test_setup.py [--keep]
Needs Docker, the cyberauth CLI (on PATH or $CYBERAUTH) and the Pyloros image.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from login import decode_claims  # noqa: E402
from pyloros_cli import Cyberauth, read_env  # noqa: E402

PROJECT = os.environ.get("TEST_COMPOSE_PROJECT", "rd-pyloros-test")
PG_PORT = os.environ.get("TEST_PG_PORT", "35433")
PYLOROS_PORT = os.environ.get("TEST_PYLOROS_PORT", "38001")
PYLOROS_URL = f"http://127.0.0.1:{PYLOROS_PORT}"
ADMIN = "admin@rustdrive.example.com"
COMPOSE_ENV = {
    **os.environ,
    "RUSTDRIVE_PG_PORT": PG_PORT,
    "RUSTDRIVE_PYLOROS_PORT": PYLOROS_PORT,
    "RUSTDRIVE_PYLOROS_ADMINS": ADMIN,
}


def compose(*args: str) -> None:
    files = ["-f", str(HERE.parent / "compose.yaml"), "-f", str(HERE / "compose.test.yaml")]
    cmd = ["docker", "compose", "-p", PROJECT, *files, *args]
    subprocess.run(cmd, env=COMPOSE_ENV, check=True, capture_output=True)


def script(name: str, *args: str, env: dict | None = None) -> subprocess.CompletedProcess:
    proc = subprocess.run(
        [str(HERE / name), *args], env={**os.environ, **(env or {})}, capture_output=True, text=True
    )
    print(f"$ {name} {' '.join(args)}  -> exit {proc.returncode}")
    return proc


def check(condition: bool, message: str, proc: subprocess.CompletedProcess | None = None) -> None:
    if not condition:
        detail = f"\n--- stdout\n{proc.stdout}\n--- stderr\n{proc.stderr}" if proc else ""
        raise AssertionError(message + detail)
    print(f"  PASS {message}")


def preflight_allow_origin(origin: str) -> str | None:
    """The allow-origin header of a CORS preflight to the token endpoint, sent from `origin`."""
    request = urllib.request.Request(
        f"{PYLOROS_URL}/api/v1/auth/oauth2/token",
        method="OPTIONS",
        headers={"Origin": origin, "Access-Control-Request-Method": "POST"},
    )
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.headers.get("access-control-allow-origin")
    except urllib.error.HTTPError as err:
        return err.headers.get("access-control-allow-origin")


def test_cors() -> None:
    for origin in ("http://127.0.0.1:5173", "http://127.0.0.1:28080"):
        check(preflight_allow_origin(origin) == origin, f"token endpoint allows CORS from {origin}")
    check(preflight_allow_origin("http://127.0.0.1:9999") is None, "token endpoint refuses CORS from any other origin")


def test_cors_follows_web_port() -> None:
    """The default CORS list allows the web app on whatever host port it is published."""
    cmd = ["docker", "compose", "-f", str(HERE.parent / "compose.yaml"), "config", "--format", "json", "pyloros"]
    env = {**COMPOSE_ENV, "RUSTDRIVE_WEB_HOST_PORT": "28081"}
    env.pop("RUSTDRIVE_PYLOROS_CORS_ORIGINS", None)
    rendered = json.loads(subprocess.run(cmd, env=env, check=True, capture_output=True, text=True).stdout)
    origins = rendered["services"]["pyloros"]["environment"]["CORS_ALLOWED_ORIGINS"]
    check(origins == "http://127.0.0.1:5173,http://127.0.0.1:28081", "default CORS origins follow RUSTDRIVE_WEB_HOST_PORT")


def test(env_file: Path) -> None:
    file_arg = ["--env-file", str(env_file), "--pyloros-url", PYLOROS_URL]

    first = script("seed-dev.sh", *file_arg)
    check(first.returncode == 0, "first seed-dev run succeeds", first)
    check("setup: 16 change(s)" in first.stdout, "first setup run creates 7 scopes, 2 resources, 3 clients, 3 roles, env file", first)
    env = read_env(env_file)
    secret = env.get("RUSTDRIVE_PYLOROS_SERVICE_CLIENT_SECRET", "")
    check(len(secret) >= 32, "env file holds the service client secret")
    check(env.get("RUSTDRIVE_IDENTITY__ISSUER") == PYLOROS_URL, "env file holds the issuer")
    check(oct(env_file.stat().st_mode & 0o777) == "0o600", "env file is mode 0600")

    with Cyberauth(PYLOROS_URL) as cli:
        cli.login(env["RUSTDRIVE_DEV_ADMIN_EMAIL"], env["RUSTDRIVE_DEV_ADMIN_PASSWORD"])
        resources = {r["resource"] for r in cli.run("resources", "list")["resources"]}
        check(resources == {"https://rustdrive.localhost/api", "https://rustdrive.localhost/mcp"}, "protected resources /api and /mcp exist")
        scopes = {s["name"] for s in cli.run("scopes", "list")["scopes"] if s["active"]}
        check({"rustdrive:read", "rustdrive:write", "rustdrive:share", "rustdrive:admin"} <= scopes, "rustdrive scopes exist")
        clients = {c["name"]: c for c in cli.run("clients", "list", "--all")["clients"]}
        check(clients["rustdrive-web"]["client_type"] == "public" and "authorization_code" in clients["rustdrive-web"]["grant_types"], "web client is public with authorization_code")
        web = clients["rustdrive-web"]
        origins = ["http://127.0.0.1:5173", "http://127.0.0.1:28080"]
        check(sorted(web["redirect_uris"]) == sorted(f"{o}/auth/callback" for o in origins), "web client accepts the dev server and compose web callbacks")
        check(sorted(web["post_logout_redirect_uris"]) == sorted(f"{o}/signed-out" for o in origins), "web client accepts the signed-out page of both origins after logout")
        check(clients["rustdrive-cli"]["client_type"] == "public" and "urn:ietf:params:oauth:grant-type:device_code" in clients["rustdrive-cli"]["grant_types"], "cli client is public with the device grant")
        service = clients["rustdrive-service"]
        check(service["client_type"] == "confidential" and {"rebac:manage", "rebac:check", "rebac:read", "roles:read"} <= set(service["allowed_scopes"]), "service client is confidential with rebac and roles:read scopes")
        roles = {r["role_key"] for r in cli.run("clients", "roles", "list", service["client_id"])["roles"]}
        check(roles == {"admin", "member", "guest"}, "role catalog admin, member, guest exists")

    before = env_file.read_text()
    second = script("setup.sh", *file_arg)
    check(second.returncode == 0 and second.stdout.strip().endswith("setup: no changes"), "second setup run reports no changes", second)
    check(env_file.read_text() == before, "second run keeps the env file and the service secret byte for byte")

    again = script("seed-dev.sh", *file_arg)
    check(again.returncode == 0 and again.stdout.strip().endswith("seed: no changes"), "second seed-dev run reports no changes", again)

    # Insufficient rights: deactivate a scope as admin, then run setup as the member.
    with Cyberauth(PYLOROS_URL) as cli:
        cli.login(env["RUSTDRIVE_DEV_ADMIN_EMAIL"], env["RUSTDRIVE_DEV_ADMIN_PASSWORD"])
        cli.run("scopes", "update", "rustdrive:admin", "--active", "false")
    with tempfile.NamedTemporaryFile("w", suffix=".pw") as pw:
        pw.write(env["RUSTDRIVE_DEV_MEMBER_PASSWORD"])
        pw.flush()
        denied = script("setup.sh", *file_arg, env={"PYLOROS_ADMIN_EMAIL": env["RUSTDRIVE_DEV_MEMBER_EMAIL"], "PYLOROS_ADMIN_PASSWORD_FILE": pw.name})
    check(denied.returncode == 1 and "not a Pyloros administrator" in denied.stderr, "non-admin run fails and names the missing permission", denied)
    check("changed:" not in denied.stdout, "non-admin run changes nothing", denied)
    repair = script("setup.sh", *file_arg)
    check(repair.returncode == 0 and "scope rustdrive:admin updated" in repair.stdout and "setup: 1 change(s)" in repair.stdout, "admin run repairs the deactivated scope (so the non-admin run had left it alone)", repair)

    service_id = env["RUSTDRIVE_PYLOROS_SERVICE_CLIENT_ID"]
    for role in ("admin", "member", "guest"):
        token = script("login.sh", role, "--env-file", str(env_file))
        check(token.returncode == 0, f"login helper returns a token for {role}", token)
        claims = decode_claims(token.stdout.strip())
        org = env["RUSTDRIVE_DEV_ORG_ID"]
        check(claims["aud"] == "rustdrive-api", f"{role} token audience is rustdrive-api")
        check(claims["org"]["id"] == org and [o["id"] for o in claims["orgs"]] == [org], f"{role} token org/orgs is the dev tenant")
        check(claims["org_roles"] == {org: [f"{service_id}:{role}"]}, f"{role} token org_roles is [{service_id}:{role}]")


def main() -> int:
    keep = "--keep" in sys.argv[1:]
    test_cors_follows_web_port()
    compose("down", "-v")
    print(f"starting compose project {PROJECT} (Pyloros on {PYLOROS_URL})")
    compose("up", "-d", "--wait", "pyloros")
    try:
        with tempfile.TemporaryDirectory(prefix="rustdrive-pyloros-test-") as tmp:
            test(Path(tmp) / ".env.local")
        test_cors()
        print("ALL PASSED")
        return 0
    finally:
        if not keep:
            compose("down", "-v")


if __name__ == "__main__":
    sys.exit(main())
