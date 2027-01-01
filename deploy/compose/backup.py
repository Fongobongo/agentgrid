#!/usr/bin/env python3
"""Back up an idle single-host deployment to a private, timestamped directory."""

import argparse
from contextlib import closing
from datetime import datetime, timezone
import os
from pathlib import Path
import shutil
import sqlite3
import tarfile
import tempfile


def update_barrier(db):
    if os.environ.get("AG_UPDATE_CHECKPOINT") != "1":
        return None
    if db.execute("SELECT 1 FROM tasks WHERE status IN ('assigned','running','validating')").fetchone():
        raise SystemExit("Active attempts during update checkpoint")
    if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='update_pause'").fetchone():
        if db.execute("SELECT 1 FROM update_pause WHERE expires_at > unixepoch()").fetchone():
            return "cluster"
    elif db.execute("SELECT drained FROM nodes WHERE status != 'revoked'").fetchall() == [(1,)]:
        return "legacy"
    raise SystemExit("Update checkpoint requires a scheduling pause")


def require_idle(db):
    if db.execute("""
        SELECT EXISTS (SELECT 1 FROM tasks WHERE status IN ('queued','assigned','running','validating'))
            OR EXISTS (SELECT 1 FROM workflow_runs WHERE status IN ('pending','running'))
            OR EXISTS (SELECT 1 FROM assembly_series WHERE status='running')
    """).fetchone()[0]:
        raise SystemExit("Active tasks or workflows. Wait for an idle deployment.")


def snapshot(database, dest, control_plane=True):
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        if control_plane:
            if not update_barrier(db):
                require_idle(db)
            # Skip free pages left by event compression and FTS rebuilds.
            db.execute("VACUUM INTO ?", (str(dest),))
        else:
            with closing(sqlite3.connect(dest)) as target:
                db.backup(target)
        with closing(sqlite3.connect(dest.as_uri() + "?mode=rw", uri=True)) as target:
            # A restored checkpoint must not inherit the updater's pause.
            if control_plane:
                barrier = update_barrier(target)
                if barrier == "cluster":
                    target.execute("DELETE FROM update_pause")
                elif barrier == "legacy":
                    target.execute("UPDATE nodes SET drained=0 WHERE status != 'revoked'")
                target.commit()
            if target.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                raise RuntimeError("Backup integrity check failed")


def snapshot_state(root, src, folder):
    snapshot(src / "control-plane.db", folder / "control-plane.db")
    with tarfile.open(folder / "state.tar", mode="x") as archive:
        for name in (
            "compose/admin-password",
            "compose/compose.env",
            "compose/jwt",
            "compose/opencode/.config",
            "compose/opencode/.local/share/opencode/auth.json",
            "credentials.env",
            "node1/node.env",
            "node1/adapter-setup.env",
            "node1/credential.json",
            "node1/start-agentgrid-node.sh",
            "node1/outbox",
            "node1/artifact-spool",
            "node1/repos",
            "node1/work",
            "projects",
            "artifacts",
        ):
            if (root / name).exists():
                archive.add(root / name, arcname=name)
        sessions = "compose/opencode/.local/share/opencode/opencode.db"
        if (root / sessions).is_file():
            snapshot(root / sessions, folder / "opencode.db", control_plane=False)
            archive.add(folder / "opencode.db", arcname=sessions)
            (folder / "opencode.db").unlink()
    with tarfile.open(folder / "state.tar") as archive:
        for required in ("compose/jwt", "node1/credential.json", "node1/node.env"):
            archive.getmember(required)
    (folder / "complete").touch()


def checkpoint(root, src, folder):
    # Keep Docker metadata accessible to rollback. Use the same portable
    # archive for checkpoints, scheduled backups and manual exports.
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        stage = Path(tmp)
        snapshot_state(root, src, stage)
        with tarfile.open(folder / "backup.tar.gz", "x:gz", compresslevel=3) as archive:
            for name in ("control-plane.db", "state.tar", "complete"):
                archive.add(stage / name, arcname=name)
    shutil.copyfile(
        Path(__file__).resolve().parents[2] / "docker-compose.production.yml",
        folder / "docker-compose.production.yml",
    )
    (folder / "complete").touch()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.home() / "agentgrid-run")
    parser.add_argument("--before-migration", action="store_true")
    args = parser.parse_args()
    root = args.root.resolve()
    os.umask(0o077)
    src = root if args.before_migration else root / "compose/cp"
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    folder = root / "backups" / stamp
    folder.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=folder.parent) as tmp:
        checkpoint(root, src, Path(tmp))
        Path(tmp).rename(folder)
    print(folder)


if __name__ == "__main__":
    main()
