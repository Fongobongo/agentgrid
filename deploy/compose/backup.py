#!/usr/bin/env python3
"""Back up an idle single-host deployment to a private, timestamped directory."""
import argparse
from datetime import datetime, timezone
import os
from pathlib import Path
import shutil
import sqlite3
import tarfile


def snapshot(database, dest):
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as db:
        busy = db.execute("""
            SELECT EXISTS (SELECT 1 FROM tasks WHERE status IN ('queued','assigned','running','validating'))
                OR EXISTS (SELECT 1 FROM workflow_runs WHERE status IN ('pending','running'))
                OR EXISTS (SELECT 1 FROM assembly_series WHERE status='running')
        """).fetchone()[0]
        if busy:
            raise SystemExit("Active tasks or workflows. Wait for an idle deployment.")
        with sqlite3.connect(dest) as target:
            db.backup(target)
            if target.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                raise RuntimeError("Backup integrity check failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.home() / "agentgrid-run")
    parser.add_argument("--before-migration", action="store_true")
    args = parser.parse_args()
    root = args.root.resolve()
    os.umask(0o077)
    state = root / "compose"
    src = root if args.before_migration else state / "cp"
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    folder = root / "backups" / stamp
    folder.mkdir(mode=0o700, parents=True)
    snapshot(src / "control-plane.db", folder / "control-plane.db")
    with tarfile.open(folder / "state.tar", mode="x") as archive:
        for name in (
            "compose/compose.env", "compose/jwt", "compose/opencode/.config",
            "credentials.env", "node1/node.env", "node1/adapter-setup.env",
            "node1/credential.json", "node1/start-agentgrid-node.sh",
            "node1/outbox", "node1/artifact-spool", "node1/repos",
            "node1/work", "projects", "artifacts",
        ):
            if (root / name).exists():
                archive.add(root / name, arcname=name)
    with tarfile.open(folder / "state.tar") as archive:
        for required in ("compose/jwt", "node1/credential.json", "node1/node.env"):
            archive.getmember(required)
    shutil.copyfile(Path(__file__).resolve().parents[2] / "docker-compose.production.yml",
                    folder / "docker-compose.production.yml")
    (folder / "complete").touch()
    print(folder)


if __name__ == "__main__":
    main()
