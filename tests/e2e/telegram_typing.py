"""Resumed assemblies and ordered series share one typing timer per chat."""
import json
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

actions = []
finished = []
done = threading.Event()
series = threading.Event()
series.set()
refreshed = threading.Event()
removed = threading.Event()


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        data = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        if self.path.endswith("/getUpdates"):
            time.sleep(0.1)
            response = {"ok": True, "result": []}
        elif self.path.endswith("/sendChatAction"):
            actions.append((time.monotonic(), data))
            if sum(d["chat_id"] == 43 for _, d in actions) == 3:
                refreshed.set()
            response = {"ok": True, "result": True}
        elif self.path.endswith("/sendMessage"):
            finished.append(data["text"])
            if len(finished) == 2:
                done.set()
            response = {"ok": True, "result": True}
        elif self.path == "/v1/assembly-series/reports":
            if not series.is_set():
                removed.set()
            response = {"active": [[43, "wfr-series"], [99, "wfr-denied"]] if series.is_set() else [],
                        "reports": []}
        elif self.path.startswith("/v1/workflow-runs/"):
            count = sum(d["chat_id"] == 42 for _, d in actions)
            response = {"run": {"status": "succeeded" if count >= 2 else "running"},
                        "steps": []}
        elif self.path.endswith("/history"):
            response = {"seq": 1}
        else:
            raise AssertionError(self.path)
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(response).encode())

    do_POST = do_GET


with ThreadingHTTPServer(("127.0.0.1", 0), Mock) as server, tempfile.TemporaryDirectory() as home:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    for run in ("wfr-a", "wfr-b"):
        (Path(home) / f"pending-{run}.json").write_text(json.dumps(
            {"chat": 42, "conversation": "conv", "run": run}))
    proc = subprocess.Popen([sys.argv[1], "run", "--control-plane", url, "--token", "dummy",
                             "--telegram", "mock"], env={
        "HOME": home, "AGENTGRID_GATEWAY_ADMINS": "42,43", "AGENTGRID_TELEGRAM_API": url,
        "AGENTGRID_GATEWAY_TOKEN_FILE": str(Path(home) / "gateway.token")})
    try:
        assert done.wait(15), (finished, actions)
        assert refreshed.wait(10), actions
        series.clear()
        assert removed.wait(8)
        before = len(actions)
        time.sleep(5)
        assert len(actions) == before, actions
        assert all(data["action"] == "typing" and data["chat_id"] in (42, 43)
                   for _, data in actions)
        for chat in (42, 43):
            times = [t for t, data in actions if data["chat_id"] == chat]
            assert len(times) >= 2 and all(b - a >= 3 for a, b in zip(times, times[1:])), times
        print("Telegram typing resumed, shared and stopped OK")
    finally:
        proc.terminate()
        proc.wait(timeout=5)
