from contextlib import closing
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import test_widget_session as widget


class MatrixTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.new, self.old = (Path(tmp.name).resolve() / version for version in ("new", "old"))
        for root in (self.new, self.old):
            target = root / "core/target/debug"
            for path in [root / "server" / widget.SERVER, root / "app/test/widget_session.dart",
                         target / widget.AGENT, target / widget.LIBRARY, target / widget.DESKTOP]:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()

    def test_matrix_keeps_app_and_native_components_together(self):
        cases = []

        def record(work, target, stack, *, server, app, desktop):
            self.assertTrue(work.is_dir())
            self.assertEqual(target, app.parent / "core/target/debug")
            cases.append((server.parents[1], app.parent, desktop.parents[4]))

        n, o = self.new, self.old
        with patch.object(widget, "exercise", side_effect=record), patch.object(widget, "check_upgrade") as upgrade:
            widget.matrix(n, o)
        upgrade.assert_called_once()
        self.assertEqual(upgrade.call_args.args[1], n / "server" / widget.SERVER)
        self.assertEqual(cases, [(n, n, n), (n, o, n), (n, n, o), (o, n, n), (o, o, n)])

    def test_rejects_missing_binary_or_identical_roots_before_first_case(self):
        with patch.object(widget, "exercise") as run:
            with self.assertRaises(ValueError):
                widget.matrix(self.new, self.new)
            (self.old / "core/target/debug" / widget.DESKTOP).unlink()
            with self.assertRaises(FileNotFoundError):
                widget.matrix(self.new, self.old)
            run.assert_not_called()

    def test_upgrade_checks_both_preservation_and_default_permissions(self):
        for change, error in [
            ("", None),
            ("DELETE FROM sessions", "original sessions"),
            ("UPDATE devices SET secure_desktop_access=1", "devices.secure_desktop_access"),
        ]:
            with self.subTest(change=change), tempfile.TemporaryDirectory() as tmp:
                work = Path(tmp)
                (work / "config.yaml").write_text('{"listen":"127.0.0.1:12345"}')
                (work / "data").mkdir()
                path = work / "data/desk.db"
                with closing(sqlite3.connect(path)) as db:
                    for table in ("devices", "sessions"):
                        db.executescript(f"CREATE TABLE {table}(id INTEGER); INSERT INTO {table} VALUES (1);")

                def migrate(*args):
                    with closing(sqlite3.connect(path)) as db:
                        db.executescript("ALTER TABLE devices ADD secure_desktop_access INTEGER DEFAULT 0;"
                                         "ALTER TABLE sessions ADD secure_desktop INTEGER DEFAULT 0;" + change)

                with patch.object(widget, "serve", side_effect=migrate):
                    if error:
                        with self.assertRaisesRegex(RuntimeError, error):
                            widget.check_upgrade(work, "unused")
                    else:
                        widget.check_upgrade(work, "unused")


if __name__ == "__main__":
    unittest.main()
