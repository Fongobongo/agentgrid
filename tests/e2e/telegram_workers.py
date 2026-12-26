"""Exercise simultaneous /show reports using only loopback Telegram and CP doubles."""
import json
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

rows = [
    dict(run="wfr-alpha", chat=42, task="a", step="w3", title="Task: Order messages"),
    dict(run="wfr-beta", chat=42, task="b", step="w8", title="Task: Add tests"),
    dict(run="wfr-private", chat=77, task="c", step="w1", title="Task: Hidden work"),
]
answers = []
done = threading.Event()


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        data = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        if self.path.endswith("/getUpdates"):
            time.sleep(0.05)
            updates = [
                {"update_id": i, "message": {"chat": {"id": 42}, "message_id": i,
                 "text": "/show " + row["run"]}}
                for i, row in enumerate(rows[:2], 1) if i >= data.get("offset", 0)
            ]
            response = {"ok": True, "result": updates}
        elif self.path.endswith("/sendMessage"):
            answers.append(data["text"])
            if len(answers) == 2:
                done.set()
            response = {"ok": True}
        elif self.path == "/v1/assembly-series/reports":
            response = {"active": [], "reports": []}
        elif self.path == "/v1/assembly-series/workers":
            response = rows
        elif self.path.startswith("/v1/workflow-runs/"):
            row = next(r for r in rows[:2] if r["run"] == self.path.split("/")[3])
            response = {"run": {"status": "running"}, "steps": [
                {"step_id": row["step"], "task_id": row["task"], "role": "worker",
                 "status": "running", "prompt": row["title"] + "\nprivate instructions"}]}
        elif self.path in ("/v1/tasks/a", "/v1/tasks/b"):
            response = {"id": self.path[-1], "adapter": "dsh", "prompt": "private instructions",
                        "adapter_env_overrides": {"AGENTGRID_DSH_MODEL": "vendor/model"}}
        else:
            raise AssertionError(self.path)
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(response).encode())

    do_POST = do_GET


with ThreadingHTTPServer(("127.0.0.1", 0), Mock) as server, tempfile.TemporaryDirectory() as home:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    proc = subprocess.Popen([sys.argv[1], "run", "--control-plane", url, "--token", "dummy",
                             "--telegram", "mock"], env={
        "HOME": home, "AGENTGRID_GATEWAY_ADMINS": "42", "AGENTGRID_TELEGRAM_API": url,
        "AGENTGRID_MAX_CONCURRENCY": "5", "AGENTGRID_RESERVE_FRONT_SLOT": "1"})
    try:
        assert done.wait(15), answers
        for row in rows[:2]:
            answer = next(a for a in answers if "/show " + row["run"] in a)
            assert "Workers: 3 of 4 busy globally · 1 here" in answer, answer
            assert "Worker 1 — Task #3 [vendor · model] [Order messages]" in answer, answer
            assert "Worker 2 — Task #8 [vendor · model] [Add tests]" in answer, answer
            assert "Worker 3 — another assembly" in answer and "Free slots: 1" in answer
            assert "private" not in answer and "Hidden work" not in answer
        print("Telegram concurrent worker numbering and chat isolation OK")
    finally:
        proc.terminate()
        proc.wait(timeout=5)
