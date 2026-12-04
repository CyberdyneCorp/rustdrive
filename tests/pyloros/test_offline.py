"""Checks of the ReBAC model file and the setup script's tables that need no Pyloros.

Run: python3 -m unittest discover -s tests/pyloros -p 'test_offline.py'
The live contract test is test_rebac_model.py (it needs a running Pyloros).
"""

from __future__ import annotations

import copy
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True  # keep __pycache__ out of deploy/pyloros
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "deploy" / "pyloros"))

import rebac  # noqa: E402
import setup  # noqa: E402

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


class RoleCatalog(unittest.TestCase):
    def test_admin_holds_every_product_permission(self) -> None:
        self.assertEqual(setup.ROLE_PERMISSIONS["admin"], sorted(setup.PRODUCT_PERMISSIONS))

    def test_member_creates_shared_drives_and_guest_holds_nothing(self) -> None:
        self.assertEqual(setup.ROLE_PERMISSIONS["member"], ["drive.create_shared"])
        self.assertEqual(setup.ROLE_PERMISSIONS["guest"], [])

    def test_the_catalog_has_the_phase_2_permissions(self) -> None:
        self.assertEqual(
            sorted(setup.PRODUCT_PERMISSIONS),
            ["drive.admin.audit", "drive.admin.groups", "drive.admin.jobs", "drive.admin.keys", "drive.create_shared"],
        )

    def test_roles_grant_only_catalog_permissions_in_sorted_order(self) -> None:
        self.assertEqual(set(setup.ROLE_PERMISSIONS), set(setup.ROLES))
        for role, granted in setup.ROLE_PERMISSIONS.items():
            self.assertTrue(set(granted) <= set(setup.PRODUCT_PERMISSIONS), role)
            self.assertEqual(granted, sorted(granted), role)  # compared with Pyloros' sorted listing

    def test_listing_keys_accepts_objects_and_strings(self) -> None:
        self.assertEqual(setup.keys([{"key": "b"}, "a"]), ["a", "b"])


if __name__ == "__main__":
    unittest.main()
