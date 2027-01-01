"""Install or maintain a single Linux AgentGrid Compose deployment."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import platform
import secrets
import shlex
import shutil
import socket
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from urllib.parse import urlsplit


REPO = Path(__file__).resolve().parents[2]
HERE = REPO / "deploy/compose"
DEFAULT = Path.home() / "agentgrid-run"
ADAPTERS = "mock,opencode,dsh,claude,codex,pi,omp"


def run(*cmd, capture=False, **kwargs):
    result = subprocess.run(
        cmd, cwd=REPO, check=True, text=True, stdout=subprocess.PIPE if capture else None, **kwargs
    )
    return result.stdout.strip() if capture else None


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def config(path):
    return dict(
        line.split("=", 1)
        for line in path.read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )


def write_config(path, values):
    for value in values.values():
        require(re.fullmatch(r"[a-zA-Z0-9_.,:/@+-]*", str(value)), f"Unsupported value in {path}")
    path.write_text("".join(f"{key}={value}\n" for key, value in values.items()))


def check_port(port):
    require(1024 <= port <= 65535, "Invalid port")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", port))


def initialize(args, root, envfile):
    require(platform.machine() == "x86_64", "Bundled CLI tools require Linux x86_64")
    require(len(os.fsencode(root)) <= 65, "Use a shorter root for Unix domain sockets")
    require(re.fullmatch(r"[a-zA-Z0-9_./+-]+", str(root)), "Use a simple absolute path")
    port = args.port if args.port is not None else 7800
    proxy = args.proxy_port if args.proxy_port is not None else (19481 if port == 7800 else port + 1)
    metrics = (
        args.metrics_port if args.metrics_port is not None else (20242 if port == 7800 else port + 2)
    )
    ports = [port, proxy, metrics]
    require(len(set(ports)) == 3, "Ports must differ")
    for p in ports:
        check_port(p)
    project = args.project or "agentgrid-production"
    require(re.fullmatch("[a-z0-9][a-z0-9_-]*", project), "Invalid Compose project")
    require(
        not run(
            "docker",
            "ps",
            "-aq",
            "--filter",
            f"label=com.docker.compose.project={project}",
            capture=True,
        ),
        "Compose project in use, specify --project",
    )
    state = root / "compose"
    repo = args.local_repo.resolve() if args.local_repo else root / "local"
    git = args.git_credentials.resolve() if args.git_credentials else state / "git-credentials"
    if args.local_repo:
        require(repo.is_dir(), "Missing local repository")
    if args.git_credentials:
        require(git.is_file(), "Missing Git credentials")
    if args.panel_url:
        url = urlsplit(args.panel_url)
        require(
            url.scheme == "https"
            and url.hostname
            and "@" not in url.netloc
            and url.port != 0
            and not url.username
            and not url.password
            and url.path in ("", "/")
            and not url.query
            and not url.fragment,
            "Expected HTTPS origin",
        )
    for path in (repo, git, REPO):
        require(re.fullmatch(r"[a-zA-Z0-9_./+-]+", str(path)), "Use simple absolute paths")
    require(not any(root.iterdir()), "Use an empty --root for installation or restore")
    root.chmod(0o700)
    concurrency = {}
    if args.restore:
        concurrency = restore(args.restore.resolve(), root, repo)
    for name in (
        "local",
        "compose/cp",
        "compose/bridge",
        "compose/opencode",
        "compose/tmp",
        "node1/work",
        "node1/repos",
        "artifacts",
        "projects",
    ):
        (root / name).mkdir(parents=True, exist_ok=True)
    if not args.git_credentials:
        git.touch()
    if not args.restore:
        (state / "jwt").write_text(secrets.token_urlsafe(48))
        (state / "admin-password").write_text(secrets.token_urlsafe(24))
        with sqlite3.connect(state / "cp/control-plane.db") as db:
            db.execute("VACUUM")
    node = root / "node1/node.env"
    values = dict(
        AGENTGRID_SERVER=f"http://127.0.0.1:{port}",
        AGENTGRID_DATA_DIR=root / "node1",
        AGENTGRID_WORKSPACE_ROOT=root / "node1/work",
        AGENTGRID_REPOSITORY_ROOT=root / "node1/repos",
        AGENTGRID_OPENCODE_PROXY_LISTEN=f"127.0.0.1:{proxy}",
    )
    if args.restore:
        keep = [
            line
            for line in node.read_text().splitlines()
            if line.partition("=")[0] not in (*values, "AGENTGRID_ENROLL_TOKEN")
        ]
        node.write_text("\n".join(keep) + "\n")
    else:
        write_config(
            node,
            dict(
                AGENTGRID_NODE_NAME="node-1",
                AGENTGRID_ADAPTERS=ADAPTERS,
                AGENTGRID_OPENCODE_PROXY_TOKEN=secrets.token_urlsafe(32),
            ),
        )
    with node.open("a") as out:
        for key, value in values.items():
            print(f"{key}={shlex.quote(str(value))}", file=out)
    (state / ".build-pending").touch()
    write_config(
        envfile,
        dict(
            COMPOSE_PROJECT_NAME=project,
            COMPOSE_PROFILES="tunnel" if args.quick_tunnel else "",
            AG_UID=os.getuid(),
            AG_GID=os.getgid(),
            AG_DOCKER_GID=os.stat("/var/run/docker.sock").st_gid,
            AG_ROOT=root,
            AG_STATE=state,
            AG_PORT=port,
            AG_LOCAL_REPO=repo,
            AG_GIT_CREDENTIALS=git,
            AG_METRICS_PORT=metrics,
            AG_PANEL_URL=args.panel_url or "",
            AG_GATEWAY_TUNNEL_PORT=metrics if args.quick_tunnel else 0,
            AG_RUNTIME_IMAGE="agentgrid-agent-runtime:local"
            if args.prebuilt
            else f"{project}-runtime:local",
            AG_BUILD_CONTEXT=REPO / "target" / f"compose-{project}",
            **concurrency,
        ),
    )


def post(base, route, data, token=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    req = urllib.request.Request(base + "/v1/" + route, json.dumps(data).encode(), headers)
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=15) as result:
        return json.load(result)["token"]


def start(dc, root, base):
    up = ("up", "-d", "--no-build", "--wait", "--wait-timeout", "150")
    node = root / "node1/node.env"
    if not (root / "node1/credential.json").exists():
        dc(*up, "control-plane")
        user = dict(username="admin", password=(root / "compose/admin-password").read_text().strip())
        with sqlite3.connect(root / "compose/cp/control-plane.db") as db:
            existing = db.execute("select count(*) from users").fetchone()[0]
        if existing:
            auth = post(base, "auth/login", user)
        else:
            logs = dc(
                "logs",
                "--no-color",
                "--no-log-prefix",
                "control-plane",
                capture=True,
                stderr=subprocess.STDOUT,
            )
            tokens = re.findall(r"=== agentgrid setup token[^\n]*\n(\S+)\s*\n=== present this", logs)
            require(tokens, "Setup token unavailable")
            auth = post(base, "auth/setup", dict(user, setup_token=tokens[-1]))
        enroll = post(base, "nodes/enrollment-token", {}, auth)
        clean = "".join(
            line
            for line in node.read_text().splitlines(True)
            if not line.startswith("AGENTGRID_ENROLL_TOKEN=")
        )
        try:
            node.write_text(clean + f"AGENTGRID_ENROLL_TOKEN={shlex.quote(enroll)}\n")
            dc(*up, "node")
        finally:
            node.write_text(clean)
        print("admin password file:", root / "compose/admin-password")
    dc(*up)


def copy_binaries(image, binaries, dest):
    container = run("docker", "create", image, "true", capture=True)
    try:
        for binary in binaries:
            run("docker", "cp", "-L", container + ":/usr/local/bin/" + binary, dest / binary)
    finally:
        run("docker", "rm", container, capture=True)


def source_build(cfg, out):
    # Only tracked paths go to the builder, even with a populated local checkout.
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        src = Path(tmp) / "src"
        src.mkdir()
        tracked = run("git", "ls-files", "-z", capture=True)
        for name in tracked.split("\0"):
            if name and (REPO / name).is_file():
                (src / name).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(REPO / name, src / name, follow_symlinks=False)
        docker = ("docker", "build", "--network", "host")
        staged = Path(tmp) / "context"
        run(*docker, "-f", HERE / "Dockerfile.release", "--output", f"type=local,dest={staged}", src)
        image = cfg.get("AG_RUNTIME_IMAGE", "agentgrid-agent-runtime:local")
        run(*docker, "-f", REPO / "Dockerfile.agent-sandbox", "-t", image, src)
        binaries = ["adapter-" + name for name in ADAPTERS.split(",")]
        copy_binaries(image, binaries, staged / "bin")
        if "tunnel" in cfg.get("COMPOSE_PROFILES", "").split(","):
            copy_binaries(
                "cloudflare/cloudflared:2026.12.0@sha256:cfe98613e211b393c5dd7dfd7adc4d302a16d87d7601b5f193edf343cc1e0254",
                ["cloudflared"],
                staged / "bin",
            )
        shutil.copy2(shutil.which("docker"), staged / "bin/docker")
        for name in ("cp-entrypoint", "node-entrypoint", "gateway-bridge.py", "opencode", "Dockerfile"):
            shutil.copy2(HERE / name, staged / name)
        require(
            out.parent == REPO / "target" and out.name.startswith("compose-"), "Invalid staging path"
        )
        if out.exists():
            out.rename(Path(tmp) / "previous")
        staged.rename(out)


def build(args, cfg, dc):
    out = Path(cfg.get("AG_BUILD_CONTEXT", REPO / "target/compose-context"))
    if args.prebuilt:
        run(
            "docker",
            "image",
            "inspect",
            cfg.get("AG_RUNTIME_IMAGE", "agentgrid-agent-runtime:local"),
            capture=True,
        )
        if out != REPO / "target/compose-context":
            shutil.copytree(REPO / "target/compose-context", out, dirs_exist_ok=True)
    else:
        source_build(cfg, out)
    dc("build")
    (Path(cfg["AG_STATE"]) / ".build-pending").unlink(missing_ok=True)


def backup(root, scheduled=False):
    folder = Path(run(HERE / "backup.py", "--root", root, capture=True))
    prefix = "daily-agentgrid-" if scheduled else "agentgrid-"
    dest = folder.with_name(prefix + folder.name + ".tar.gz")
    try:
        archive = folder / "backup.tar.gz"
        if scheduled:
            # A restore rehearsal needs room for two copies of the database.
            verify_backup(archive, work_dir=folder)
        os.link(archive, dest)
        print(dest)
    finally:
        shutil.rmtree(folder)


def verify_backup(archive, work_dir=None):
    with tempfile.TemporaryDirectory(dir=work_dir) as tmp:
        root = Path(tmp)
        restore(archive, root, root / "local", verify=True)
        print("Verified archive, database integrity and enrolled node identity.", file=sys.stderr)


def restore(archive, root, repo, verify=False):
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        folder = Path(tmp)
        if archive.is_dir() and (archive / "backup.tar.gz").is_file():
            archive = archive / "backup.tar.gz"
        if archive.is_dir():
            folder = archive
        else:
            with tarfile.open(archive) as source:
                names = ["control-plane.db", "state.tar", "complete"]
                require(
                    sorted(source.getnames()) == sorted(names) and all(m.isfile() for m in source),
                    "Invalid backup contents",
                )
                source.extractall(folder, filter="data")
        require((folder / "complete").is_file(), "Incomplete backup")
        stage = Path(tmp) / "state"
        stage.mkdir()
        with tarfile.open(folder / "state.tar") as source:
            for name in (
                "compose/jwt",
                "compose/compose.env",
                "node1/credential.json",
                "node1/node.env",
            ):
                entry = source.getmember(name)
                require(entry.isfile() and entry.size, f"Missing or empty {name}")
            source.extractall(stage, filter="data")
        original = config(stage / "compose/compose.env")
        (stage / "compose/compose.env").unlink()
        cp = stage / "compose/cp"
        cp.mkdir()
        sessions = stage / "compose/opencode/.local/share/opencode/opencode.db"
        if sessions.exists():
            with sqlite3.connect(sessions) as db:
                require(db.execute("pragma quick_check").fetchall() == [("ok",)], "Corrupt OpenCode DB")
        dbpath = cp / "control-plane.db"
        shutil.copyfile(folder / "control-plane.db", dbpath)
        with sqlite3.connect(dbpath) as db:
            require(db.execute("pragma quick_check").fetchall() == [("ok",)], "Corrupt backup")
            node = json.loads((stage / "node1/credential.json").read_text())
            require(
                node["credential"]
                and db.execute(
                    "SELECT 1 FROM nodes WHERE id=? AND revoked_at IS NULL", (node["node_id"],)
                ).fetchone(),
                "Missing or revoked node enrollment",
            )
            require(db.execute("SELECT 1 FROM users LIMIT 1").fetchone(), "Missing user accounts")
            db.execute("UPDATE telegram_integration SET autostart=0")
            db.execute("UPDATE users SET sessions_gen=sessions_gen+1")
            for table, field in (
                ("repositories", "git_url"),
                ("node_repositories", "local_path"),
                ("attempts", "workspace_path"),
            ):
                for key, new in (("AG_LOCAL_REPO", repo), ("AG_ROOT", root)):
                    old = original.get(key)
                    if old:
                        db.execute(
                            f"UPDATE {table} SET {field}=? || substr({field}, ?) "
                            f"WHERE {field}=? OR substr({field},1,?)=?",
                            (str(new), len(old) + 1, old, len(old) + 1, old + "/"),
                        )
        # Git uses absolute paths in both halves of a linked worktree.
        old = original["AG_ROOT"].encode() + b"/"
        for base in (stage / "node1/work", stage / "node1/repos", stage / "projects"):
            for pattern in (".git", "worktrees/*/gitdir"):
                for link in base.rglob(pattern):
                    if link.is_file() and not link.is_symlink() and link.stat().st_size < 4096:
                        content = link.read_bytes()
                        if content.startswith((old, b"gitdir: " + old)):
                            link.write_bytes(content.replace(old, os.fsencode(root) + b"/", 1))
        for item in stage.iterdir():
            item.rename(root / item.name)
        if not verify:
            print(
                "Restored. Telegram autostart disabled. Verify external repositories and Git credentials."
            )
        return {
            key: original[key]
            for key in (
                "AGENTGRID_MAX_CONCURRENCY", "AGENTGRID_MAX_RSS_MIB",
                "AGENTGRID_RESERVE_FRONT_SLOT", "AGENTGRID_NVIDIA_WORKER_KEY_ROLES",
            )
            if key in original
        }


def schedule(root, time):
    tag = "# agentgrid-backup " + str(root)
    current = subprocess.run(
        ["crontab", "-l"], text=True, capture_output=True, env=dict(os.environ, LC_ALL="C")
    )
    require(
        current.returncode == 0
        or (current.returncode == 1 and current.stderr.startswith("no crontab for")),
        "Cannot read existing crontab",
    )
    lines = [line for line in current.stdout.splitlines() if not line.endswith(tag)]
    if time != "off":
        require(re.fullmatch(r"(?:[01]\d|2[0-3]):[0-5]\d", time), "Expected HH:MM or off")
        hour, minute = map(int, time.split(":"))
        command = shlex.join([str(REPO / "install.sh"), "--root", str(root), "--scheduled-backup"])
        require("%" not in command and "\n" not in command, "Unsupported path")
        lines.append(
            f"{minute} {hour} * * * {command} >>{shlex.quote(str(root / 'backup.log'))} 2>&1 {tag}"
        )
    run("crontab", "-", input="".join(line + "\n" for line in lines))


def rollback(dc, folder, root, cfg):
    require(folder.parent == root / "backups" and (folder / "complete").is_file(), "Invalid checkpoint")
    pairs = [line.split() for line in (folder / "images").read_text().splitlines()]
    require(
        {ref for _, ref in pairs} == set(dc("config", "--images", capture=True).splitlines()),
        "Checkpoint images do not match deployment",
    )
    for tag, ref in pairs:
        require(tag == ref.removesuffix(":latest") + ":backup-" + folder.name, "Invalid tag")
        run("docker", "image", "inspect", tag, capture=True)
    if (folder / "runtime").is_file():
        tag, ref = (folder / "runtime").read_text().split()
        project = cfg.get("COMPOSE_PROJECT_NAME", "agentgrid-production")
        require(
            tag == f"{project}-runtime:backup-{folder.name}"
            and ref == cfg.get("AG_RUNTIME_IMAGE", "agentgrid-agent-runtime:local"),
            "Checkpoint runtime mismatch",
        )
        run("docker", "image", "inspect", tag, capture=True)
        pairs.append((tag, ref))
    running = set(dc("ps", "--services", "--status", "running", capture=True).splitlines())
    if set(dc("config", "--services", capture=True).splitlines()) <= running:
        run(HERE / "checkpoint.sh", root)
    else:
        # A failed update can leave services stopped. Preserve the current
        # database even when it is impossible to tag every running container.
        run(HERE / "backup.py", "--root", root)
    for tag, ref in pairs:
        run("docker", "tag", tag, ref)
    dc("up", "-d", "--wait", "--no-build", "--force-recreate")


def doctor(dc, root, cfg):
    services = set(dc("config", "--services", capture=True).splitlines())
    for name in services:
        cid = dc("ps", "-q", name, capture=True)
        require(
            cid
            and run("docker", "inspect", "-f", "{{.State.Health.Status}}", cid, capture=True)
            == "healthy",
            f"Unhealthy service: {name}",
        )
    database = root / "compose/cp/control-plane.db"
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as db:
        node = json.loads((root / "node1/credential.json").read_text())["node_id"]
        row = db.execute("SELECT status,adapters FROM nodes WHERE id=?", (node,)).fetchone()
        require(row and row[0] == "online", "Node is offline")
        adapters = json.loads(row[1])
        for name, url in db.execute("SELECT name,git_url FROM repositories"):
            if url.startswith("/") and not Path(url).is_dir():
                print(f"Warning: missing local repository {name!r}", file=sys.stderr)
    for link in (root / "node1/work").glob("*/.git"):
        if link.is_file() and not link.is_symlink() and link.stat().st_size < 4096:
            value = link.read_text(errors="replace").strip()
            if value.startswith("gitdir: ") and not (link.parent / value[8:]).is_dir():
                print(f"Warning: missing Git metadata for {link.parent.name!r}", file=sys.stderr)
    require(adapters, "No advertised adapters")
    run(
        "docker",
        "run",
        "--rm",
        "--network",
        "none",
        "--entrypoint",
        "/bin/sh",
        cfg.get("AG_RUNTIME_IMAGE", "agentgrid-agent-runtime:local"),
        "-ec",
        'for name do printf "%s → " "$name"; "adapter-$name" --version; done',
        "check",
        *adapters,
        timeout=60,
    )


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(prog="./install.sh", description=__doc__)
    parser.add_argument("--root", type=Path, default=DEFAULT)
    parser.add_argument("--project")
    for flag in ("port", "proxy-port", "metrics-port"):
        parser.add_argument("--" + flag, type=int)
    parser.add_argument("--local-repo", type=Path)
    parser.add_argument("--git-credentials", type=Path)
    parser.add_argument(
        "--prebuilt", action="store_true", help="Use prepared target/compose-context and local runtime"
    )
    public = parser.add_mutually_exclusive_group()
    public.add_argument("--panel-url")
    public.add_argument("--quick-tunnel", action="store_true")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--restore", type=Path)
    mode.add_argument("--verify-backup", type=Path)
    mode.add_argument("--backup", action="store_true")
    mode.add_argument("--scheduled-backup", action="store_true", help=argparse.SUPPRESS)
    mode.add_argument("--doctor", action="store_true")
    mode.add_argument("--schedule", metavar="HH:MM")
    mode.add_argument("--update", action="store_true")
    mode.add_argument("--rollback", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    if not args.schedule and args.schedule is not None:
        parser.error("Expected --schedule HH:MM or off")
    require(
        sys.platform == "linux" and os.getuid() and hasattr(tarfile, "data_filter"),
        "Run as a non-root Linux user with tarfile extraction filters (Python 3.12+ recommended)",
    )
    if args.verify_backup:
        return verify_backup(args.verify_backup.resolve())
    require(REPO not in root.parents and root != REPO, "Keep state outside the checkout")
    for key in list(os.environ):
        if key.startswith(("COMPOSE_", "AG_")):
            del os.environ[key]
    os.environ["COMPOSE_PARALLEL_LIMIT"] = "1"
    if not (args.backup or args.scheduled_backup or args.schedule):
        require(
            run("docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}", capture=True)
            == "unix:///var/run/docker.sock"
            and os.environ.get("DOCKER_HOST", "unix:///var/run/docker.sock")
            == "unix:///var/run/docker.sock",
            "Use the local Docker engine on /var/run/docker.sock",
        )
        run("docker", "compose", "version")
        run("docker", "info", "--format", "{{.ServerVersion}}")
    envfile = root / "compose/compose.env"
    fresh = not envfile.is_file()
    require(not (args.restore and not fresh), "Restore requires an empty destination")
    require(
        not (
            fresh
            and (
                args.doctor
                or args.backup
                or args.scheduled_backup
                or args.update
                or args.rollback
                or args.schedule
            )
        ),
        "No installation found",
    )
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = os.open(root, os.O_RDONLY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    if fresh:
        initialize(args, root, envfile)
    elif any(
        (
            args.project,
            args.port,
            args.proxy_port,
            args.metrics_port,
            args.quick_tunnel,
            args.panel_url,
            args.local_repo,
            args.git_credentials,
        )
    ):
        parser.error(f"Existing deployment. Edit {envfile} instead.")
    cfg = config(envfile)
    require(
        cfg["AG_ROOT"] == str(root) and cfg["AG_STATE"] == str(root / "compose"), "State path mismatch"
    )
    os.environ["AG_COMPOSE_ENV"] = str(envfile)

    def dc(*a, **kw):
        return run(HERE / "production.sh", *a, **kw)

    base = "http://127.0.0.1:" + cfg["AG_PORT"]
    if args.scheduled_backup:
        backup(root, scheduled=True)
        folder = root / "backups"
        for old in sorted(folder.glob("daily-agentgrid-*.tar.gz"))[:-7]:
            old.unlink()
        return
    if args.backup:
        return backup(root)
    if args.schedule is not None:
        return schedule(root, args.schedule)
    if args.rollback:
        rollback(dc, args.rollback.resolve(), root, cfg)
    elif not args.doctor:
        if args.update:
            import update_cp

            update = update_cp.Update(json.loads(dc("config", "--format", "json", capture=True)),
                                      [], None, 150)

            def activate(check_idle):
                run(HERE / "checkpoint.sh", root, env=dict(os.environ, AG_UPDATE_CHECKPOINT="1"))
                build(args, cfg, dc)
                check_idle()
                start(dc, root, base)

            with update_cp.locked_state(update) as db:
                update_cp.coordinated_update(db, update, activate)
        else:
            if (root / "compose/.build-pending").exists():
                build(args, cfg, dc)
            start(dc, root, base)
    dc("ps", "--format", "table {{.Service}}\t{{.Status}}")
    print("Panel:", base + "/#/admin")
    if cfg.get("AG_PANEL_URL"):
        print("Public:", cfg["AG_PANEL_URL"])
    elif "tunnel" in cfg.get("COMPOSE_PROFILES", "").split(","):
        port = int(cfg.get("AG_METRICS_PORT", 20242))
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
            f"http://127.0.0.1:{port}/quicktunnel", timeout=5
        ) as response:
            host = json.load(response)["hostname"]
        require(re.fullmatch(r"[A-Za-z0-9-]+\.trycloudflare\.com", host), "Invalid tunnel host")
        print("Public: https://" + host)
    doctor(dc, root, cfg)


if __name__ == "__main__":
    try:
        main()
    except (
        OSError,
        sqlite3.Error,
        subprocess.SubprocessError,
        tarfile.TarError,
        ValueError,
        KeyError,
    ) as error:
        sys.exit(str(error))
