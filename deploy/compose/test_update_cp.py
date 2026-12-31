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

    def test_wait_for_resource_pressure_to_clear(self):
        self.db.execute("UPDATE nodes SET status='degraded'")

        def recover(seconds):
            self.assertEqual(self.transitions, [])
            self.db.execute("UPDATE nodes SET status='online'")

        with patch.object(cp.time, "sleep", recover):
            cp.when_idle(self.db, Mock(), self.drain, self.deploy)
        self.assertEqual(self.transitions, [True, False])
        self.deploy.assert_called_once()

    def test_long_work_and_assignment_race(self):
        self.db.execute("UPDATE tasks SET status='running'")
        elapsed = 0

        def sleep(seconds):
            nonlocal elapsed
            elapsed += seconds
            if elapsed > 10800:
                self.db.execute("UPDATE tasks SET status='queued'")

        def race(node, value):
            self.drain(node, value)
            if len(self.transitions) == 1:
                self.db.execute("UPDATE tasks SET status='assigned'")

        with patch.object(cp.time, "sleep", sleep), patch.object(cp.time, "monotonic", lambda: elapsed):
            cp.when_idle(self.db, Mock(), race, self.deploy)
        self.assertGreater(elapsed, 10800)
        self.assertEqual(self.transitions, [True, False, True, False])
        self.deploy.assert_called_once()

    def test_superseded_after_drain(self):
        check = Mock(side_effect=[None, RuntimeError("superseded")])
        with self.assertRaisesRegex(RuntimeError, "superseded"):
            cp.when_idle(self.db, check, self.drain, self.deploy)
        self.deploy.assert_not_called()
        self.assertEqual(self.transitions, [True, False])

    def test_preserve_manual_drain(self):
        self.db.execute("UPDATE nodes SET drained=1")
        with self.assertRaises(RuntimeError):
            cp.when_idle(self.db, Mock(), self.drain, self.deploy)
        self.assertEqual(self.transitions, [])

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
                cp.when_idle(self.db, Mock(), self.drain, update.deploy)
            output.assert_called_with("docker", "tag", "previous", "cp")
        self.assertEqual(update.launch.call_count, 2)
        self.assertEqual(self.transitions, [True, False])
