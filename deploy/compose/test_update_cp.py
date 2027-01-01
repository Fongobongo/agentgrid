import sqlite3
import unittest
from unittest.mock import Mock, patch

import update_cp as cp


class IdleDeployment(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE nodes(id TEXT, status TEXT, drained INTEGER);
            INSERT INTO nodes VALUES ('n','online',0);
            CREATE TABLE tasks(status TEXT);
            INSERT INTO tasks VALUES ('queued');
        """)
        self.deploy = Mock()
        self.transitions = []

    def drain(self, node, value):
        self.transitions.append(value)
        self.db.execute("UPDATE nodes SET drained=? WHERE id=?", (value, node))

    def test_pause_before_long_work_and_ignore_queued(self):
        self.db.execute("UPDATE tasks SET status='running'")
        update = Mock()
        update.drain.side_effect = self.drain
        elapsed = 0

        def sleep(seconds):
            nonlocal elapsed
            self.assertEqual(self.transitions, [True])
            elapsed += seconds
            if elapsed > 10800:
                self.db.execute("UPDATE tasks SET status='queued'")

        with patch.object(cp.time, "sleep", sleep):
            cp.coordinated_update(self.db, update, self.deploy)
        self.assertGreater(elapsed, 10800)
        self.assertEqual(self.transitions, [True, False])
        self.deploy.assert_called_once()

    def test_superseded_after_drain(self):
        update = Mock()
        update.check.side_effect = [None, RuntimeError("superseded")]
        update.drain.side_effect = self.drain
        with self.assertRaisesRegex(RuntimeError, "superseded"):
            cp.coordinated_update(self.db, update, self.deploy)
        self.deploy.assert_not_called()
        self.assertEqual(self.transitions, [True, False])

    def test_preserve_legacy_manual_drain(self):
        self.db.execute("UPDATE nodes SET drained=1")
        with self.assertRaises(RuntimeError):
            cp.coordinated_update(self.db, Mock(), self.deploy)
        self.assertEqual(self.transitions, [])

    def test_cluster_pause_preserves_manual_drains_even_on_failure(self):
        self.db.executescript("""
            CREATE TABLE update_pause(owner TEXT);
            INSERT INTO nodes VALUES ('second','online',1);
        """)
        update = Mock()
        self.deploy.side_effect = RuntimeError("startup")
        with self.assertRaisesRegex(RuntimeError, "startup"):
            cp.coordinated_update(self.db, update, self.deploy)
        calls = update.pause.call_args_list
        self.assertEqual([x.args[1] for x in calls], [True, True, False])
        self.assertEqual(len({x.args[0] for x in calls}), 1)
        update.drain.assert_not_called()

    def test_busy_pause_never_releases_another_update(self):
        self.db.execute("CREATE TABLE update_pause(owner TEXT)")
        update = Mock()
        update.pause.side_effect = RuntimeError("busy")
        with self.assertRaisesRegex(RuntimeError, "busy"):
            cp.coordinated_update(self.db, update, self.deploy)
        update.pause.assert_called_once()
        self.deploy.assert_not_called()

    def test_node_binary(self):
        self.assertEqual(cp.binary_name("node"), "agentgrid-node-daemon")

    def test_preserve_old_image_before_rebuilding(self):
        update = cp.Update.__new__(cp.Update)
        update.targets = {"control-plane": ("cid", "cp", "previous", "previous", "digest")}
        update.services = ["control-plane"]
        update.check = Mock()
        calls = []
        with patch.object(cp, "output", lambda *args: calls.append(args)), patch.object(
            cp.subprocess, "run", lambda args, **kw: calls.append(tuple(args))
        ), patch.object(cp, "image", return_value="new"):
            update.prepare(True, None)
        self.assertEqual(calls, [("docker", "tag", "previous", "cp:before-update"),
                                 (cp.DC, "build", "control-plane")])
        self.assertEqual(update.targets["control-plane"][2:4], ("previous", "new"))

    def test_rollback_and_restore_scheduler(self):
        update = cp.Update.__new__(cp.Update)
        update.targets = {"control-plane": ("cid", "cp", "previous", "target", "digest")}
        update.services = ["control-plane"]
        update.launch = Mock(side_effect=[RuntimeError("startup"), None])
        with patch.object(cp, "output") as output, patch.object(cp, "image", return_value="target"):
            with self.assertRaisesRegex(RuntimeError, "startup"):
                update.check = Mock()
                update.drain = self.drain
                cp.coordinated_update(self.db, update, lambda _: update.deploy())
            output.assert_called_with("docker", "tag", "previous", "cp")
        self.assertEqual(update.launch.call_count, 2)
        self.assertEqual(self.transitions, [True, False])

    def test_update_checkpoint_keeps_queue_and_manual_drain(self):
        import backup
        import os
        import tempfile
        from pathlib import Path
        from contextlib import closing

        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, AG_UPDATE_CHECKPOINT="1"):
            src = Path(tmp) / "src"
            dest = Path(tmp) / "dest"
            with closing(sqlite3.connect(src)) as db:
                db.executescript("""
                    CREATE TABLE tasks(status);
                    INSERT INTO tasks VALUES ('queued');
                    CREATE TABLE nodes(drained);
                    INSERT INTO nodes VALUES (1);
                    CREATE TABLE update_pause(expires_at);
                    INSERT INTO update_pause VALUES (unixepoch()+1800);
                """)
                backup.snapshot(src, dest)
                self.assertEqual(db.execute("SELECT COUNT(*) FROM update_pause").fetchone(), (1,))
                db.executescript("INSERT INTO tasks VALUES ('validating');")
                with self.assertRaises(SystemExit):
                    backup.snapshot(src, Path(tmp) / "busy")
            with closing(sqlite3.connect(dest)) as db:
                self.assertEqual(db.execute("SELECT COUNT(*) FROM update_pause").fetchone(), (0,))
                self.assertEqual(db.execute("SELECT drained FROM nodes").fetchone(), (1,))
                self.assertEqual(db.execute("SELECT status FROM tasks").fetchone(), ("queued",))
