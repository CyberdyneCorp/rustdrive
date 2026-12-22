"""Checks of the ReBAC model file and the setup script's tables that need no Pyloros.

Run: python3 -m unittest discover -s tests/pyloros -p 'test_offline.py'
The live contract test is test_rebac_model.py (it needs a running Pyloros).
"""

from __future__ import annotations

import contextlib
import copy
import importlib
import io
import json
import socket
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True  # keep __pycache__ out of deploy/pyloros
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "deploy" / "pyloros"))

import login  # noqa: E402
import pyloros_cli  # noqa: E402
import rebac  # noqa: E402
import setup  # noqa: E402
from pyloros_cli import SetupError  # noqa: E402

PERMISSIONS = ["manage", "write", "comment", "read"]
BUILT_IN = {"user", "organization"}


def declares(model: dict, kind: str, permission: str) -> bool:
    if kind == "organization":
        return permission == "member"
    return permission in model["types"].get(kind, {}).get("permissions", {})


def valid_inheritance(model: dict, definition: dict, proof: dict) -> bool:
    targets = [t for t in definition["relations"].get(proof["via"], []) if t != "user"]
    return bool(targets) and all(declares(model, t, proof["permission"]) for t in targets)


def invalid_paths(model: dict) -> list[str]:
    """Inherited proofs whose destinations do not all declare the permission.

    The rule Pyloros' model validator applies (valid_proof in src/profile/rebac/model.rs at the
    pinned commit): a model breaking it is refused with 422 "Invalid permission path".
    """
    return [
        f"{kind}.{permission} via {proof['via']}"
        for kind, definition in model["types"].items()
        for permission, proofs in definition["permissions"].items()
        for proof in proofs
        if "via" in proof and not valid_inheritance(model, definition, proof)
    ]


class ModelFile(unittest.TestCase):
    def setUp(self) -> None:
        self.model = rebac.load_model()

    def test_has_the_four_object_types(self) -> None:
        self.assertEqual(set(self.model["types"]), {"group", "drive", "folder", "file"})

    def test_drive_folder_and_file_declare_all_four_permissions(self) -> None:
        for kind in ("drive", "folder", "file"):
            self.assertEqual(sorted(self.model["types"][kind]["permissions"]), sorted(PERMISSIONS), kind)

    def test_folder_and_file_share_relations_and_permissions(self) -> None:
        self.assertEqual(self.model["types"]["folder"], self.model["types"]["file"])
        self.assertEqual(sorted(self.model["types"]["file"]["relations"]["parent"]), ["drive", "folder"])

    def test_drive_members_and_groups_and_orgs_only_read(self) -> None:
        drive = self.model["types"]["drive"]["permissions"]
        for permission in ("manage", "write", "comment"):
            self.assertEqual(drive[permission], [{"relation": "organizer"}], permission)

    def test_every_relation_destination_is_declared(self) -> None:
        for kind, definition in self.model["types"].items():
            for relation, targets in definition["relations"].items():
                unknown = [t for t in targets if t not in BUILT_IN and t not in self.model["types"]]
                self.assertEqual(unknown, [], f"{kind}.{relation}")

    def test_every_inherited_path_is_valid(self) -> None:
        self.assertEqual(invalid_paths(self.model), [])

    def test_a_drive_without_write_has_an_invalid_path(self) -> None:
        variant = copy.deepcopy(self.model)
        del variant["types"]["drive"]["permissions"]["write"]
        self.assertIn("folder.write via parent", invalid_paths(variant))


class Digest(unittest.TestCase):
    def setUp(self) -> None:
        self.model = rebac.load_model()

    def test_relation_target_order_and_duplicates_do_not_matter(self) -> None:
        variant = copy.deepcopy(self.model)
        variant["types"]["file"]["relations"]["parent"] = ["folder", "drive", "folder"]
        self.assertEqual(rebac.digest(variant), rebac.digest(self.model))

    def test_key_order_does_not_matter(self) -> None:
        reordered = {"types": dict(reversed(list(self.model["types"].items())))}
        self.assertEqual(rebac.digest(reordered), rebac.digest(self.model))

    def test_proof_order_matters(self) -> None:
        variant = copy.deepcopy(self.model)
        variant["types"]["drive"]["permissions"]["read"].reverse()
        self.assertNotEqual(rebac.digest(variant), rebac.digest(self.model))

    def test_a_new_relation_changes_the_digest(self) -> None:
        variant = copy.deepcopy(self.model)
        variant["types"]["drive"]["relations"]["auditor"] = ["user"]
        self.assertNotEqual(rebac.digest(variant), rebac.digest(self.model))


class FakeRoles:
    """The `clients roles` and `clients role-permissions` commands over a dictionary."""

    def __init__(self, grants: dict[str, list[str]]) -> None:
        self.grants = grants

    def run(self, _clients: str, group: str, action: str, _client: str, *args: str) -> dict:
        if group == "roles":
            return {"roles": [{"role_key": role} for role in self.grants]}
        role = args[0]
        if action == "set":
            self.grants[role] = args[2].split(",") if args[1] == "--permission" else []
        return {"permissions": [{"key": key} for key in self.grants[role]]}


class RoleCatalog(unittest.TestCase):
    def test_admin_holds_every_product_permission(self) -> None:
        self.assertEqual(setup.ROLE_PERMISSIONS["admin"], sorted(setup.PRODUCT_PERMISSIONS))

    def test_member_creates_shared_drives_and_guest_holds_nothing(self) -> None:
        self.assertEqual(setup.ROLE_PERMISSIONS["member"], ["drive.create_shared"])
        self.assertEqual(setup.ROLE_PERMISSIONS["guest"], [])

    def test_the_catalog_has_the_phase_3_permissions(self) -> None:
        self.assertEqual(
            sorted(setup.PRODUCT_PERMISSIONS),
            [
                "drive.admin.ai",
                "drive.admin.audit",
                "drive.admin.groups",
                "drive.admin.jobs",
                "drive.admin.keys",
                "drive.admin.legal_hold",
                "drive.admin.metadata_schemas",
                "drive.admin.quotas",
                "drive.admin.retention",
                "drive.create_shared",
            ],
        )

    def test_setup_gives_admin_the_legal_hold_permission_by_default(self) -> None:
        cli = FakeRoles({"admin": [], "member": [], "guest": [], "operator": []})
        setup.ensure_role_permissions(cli, setup.Report(), "svc")
        self.assertEqual(cli.grants["admin"], sorted(setup.PRODUCT_PERMISSIONS))
        second = setup.Report()
        setup.ensure_role_permissions(cli, second, "svc")
        self.assertEqual(second.changes, [])

    def test_setup_keeps_a_legal_hold_permission_moved_to_another_role(self) -> None:
        hold = setup.MOVABLE_PERMISSION
        admin = [key for key in sorted(setup.PRODUCT_PERMISSIONS) if key != hold]
        cli = FakeRoles({"admin": admin[:-1], "member": [], "guest": [], "operator": [], "legal": [hold]})
        setup.ensure_role_permissions(cli, setup.Report(), "svc")
        self.assertEqual(cli.grants["admin"], admin)  # repaired, without the moved permission
        self.assertEqual(cli.grants["legal"], [hold])

    def test_setup_never_recreates_the_legal_hold_permission(self) -> None:
        cli = mock.Mock()
        listed = [{"key": k, "description": d} for k, d in setup.PERMISSION_CATALOG.items()]
        for item in listed:
            if item["key"] == setup.MOVABLE_PERMISSION:
                item["description"] = "an older text"
        cli.run.return_value = {"permissions": listed}
        report = setup.Report()
        setup.ensure_permissions(cli, report, "svc")
        self.assertEqual(report.changes, [])
        self.assertEqual(cli.run.call_count, 1)  # the listing only

    def test_roles_grant_only_catalog_permissions_in_sorted_order(self) -> None:
        self.assertEqual(set(setup.ROLE_PERMISSIONS), set(setup.ROLES))
        for role, granted in setup.ROLE_PERMISSIONS.items():
            self.assertTrue(set(granted) <= set(setup.PERMISSION_CATALOG), role)
            self.assertEqual(granted, sorted(granted), role)  # compared with Pyloros' sorted listing

    def test_only_the_operator_role_grants_the_install_permission(self) -> None:
        self.assertEqual(sorted(setup.INSTALL_PERMISSIONS), ["drive.operator.read"])
        self.assertEqual(setup.ROLE_PERMISSIONS["operator"], ["drive.operator.read"])
        for role, granted in setup.ROLE_PERMISSIONS.items():
            if role != "operator":
                self.assertFalse(set(granted) & set(setup.INSTALL_PERMISSIONS), role)

    def test_listing_keys_accepts_objects_and_strings(self) -> None:
        self.assertEqual(setup.keys([{"key": "b"}, "a"]), ["a", "b"])


class FakeCli:
    """Records cyberauth calls; `permissions list` answers with the given catalog."""

    def __init__(self, catalog: dict[str, str]):
        self.catalog = [{"key": key, "description": text} for key, text in catalog.items()]
        self.calls: list[tuple[str, ...]] = []

    def run(self, *args: str, **_: object) -> object:
        if args[:3] == ("clients", "permissions", "list"):
            return {"permissions": self.catalog}
        self.calls.append(args[2:5])
        return {}


class PermissionCatalog(unittest.TestCase):
    """setup.sh makes the client's permission catalog equal PERMISSION_CATALOG."""

    def ensure(self, catalog: dict[str, str]) -> tuple[FakeCli, setup.Report]:
        cli, report = FakeCli(catalog), setup.Report()
        with contextlib.redirect_stdout(io.StringIO()):  # the report's progress lines
            setup.ensure_permissions(cli, report, "svc")
        return cli, report

    def test_an_exact_catalog_changes_nothing(self) -> None:
        cli, report = self.ensure(setup.PERMISSION_CATALOG)
        self.assertEqual(cli.calls, [])
        self.assertEqual(report.changes, [])

    def test_missing_keys_are_created(self) -> None:
        cli, _ = self.ensure({})
        self.assertEqual(cli.calls, [("create", "svc", key) for key in setup.PERMISSION_CATALOG])

    def test_unknown_keys_are_deleted(self) -> None:
        cli, report = self.ensure({**setup.PERMISSION_CATALOG, "drive.retired": "Gone"})
        self.assertEqual(cli.calls, [("delete", "svc", "drive.retired")])
        self.assertEqual(len(report.changes), 1)

    def test_a_changed_description_is_recreated(self) -> None:
        cli, _ = self.ensure({**setup.PERMISSION_CATALOG, "drive.admin.keys": "Old text"})
        self.assertEqual(cli.calls, [("delete", "svc", "drive.admin.keys"), ("create", "svc", "drive.admin.keys")])


class FakeProducts:
    """Records cyberauth calls; `products list` answers with the given products."""

    def __init__(self, products: list[dict]):
        self.products = products
        self.calls: list[tuple[str, ...]] = []

    def run(self, *args: str, **_: object) -> object:
        if args[:2] == ("products", "list"):
            return {"products": self.products}
        self.calls.append(args)
        return {}


class Product(unittest.TestCase):
    """setup.sh registers the `rustdrive` product that organization entitlements name."""

    def ensure(self, products: list[dict]) -> tuple[FakeProducts, setup.Report]:
        cli, report = FakeProducts(products), setup.Report()
        with contextlib.redirect_stdout(io.StringIO()):
            setup.ensure_product(cli, report)
        return cli, report

    def test_the_product_key_matches_the_quota_default(self) -> None:
        self.assertEqual(setup.PRODUCT["key"], "rustdrive")

    def test_a_missing_product_is_created(self) -> None:
        cli, report = self.ensure([{"key": "other", "active": True}])
        self.assertEqual(len(cli.calls), 1)
        self.assertEqual(cli.calls[0][:4], ("products", "create", "--key", "rustdrive"))
        self.assertEqual(report.changes, ["product rustdrive created"])

    def test_a_registered_product_changes_nothing(self) -> None:
        cli, report = self.ensure([{**setup.PRODUCT, "active": True}])
        self.assertEqual(cli.calls, [])
        self.assertEqual(report.changes, [])

    def test_a_deactivated_product_is_reactivated(self) -> None:
        cli, report = self.ensure([{**setup.PRODUCT, "active": False}])
        self.assertEqual(cli.calls[0][:3], ("products", "update", "rustdrive"))
        self.assertEqual(cli.calls[0][-2:], ("--active", "true"))
        self.assertEqual(report.changes, ["product rustdrive updated"])


class TokenEndpoint(BaseHTTPRequestHandler):
    body = b"{}"

    def do_POST(self) -> None:  # noqa: N802 (http.server's naming)
        self.rfile.read(int(self.headers["content-length"]))
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(self.body)))
        self.end_headers()
        self.wfile.write(self.body)

    def log_message(self, *_: object) -> None:
        pass


class ServiceToken(unittest.TestCase):
    """Token failures surface as SetupError (one `error:` line from setup.sh), never a traceback."""

    def token_from(self, body: bytes) -> str:
        handler = type("Handler", (TokenEndpoint,), {"body": body})
        server = HTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.handle_request, daemon=True).start()
        try:
            return rebac.service_token(f"http://127.0.0.1:{server.server_port}", "svc", "secret", "rebac:read")
        finally:
            server.server_close()

    def test_a_token_is_returned(self) -> None:
        self.assertEqual(self.token_from(b'{"access_token":"t"}'), "t")

    def test_a_response_without_access_token_is_a_setup_error(self) -> None:
        with self.assertRaisesRegex(SetupError, "no access_token"):
            self.token_from(b'{"token_type":"Bearer"}')

    def test_a_non_json_response_is_a_setup_error(self) -> None:
        with self.assertRaisesRegex(SetupError, "no access_token"):
            self.token_from(b"<html>proxy error</html>")

    def test_an_unreachable_pyloros_is_a_setup_error(self) -> None:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]  # released again before the request: nothing listens
        with self.assertRaisesRegex(SetupError, f"127.0.0.1:{port}"):
            rebac.service_token(f"http://127.0.0.1:{port}", "svc", "secret", "rebac:read")


class ConsentBundle(unittest.TestCase):
    """deploy/pyloros/consent-ui.json, the page MCP clients' users approve (docs/pyloros.md)."""

    DEPLOY = Path(__file__).resolve().parents[2] / "deploy"

    def setUp(self) -> None:
        self.bundle = json.loads((self.DEPLOY / "pyloros" / "consent-ui.json").read_text())

    def test_has_exactly_a_template_and_descriptions(self) -> None:
        self.assertEqual(sorted(self.bundle), ["descriptions", "template"])

    def test_describes_every_product_scope(self) -> None:
        self.assertLessEqual(set(setup.PRODUCT_SCOPES), set(self.bundle["descriptions"]))

    def test_the_form_posts_the_ticket_and_a_decision(self) -> None:
        template = self.bundle["template"]
        for fragment in ('action="{{ action }}"', 'name="ticket" value="{{ ticket }}"', 'value="approve"', 'value="deny"'):
            self.assertIn(fragment, template)

    def test_compose_enables_registration_and_mounts_the_bundle(self) -> None:
        compose = (self.DEPLOY / "compose.yaml").read_text()
        for line in (
            'OAUTH_DCR_ENABLED: "true"',
            "PYLOROS_CONSENT_UI_PATH: /etc/pyloros/consent-ui.json",
            "- ./pyloros/consent-ui.json:/etc/pyloros/consent-ui.json:ro",
        ):
            self.assertIn(line, compose)


class McpContractChecks(unittest.TestCase):
    """The assertions of test_mcp_resource.py reject what Rustdrive could not use."""

    ROLE = "svc:member"

    def setUp(self) -> None:
        self.mcp = importlib.import_module("test_mcp_resource")

    def claims(self, **override: object) -> dict:
        base = {"org": {"id": "o1"}, "orgs": [{"id": "o1"}], "org_roles": {"o1": [self.ROLE]}}
        return {k: v for k, v in (base | override).items() if v is not None}

    def role_claims(self, claims: dict) -> None:
        with contextlib.redirect_stdout(io.StringIO()):
            self.mcp.check_role_claims(claims, "o1", self.ROLE, "token")

    def test_accepts_org_membership_and_role(self) -> None:
        self.role_claims(self.claims())

    def test_role_without_primary_org_fails(self) -> None:
        # select_org answers MissingOrg without X-Rustdrive-Tenant, whatever org_roles holds.
        with self.assertRaises(AssertionError):
            self.role_claims(self.claims(org=None))

    def test_role_without_membership_fails(self) -> None:
        # select_org answers Forbidden for X-Rustdrive-Tenant: o1 if o1 is not in orgs.
        with self.assertRaises(AssertionError):
            self.role_claims(self.claims(orgs=[{"id": "o2"}]))

    def test_role_in_another_org_fails(self) -> None:
        with self.assertRaises(AssertionError):
            self.role_claims(self.claims(org_roles={"o2": [self.ROLE]}))

    def pkce(self, location: str, status: int = 302) -> None:
        reply = self.mcp.Reply(status, {"location": location}, "")
        with contextlib.redirect_stdout(io.StringIO()):
            self.mcp.check_pkce_refusal(reply)

    def test_pkce_refusal_is_the_missing_challenge(self) -> None:
        self.pkce("http://x/cb?error=invalid_request&error_description=PKCE+required%3A+code_challenge")

    def test_other_refusals_do_not_prove_pkce(self) -> None:
        for location in (
            "http://x/cb?error=login_required",
            "http://x/cb?error=invalid_scope&error_description=code_challenge",
            "http://x/cb?error=invalid_request&error_description=resource+mismatch",
        ):
            with self.subTest(location=location), self.assertRaises(AssertionError):
                self.pkce(location)

    def test_error_page_does_not_prove_pkce(self) -> None:
        with self.assertRaises(AssertionError):
            self.pkce("", status=400)

    def test_failed_client_delete_fails_the_run(self) -> None:
        error = self.mcp.CliError(["clients", "delete"], 1, "boom")

        class Cli:
            def run(self, *args: str, **kwargs: object) -> None:
                raise error

        with self.assertRaises(SystemExit):
            self.mcp.delete_client(Cli(), "dcr_1")


class LiveTestArguments(unittest.TestCase):
    """`rebac_contract.py -- --nocapture` (docs/pyloros.md) reaches the test binary, not cargo."""

    def test_arguments_after_the_separator_go_to_the_test_binary(self) -> None:
        import rebac_contract

        args = rebac_contract.parse_args(["--", "--nocapture"])
        command = rebac_contract.cargo_command(args.package, args.test, args.test_args)
        self.assertEqual(command[-2:], ["--", "--nocapture"])

    def test_no_arguments_add_no_separator(self) -> None:
        import rebac_contract

        self.assertNotIn("--", rebac_contract.cargo_command("p", "t", []))


class LoginScope(unittest.TestCase):
    """login.sh --admin-scope adds the admin scope to the product scopes (the stack's schema flow needs it)."""

    def test_product_scopes_by_default(self):
        self.assertEqual(login.scope_for(login.parse_args(["member"])), login.SCOPE)

    def test_admin_scope_flag_adds_the_admin_scope(self):
        scope = login.scope_for(login.parse_args(["admin", "--admin-scope"]))
        self.assertEqual(scope.split(), [*login.SCOPE.split(), login.ADMIN_SCOPE])
        self.assertEqual(login.ADMIN_SCOPE, "rustdrive:admin")

    def test_read_only_asks_for_rustdrive_read_alone(self):
        args = login.parse_args(["member", "--mcp-resource", "https://rustdrive.localhost/mcp", "--read-only"])
        self.assertEqual(login.scope_for(args).split(), ["openid", "rustdrive:read"])
        self.assertEqual(args.mcp_resource, "https://rustdrive.localhost/mcp")
        self.assertIsNone(login.parse_args(["member"]).mcp_resource)

    def test_an_mcp_token_asks_for_the_product_scopes_only(self):
        scope = login.scope_for(login.parse_args(["member", "--mcp-resource", "https://rustdrive.localhost/mcp"]))
        self.assertEqual(scope.split(), ["openid", "offline_access", "rustdrive:read", "rustdrive:write", "rustdrive:share"])
        self.assertNotIn("roles", scope.split())

    def test_read_only_is_for_mcp_tokens_without_the_admin_scope(self):
        mcp = ["--mcp-resource", "https://rustdrive.localhost/mcp"]
        for argv in (["member", "--read-only"], ["member", *mcp, "--read-only", "--admin-scope"]):
            with self.subTest(argv=argv), self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                login.parse_args(argv)


class CliAdminScope(unittest.TestCase):
    """setup.sh --cli-admin-scope off keeps rustdrive:admin off rustdrive-cli (docs/pyloros.md,
    "Who can get rustdrive:admin"); the web client keeps it for the tenant admin screens."""

    def scopes(self, cli_admin_scope: bool) -> dict[str, list[str]]:
        clients = setup.desired_clients(["http://127.0.0.1:5173/auth/callback"], cli_admin_scope)
        return {kind: want["allowed_scopes"] for kind, want in clients.items()}

    def test_on_by_default(self) -> None:
        self.assertIn("rustdrive:admin", self.scopes(True)["cli"])
        self.assertEqual(setup.desired_clients([])["cli"]["allowed_scopes"], self.scopes(True)["cli"])

    def test_off_drops_only_the_admin_scope_from_the_cli(self) -> None:
        on, off = self.scopes(True), self.scopes(False)
        self.assertEqual(off["cli"], [s for s in on["cli"] if s != "rustdrive:admin"])
        self.assertEqual(off["web"], on["web"])
        self.assertIn("rustdrive:admin", off["web"])
        self.assertEqual(off["service"], on["service"])

    def test_the_flag_wins_then_the_env_file_then_on(self) -> None:
        stored = {setup.CLI_ADMIN_SCOPE_KEY: "off"}
        self.assertEqual(setup.cli_admin_scope_choice(None, {}), "on")
        self.assertEqual(setup.cli_admin_scope_choice(None, stored), "off")
        self.assertEqual(setup.cli_admin_scope_choice("on", stored), "on")
        with self.assertRaises(SetupError):
            setup.cli_admin_scope_choice(None, {setup.CLI_ADMIN_SCOPE_KEY: "maybe"})


class OperatorTableCallers(unittest.TestCase):
    """authz_matrix.py's operator callers match OperatorRole in authz_matrix.rs: only the
    operator holds the `operator` role in the operator organization."""

    def test_only_the_operator_holds_the_operator_role_in_ops(self) -> None:
        import authz_matrix

        holders = [
            name
            for name, memberships in authz_matrix.OPERATOR_CALLERS.items()
            if any(org == "ops" and "operator" in roles for org, roles in memberships)
        ]
        self.assertEqual(holders, ["operator"])
        self.assertIn("operator", dict(authz_matrix.OPERATOR_CALLERS["self-granted-admin"])["tenant"])

    def test_every_caller_has_a_row_in_the_rust_table(self) -> None:
        import authz_matrix

        table = (Path(__file__).resolve().parents[2] / "crates/interfaces/http/tests/authz_matrix.rs").read_text()
        for name in [*authz_matrix.OPERATOR_CALLERS, authz_matrix.NO_ADMIN_SCOPE]:
            self.assertIn(f'=> "{name}",', table, name)

    def test_the_table_environment_carries_the_tokens_as_json(self) -> None:
        import authz_matrix

        env = authz_matrix.OperatorTable("ops-id", {"operator": "t"}).env("http://issuer")
        self.assertEqual(json.loads(env["RUSTDRIVE_TEST_OPERATOR_TOKENS"]), {"operator": "t"})
        self.assertEqual(env["RUSTDRIVE_TEST_OPERATOR_ORG"], "ops-id")
        self.assertEqual(env["RUSTDRIVE_TEST_PYLOROS_AUDIENCE"], setup.API_AUDIENCE)


class Passwords(unittest.TestCase):
    def test_a_password_has_every_required_class_whatever_the_random_part(self) -> None:
        for token in ("a" * 32, "A" * 32, "7" * 32, "_" * 32):
            with self.subTest(token=token[0]), mock.patch("secrets.token_urlsafe", return_value=token):
                password = pyloros_cli.new_password()
                self.assertRegex(password, "[a-z]")
                self.assertRegex(password, "[A-Z]")
                self.assertRegex(password, "[0-9]")
                self.assertRegex(password, "[^A-Za-z0-9]")


if __name__ == "__main__":
    unittest.main()
