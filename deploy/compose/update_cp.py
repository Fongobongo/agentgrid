#!/usr/bin/env python3
"""Activate staged, schema-compatible Compose images after pausing cluster assignments."""
import argparse
import contextlib
import fcntl
from functools import partial
import hashlib
import json
import os
from pathlib import Path
import shlex
import signal
import sqlite3
import subprocess
import threading
import time
import uuid
from urllib.error import URLError
from urllib.parse import quote
from urllib.request import Request, urlopen

DC = str(Path(__file__).resolve().with_name("production.sh"))


def output(*args):
    return subprocess.check_output(args, text=True, timeout=30).strip()


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def image(ref):
    return output("docker", "image", "inspect", "-f", "{{.Id}}", ref)


def active(db):
    return db.execute(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE status IN ('assigned','running','validating'))"
    ).fetchone()[0]


def node_id(db):
    nodes = db.execute(
        "SELECT id, drained, status FROM nodes WHERE status IN ('online','degraded')"
    ).fetchall()
    require(len(nodes) == 1 and not nodes[0][1], "Expected one connected, undrained node")
    return nodes[0][0], nodes[0][2]


def binary_name(service):
    return "agentgrid-node-daemon" if service == "node" else "agentgrid-" + service


def coordinated_update(db, update, activate):
    # Bootstrap a pre-0137 CP only on installations with a single node.
    if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='update_pause'").fetchone():
        node, _ = node_id(db)
        require(db.execute("SELECT count(*) FROM nodes WHERE status != 'revoked'").fetchone()[0] == 1,
                "Legacy CP requires exactly one non-revoked node for automatic update")
        pause = partial(update.drain, node)
        renewable = False
    else:
        owner = str(uuid.uuid4())
        pause = partial(update.pause, owner)
        renewable = True

    update.check()
    stop = threading.Event()
    lost = threading.Event()

    def renew():
        while not stop.wait(300):
            try:
                pause(True)
            except Exception:
                lost.set()
                return

    def check_idle():
        require(not lost.is_set(), "Could not renew scheduling pause")
        if renewable:
            pause(True)
        require(not active(db), "Work started during update")
        update.check()

    def interrupt(*_):
        raise SystemExit("Update interrupted")

    previous = signal.signal(signal.SIGTERM, interrupt)
    thread = None
    try:
        pause(True)
        try:
            if renewable:
                thread = threading.Thread(target=renew, daemon=True)
                thread.start()
            print("Assignments paused. Waiting for active tasks to finish", flush=True)
            while active(db):
                require(not lost.is_set(), "Could not renew scheduling pause")
                time.sleep(2)
            check_idle()
            # Do not interrupt image replacement or its rollback midway.
            mask = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM, signal.SIGINT})
            try:
                activate(check_idle)
            finally:
                signal.pthread_sigmask(signal.SIG_SETMASK, mask)
        finally:
            stop.set()
            if thread is not None:
                thread.join()
            pause(False)
    finally:
        signal.signal(signal.SIGTERM, previous)


@contextlib.contextmanager
def locked_state(update):
    with (update.state.parent / ".update-cp.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        path = (update.state / "control-plane.db").as_uri() + "?mode=ro"
        with contextlib.closing(sqlite3.connect(path, uri=True)) as db:
            yield db


class Update:
    def __init__(self, config, services, credentials, startup_timeout):
        self.startup_timeout = startup_timeout
        cp = config["services"]["control-plane"]
        self.url = "http://" + cp["environment"]["AGENTGRID_LISTEN"]
        [self.state] = [Path(v["source"]) for v in cp["volumes"] if v["target"] == "/state"]
        self.credentials = credentials or self.state.parent.parent / "credentials.env"
        self.password_file = None
        if credentials is None and not self.credentials.is_file():
            self.password_file = self.state.parent / "admin-password"
        self.services = services
        self.targets = {}
        for service in services:
            spec = config["services"][service]
            ref = spec.get("image") or config["name"] + "-" + service
            container = output(DC, "ps", "-q", service)
            previous = output("docker", "inspect", "-f", "{{.Image}}", container)
            binary = Path(spec["build"]["context"]) / "bin" / binary_name(service)
            digest = hashlib.sha256(binary.read_bytes()).hexdigest()
            self.targets[service] = (container, ref, previous, image(ref), digest)

    def request(self, path, body=None, token=None):
        req = Request(self.url + path, body, {"Content-Type": "application/json"})
        if token:
            req.add_header("Authorization", "Bearer " + token)
        with urlopen(req, timeout=10) as response:
            return response.read()

    def pause(self, owner, value):
        body = json.dumps(dict(owner=owner, pause=value)).encode()
        self.admin_post("/v1/maintenance/update", body, value)

    def drain(self, node, value):
        path = "/v1/nodes/" + quote(node, safe="") + "/drain?drain=" + str(value).lower()
        self.admin_post(path, b"", value)

    def admin_post(self, path, body, value):
        if self.password_file:
            login = dict(username="admin", password=self.password_file.read_text().strip())
        else:
            env = dict(line.split("=", 1) for line in self.credentials.read_text().splitlines()
                       if line.startswith(("ADMIN_USER=", "ADMIN_PASS=")))
            login = dict(username=shlex.split(env["ADMIN_USER"])[0],
                         password=shlex.split(env["ADMIN_PASS"])[0])
        deadline = time.monotonic() + 60
        while True:
            try:
                token = json.loads(self.request("/v1/auth/login", json.dumps(login).encode()))["token"]
                self.request(path, body, token)
                return
            except (URLError, TimeoutError) as error:
                if value or getattr(error, "code", 500) < 500 or time.monotonic() >= deadline:
                    raise
                print("Retrying scheduling recovery:", error, flush=True)
                time.sleep(4)

    def prepare(self, build, rollback_tag):
        self.check()
        for service, (container, ref, previous, target, digest) in self.targets.items():
            repo = ref.removesuffix(":latest")
            if rollback_tag:
                previous = image(repo + ":" + rollback_tag)
                binary = "/usr/local/bin/" + binary_name(service)
                actual = output(DC, "exec", "-T", service, "sha256sum", binary)
                saved = output("docker", "run", "--rm", "--network=none", "--entrypoint",
                               "sha256sum", previous, binary)
                require(saved == actual, service + " rollback binary mismatch")
                self.targets[service] = (container, ref, previous, target, digest)
            output("docker", "tag", previous, repo + ":before-update")
        if build:
            subprocess.run([DC, "build", *self.services], check=True)
            for service, (container, ref, previous, _, digest) in self.targets.items():
                self.targets[service] = (container, ref, previous, image(ref), digest)

    def check(self):
        for service, (container, ref, _, target, _) in self.targets.items():
            require(output(DC, "ps", "-q", service) == container, service + " was replaced")
            require(image(ref) == target, ref + " was superseded")

    def launch(self):
        flags = ["--no-deps"]
        if "node" in self.services:
            flags.append("--wait")
            if self.startup_timeout:
                flags.extend(["--wait-timeout", str(self.startup_timeout)])
        subprocess.run([DC, "up", "-d", "--no-build", *flags, *self.services], check=True)
        started = time.monotonic()
        while True:
            try:
                self.request("/health/ready")
                return
            except (URLError, TimeoutError):
                if self.startup_timeout and time.monotonic() - started > self.startup_timeout:
                    raise RuntimeError("Control Plane failed its startup readiness check")
                for service in self.services:
                    cid = output(DC, "ps", "-q", service)
                    require(cid and output("docker", "inspect", "-f", "{{.RestartCount}}", cid) == "0",
                            service + " failed to start")
                time.sleep(3)

    def deploy(self):
        print("Workers idle. Updating", *self.services, flush=True)
        try:
            self.launch()
            for service, (_, _, _, _, digest) in self.targets.items():
                binary = "/usr/local/bin/" + binary_name(service)
                actual = output(DC, "exec", "-T", service, "sha256sum", binary).split()[0]
                require(actual == digest, service + " binary mismatch")
        except Exception:
            print("Activation failed. Restoring previous images", flush=True)
            for _, ref, previous, target, _ in self.targets.values():
                require(image(ref) == target, ref + " changed during deployment")
                output("docker", "tag", previous, ref)
            self.launch()
            raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkpoint", action="store_true", help="save a paused checkpoint before activation")
    parser.add_argument("--with-node", action="store_true", help="also update the local Compose node")
    parser.add_argument("--node-only", action="store_true", help="only update the local Compose node")
    parser.add_argument("--with-gateway", action="store_true")
    parser.add_argument("--credentials", type=Path)
    parser.add_argument("--build", action="store_true", help="build staged images after saving rollback tags")
    parser.add_argument("--rollback-tag", help="local tag of reconstructed rollback images")
    parser.add_argument("--startup-timeout", type=int, default=900,
                        help="seconds for CP readiness after restart, 0 disables this check's timeout")
    args = parser.parse_args()
    if args.startup_timeout < 0:
        parser.error("--startup-timeout must be non-negative")
    services = ["gateway", "control-plane"] if args.with_gateway else ["control-plane"]
    if args.node_only and (args.with_node or args.with_gateway):
        parser.error("--node-only cannot be combined with --with-node or --with-gateway")
    if args.node_only:
        services = ["node"]
    elif args.with_node:
        services.append("node")
    update = Update(json.loads(output(DC, "config", "--format", "json")), services,
                    args.credentials, args.startup_timeout)
    with locked_state(update) as db:
        update.prepare(args.build, args.rollback_tag)

        def activate(check_idle):
            if args.checkpoint:
                subprocess.run([Path(DC).with_name("checkpoint.sh"), update.state.parent.parent],
                               env=dict(os.environ, AG_UPDATE_CHECKPOINT="1"), check=True)
                check_idle()
            update.deploy()

        coordinated_update(db, update, activate)
        print("Update verified and scheduling restored", flush=True)


if __name__ == "__main__":
    main()
