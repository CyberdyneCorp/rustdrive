"""Tests for scripts/check_deletion_paths.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import shutil
import tempfile
import unittest
from pathlib import Path

from check_deletion_paths import FIRST_ROWS, REGISTRY, main, violations

REPO = Path(__file__).resolve().parent.parent
APP = "crates/application/src"
PG = "crates/adapters/postgres/src"


class DeletionPaths(unittest.TestCase):
    """Each test adds one thing to a copy of the repository's code, which passes."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.base = tempfile.TemporaryDirectory()
        for part in ["crates/application/src", "crates/interfaces", "crates/adapters", "crates/bin", "migrations"]:
            shutil.copytree(
                REPO / part,
                Path(cls.base.name) / part,
                ignore=shutil.ignore_patterns("target", "node_modules", "*.snap"),
            )
        (Path(cls.base.name) / "scripts").mkdir()
        shutil.copy(REPO / REGISTRY, Path(cls.base.name) / REGISTRY)

    @classmethod
    def tearDownClass(cls) -> None:
        cls.base.cleanup()

    def setUp(self) -> None:
        self.root = Path(self.base.name)
        self.undo: list[tuple[Path, str | None]] = []

    def tearDown(self) -> None:
        for path, text in reversed(self.undo):
            if text is None:
                path.unlink()
            else:
                path.write_text(text, encoding="utf-8")

    def change(self, rel: str, edit) -> None:
        path = self.root / rel
        before = path.read_text(encoding="utf-8") if path.exists() else None
        self.undo.append((path, before))
        path.write_text(edit(before or ""), encoding="utf-8")

    def add(self, rel: str, text: str) -> None:
        self.change(rel, lambda before: before + "\n" + text)

    def one(self) -> str:
        found = violations(self.root)
        self.assertEqual(len(found), 1, found)
        return found[0]

    def test_the_repository_passes(self) -> None:
        self.assertEqual(violations(REPO), [])
        self.assertEqual(violations(self.root), [])

    def test_an_unregistered_sql_delete_fails(self) -> None:
        self.add(f"{PG}/usage.rs", 'async fn tidy() {\n    sqlx::query!("DELETE FROM versions WHERE tenant_id = $1");\n}\n')
        self.assertEqual(self.one(), f"unregistered: {PG}/usage.rs::tidy sql:versions")
        self.assertEqual(main(["--root", str(self.root)]), 1)

    def test_other_spellings_of_a_sql_delete_fail(self) -> None:
        for sql, what in [
            ("delete from public.nodes n using x", "sql:nodes"),
            ("DELETE FROM \\\n         blobs WHERE true", "sql:blobs"),
            ("WITH g AS (DELETE FROM ONLY drives RETURNING id) SELECT 1", "sql:drives"),
            ("TRUNCATE tenants", "sql:tenants"),
            ("DELETE FROM {table}", "sql:*"),
            ("UPDATE blobs SET state = 'x', wrapped_dek = NULL", "erase:blobs"),
            ("UPDATE tenant_keks SET state = 'destroyed'", "erase:tenant_keks"),
        ]:
            with self.subTest(sql):
                self.add(f"{PG}/usage.rs", f'fn tidy() {{\n    run("{sql}");\n}}\n')
                self.assertEqual(self.one(), f"unregistered: {PG}/usage.rs::tidy {what}")
                self.tearDown()
                self.undo.clear()

    def test_an_unregistered_repository_or_store_call_fails(self) -> None:
        for call, what in [
            ("tx.tree()\n        .delete_nodes(t, &ids)", ".delete_nodes"),
            ("tx.tree().delete_subtree(t, id)", ".delete_subtree"),
            ("tx.blobs().destroy(t, id)", ".destroy"),
            ("tx.tenants().set_kek_state(t, v, s)", ".set_kek_state"),
            ("tx.versions().delete(t, id)", "versions().delete"),
            ("s.blobs.delete(&key)", "blobs.delete"),
            ("anything_else.delete(&key)", "anything_else.delete"),
            ("delete_subtree_rows(tx, t, id)", ".delete_subtree_rows"),
            ("drop_thumbnails(tx, t, &sources)", ".drop_thumbnails"),
            ("content::drop_thumbnails(tx.as_mut(), t, &[id])", ".drop_thumbnails"),
            ("drop_insights(tx, t, &sources)", ".drop_insights"),
            ("content::drop_derived(tx.as_mut(), t, &[id])", ".drop_derived"),
        ]:
            with self.subTest(call):
                self.add(f"{APP}/usecases/usage/mod.rs", f"async fn tidy() {{\n    {call}.await;\n}}\n")
                self.assertEqual(self.one(), f"unregistered: {APP}/usecases/usage/mod.rs::tidy {what}")
                self.tearDown()
                self.undo.clear()

    def test_a_second_call_in_a_registered_function_fails(self) -> None:
        path = f"{APP}/usecases/versions/delete.rs"
        call = "tx.versions().delete(ctx.tenant, version.id).await?;"
        self.change(path, lambda code: code.replace(call, call * 2, 1))
        found = violations(self.root)
        self.assertIn(f"unregistered: {path}::delete versions().delete x2", found)

    def test_a_new_cascade_fails(self) -> None:
        sql = """ALTER TABLE versions ADD CONSTRAINT by_blob
            FOREIGN KEY (tenant_id, blob_id) REFERENCES blobs (tenant_id, id) ON DELETE CASCADE;"""
        self.add("migrations/9998_cascade.sql", sql)
        self.assertEqual(self.one(), "unregistered: migrations/9998_cascade.sql cascade:versions")

    def test_a_cascade_onto_another_table_passes(self) -> None:
        sql = """CREATE TABLE notes (node_id uuid REFERENCES nodes (id) ON DELETE CASCADE);
            -- ALTER TABLE versions ... ON DELETE CASCADE"""
        self.add("migrations/9998_notes.sql", sql)
        self.assertEqual(violations(self.root), [])

    def test_a_delete_in_a_migration_fails(self) -> None:
        self.add("migrations/9998_tidy.sql", "DELETE FROM nodes WHERE trashed_at IS NOT NULL;")
        self.assertEqual(self.one(), "unregistered: migrations/9998_tidy.sql sql:nodes")

    def test_stale_entries_fail(self) -> None:
        path = f"{APP}/usecases/versions/delete.rs"
        self.change(path, lambda code: code.replace("tx.versions().delete(", "drop("))
        self.assertIn(f"stale: {path}::delete versions().delete (P9) is not in the code", self.one())
        self.tearDown()
        self.undo.clear()
        self.change(path, lambda code: code.replace("fn delete_version(", "fn drop_version("))
        self.assertEqual(self.one(), f"P9: stale entry {path}::delete_version")

    def test_a_missing_unknown_or_unexplained_row_fails(self) -> None:
        for before, after, expected in [
            ('id = "P29"', 'id = "P99"', "P29: the row is missing"),
            ('id = "P2"\n', 'id = "P1"\n', "P1: registered 2 times"),
            ('gate = "refuse"', 'gate = "maybe"', "P5: unknown gate 'maybe'"),
            ("none = ", "note = ", "P30: names no `entry` function"),
            ('id = "P10"', 'id = "P10"\npending = "3.3"', "P10: pending, yet it names code"),
            ('"groups()"', '"crowds()"', "stale: nothing calls crowds().delete"),
        ]:
            with self.subTest(expected):
                self.change(REGISTRY, lambda text: text.replace(before, after, 1))
                found = violations(self.root)
                self.assertTrue(any(f.startswith(expected) for f in found), found)
                self.tearDown()
                self.undo.clear()

    def test_a_move_that_forgets_the_holds_fails(self) -> None:
        self.add(f"{APP}/usecases/usage/mod.rs", "async fn tidy() {\n    tx.tree().move_subtree(&n, to).await;\n}\n")
        self.assertIn("moves a subtree without its holds", self.one())

    def test_tests_comments_and_fakes_are_ignored(self) -> None:
        delete = 'tx.tree().delete_nodes(t, &ids); "DELETE FROM nodes"'
        self.add(f"{APP}/usecases/usage/mod.rs", f"// {delete}\n#[cfg(test)]\nmod more {{\n    fn f() {{\n        {delete};\n    }}\n}}\n")
        self.add(f"{APP}/usecases/usage/tests.rs", f"fn f() {{ {delete}; }}")
        self.add(f"{APP}/fakes/tree_repo.rs", f"fn f() {{ {delete}; }}")
        self.add("crates/adapters/postgres/tests/tree.rs", f"fn f() {{ {delete}; }}")
        self.assertEqual(violations(self.root), [])

    def test_the_thumbnail_rows_name_their_drops(self) -> None:
        path = f"{APP}/usecases/thumbnails/purge.rs"
        self.change(path, lambda code: code.replace("drop_thumbnails(tx.as_mut()", "forget(tx.as_mut()", 1))
        self.assertIn(f"stale: {path}::purge_batch .drop_thumbnails (P32) is not in the code", self.one())

    def test_a_deletion_that_forgets_the_derived_copies_fails(self) -> None:
        """Every path that ends content ends its thumbnails and insights with one call."""
        for path, function, row in [
            (f"{APP}/usecases/keys/shred.rs", "shred_blob", "P15"),
            (f"{APP}/content/gc/sweep.rs", "collect_one", "P18"),
        ]:
            with self.subTest(row):
                self.change(path, lambda code: code.replace("drop_derived(", "forget("))
                self.assertIn(f"stale: {path}::{function} .drop_derived ({row}) is not in the code", self.one())
                self.tearDown()
                self.undo.clear()

    def test_the_insight_rows_name_their_drops(self) -> None:
        path = f"{APP}/usecases/ai/purge.rs"
        self.change(path, lambda code: code.replace("drop_insights(tx", "forget(tx", 1))
        self.assertIn(f"stale: {path}::drop_batch .drop_insights (P34) is not in the code", self.one())

    def test_the_table_has_thirty_rows(self) -> None:
        self.assertEqual((FIRST_ROWS[0], FIRST_ROWS[-1], len(FIRST_ROWS)), ("P1", "P30", 30))


if __name__ == "__main__":
    unittest.main()
