#!/usr/bin/python3
"""Preserve CP's start/stop, token rotation and logs across a container boundary."""
import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import time

ADDRESS = "/bridge/gateway.sock"


def supervise():
    # The CP supervises this client. Killing it closes the stream, even on
    # SIGKILL. A gateway container restart reconnects only a live client.
    while True:
        try:
            with socket.socket(socket.AF_UNIX) as conn:
                conn.connect(ADDRESS)
                while data := conn.recv(65536):
                    sys.stdout.buffer.write(data)
                    sys.stdout.buffer.flush()
        except (ConnectionRefusedError, FileNotFoundError, ConnectionResetError):
            pass
        time.sleep(2)


def serve(conn):
    env = os.environ.copy()
    env["AGENTGRID_GATEWAY_TOKEN"] = Path(env["AGENTGRID_GATEWAY_TOKEN_FILE"]).read_text().strip()
    # Fixed command, no remotely supplied arguments or environment.
    child = subprocess.Popen(
        ["agentgrid-gateway", "run", "--from-control-plane"],
        stdin=subprocess.DEVNULL, stdout=conn, stderr=conn, env=env,
    )
    try:
        while child.poll() is None:
            if select.select([conn], [], [], 1)[0]:
                return
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
        else:
            print(f"Gateway exited with status {child.returncode}", flush=True)


def listen():
    os.umask(0o077)
    Path(ADDRESS).unlink(missing_ok=True)
    with socket.socket(socket.AF_UNIX) as server:
        server.bind(ADDRESS)
        server.listen(1)
        while True:
            conn, _ = server.accept()
            with conn:
                serve(conn)


if __name__ == "__main__":
    if sys.argv[1:] == ["listen"]:
        listen()
    elif sys.argv[1:2] == ["run"]:
        supervise()
    else:
        sys.exit("expected listen or run")
