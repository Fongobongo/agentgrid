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


def require_idle(db):
    if db.execute("""
        SELECT EXISTS (SELECT 1 FROM tasks WHERE status IN ('queued','assigned','running','validating'))
            OR EXISTS (SELECT 1 FROM workflow_runs WHERE status IN ('pending','running'))
            OR EXISTS (SELECT 1 FROM assembly_series WHERE status='running')
    """).fetchone()[0]:
        raise SystemExit("Active tasks or workflows. Wait for an idle deployment.")


def snapshot(database, dest, check_idle=True):
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        if check_idle:
            require_idle(db)
        with closing(sqlite3.connect(dest)) as target:
            db.backup(target)
            if target.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                raise RuntimeError("Backup integrity check failed")


def checkpoint(root, src, folder):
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
            snapshot(root / sessions, folder / "opencode.db", check_idle=False)
            archive.add(folder / "opencode.db", arcname=sessions)
            (folder / "opencode.db").unlink()
    with tarfile.open(folder / "state.tar") as archive:
        for required in ("compose/jwt", "node1/credential.json", "node1/node.env"):
            archive.getmember(required)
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
