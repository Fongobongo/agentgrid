"""Portable backup tests. No Docker or external accounts needed."""

import io
from pathlib import Path
import sqlite3
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import subprocess

import install


class Deployment(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "old"
        self.dest = self.root.with_name("new")
        self.dest.mkdir()
        for name in ("compose/cp", "node1/work/a", "node1/repos/demo/worktrees/a"):
            (self.root / name).mkdir(parents=True)
        for name in ("compose/jwt", "node1/credential.json", "node1/node.env"):
            (self.root / name).write_text("private")
        (self.root / "node1/credential.json").write_text('{"credential":"key","node_id":"n"}')
        install.write_config(
            self.root / "compose/compose.env", dict(AG_ROOT=self.root, AG_LOCAL_REPO="/external")
        )
        (self.root / "node1/work/a/.git").write_text(
            f"gitdir: {self.root}/node1/repos/demo/worktrees/a\n"
        )
        (self.root / "node1/repos/demo/worktrees/a/gitdir").write_text(
            f"{self.root}/node1/work/a/.git\n"
        )
        self.db = Path("compose/cp/control-plane.db")
        with sqlite3.connect(self.root / self.db) as db:
            db.executescript("""
                CREATE TABLE tasks(status);
                CREATE TABLE assembly_series(status);
                CREATE TABLE workflow_runs(status);
                CREATE TABLE nodes(id,revoked_at);
                INSERT INTO nodes VALUES('n',NULL);
                CREATE TABLE users(sessions_gen);
                INSERT INTO users VALUES(4);
                CREATE TABLE telegram_integration(autostart);
                INSERT INTO telegram_integration VALUES(1);
                CREATE TABLE repositories(git_url);
                INSERT INTO repositories VALUES('/external'), ('/external-copy');
                CREATE TABLE attempts(workspace_path);
                CREATE TABLE node_repositories(local_path);
            """)
            db.execute("INSERT INTO attempts VALUES(?)", (str(self.root / "node1/work/a"),))

    def test_roundtrip(self):
        with (self.root / "compose/compose.env").open("a") as out:
            out.write("AGENTGRID_MAX_CONCURRENCY=5\nAGENTGRID_RESERVE_FRONT_SLOT=1\n")
        install.backup(self.root)
        (archive,) = (self.root / "backups").glob("*.tar.gz")
        self.assertEqual(archive.stat().st_mode & 0o777, 0o600)
        install.verify_backup(archive)
        settings = install.restore(archive, self.dest, Path("/other"))
        self.assertEqual(settings, {"AGENTGRID_MAX_CONCURRENCY":"5", "AGENTGRID_RESERVE_FRONT_SLOT":"1"})
        self.assertEqual((self.dest / "compose/jwt").read_text(), "private")
        self.assertFalse((self.dest / "compose/compose.env").exists())
        self.assertEqual(
            (self.dest / "node1/work/a/.git").read_text(),
            f"gitdir: {self.dest}/node1/repos/demo/worktrees/a\n",
        )
        self.assertEqual(
            (self.dest / "node1/repos/demo/worktrees/a/gitdir").read_text(),
            f"{self.dest}/node1/work/a/.git\n",
        )
        with sqlite3.connect(self.dest / self.db) as db:
            self.assertEqual(db.execute("SELECT * FROM users").fetchone(), (5,))
            self.assertEqual(db.execute("SELECT * FROM telegram_integration").fetchone(), (0,))
            self.assertEqual(
                db.execute("SELECT * FROM repositories").fetchall(), [("/other",), ("/external-copy",)]
            )
            self.assertEqual(
                db.execute("SELECT * FROM attempts").fetchone(), (str(self.dest / "node1/work/a"),)
            )

    def test_checkpoint_roundtrip(self):
        folder = Path(install.run(install.HERE / "backup.py", "--root", self.root, capture=True))
        self.assertEqual({p.name for p in folder.iterdir()},
                         {"backup.tar.gz", "complete", "docker-compose.production.yml"})
        self.assertEqual((folder / "backup.tar.gz").stat().st_mode & 0o777, 0o600)
        install.restore(folder, self.dest, Path("/other"))
        self.assertTrue((self.dest / self.db).is_file())

    def test_legacy_checkpoint_roundtrip(self):
        import backup

        folder = self.root / "legacy"
        folder.mkdir()
        backup.snapshot_state(self.root, self.root / "compose/cp", folder)
        install.restore(folder, self.dest, Path("/other"))
        self.assertTrue((self.dest / self.db).is_file())

    def test_scheduled_roundtrip(self):
        install.backup(self.root, scheduled=True)
        (archive,) = (self.root / "backups").iterdir()
        self.assertTrue(archive.match("daily-agentgrid-*.tar.gz"))
        install.verify_backup(archive)

    def test_no_partial_backup_during_work(self):
        with sqlite3.connect(self.root / self.db) as db:
            db.execute("INSERT INTO tasks VALUES('running')")
        with self.assertRaises(subprocess.CalledProcessError):
            install.backup(self.root)
        self.assertFalse(list((self.root / "backups").iterdir()))

    def test_traversal(self):
        (self.root / "complete").touch()
        with tarfile.open(self.root / "state.tar", "w") as archive:
            for name in (
                "compose/jwt",
                "node1/credential.json",
                "node1/node.env",
                "compose/compose.env",
                "../escape",
            ):
                member = tarfile.TarInfo(name)
                member.size = 1
                archive.addfile(member, io.BytesIO(b"x"))
        with self.assertRaises(tarfile.FilterError):
            install.restore(self.root, self.dest, Path("/other"))
        self.assertFalse(list(self.dest.iterdir()))

    def test_schedule_preserves_other_jobs(self):
        current = subprocess.CompletedProcess([], 0, "0 1 * * * /other\n", "")
        with patch("subprocess.run", return_value=current), patch.object(install, "run") as save:
            install.schedule(self.root, "03:15")
            current.stdout = save.call_args.kwargs["input"]
            self.assertIn("15 3 * * *", current.stdout)
            install.schedule(self.root, "off")
            self.assertEqual(save.call_args.kwargs["input"], "0 1 * * * /other\n")


if __name__ == "__main__":
    unittest.main()
