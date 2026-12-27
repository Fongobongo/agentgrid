"""Blocked assembly, scoped callbacks and a free-form reply against local mocks."""
import json
import queue
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

updates = queue.Queue()
messages = queue.Queue()
decisions = []
resumed = threading.Event()
run = "wfr-recovery"
task = "44000000-1111-2222-3333-444444444444"


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        data = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        response = {"ok": True, "result": True}
        status = 200
        if self.path.endswith("/getUpdates"):
            try:
                response["result"] = [updates.get(timeout=0.1)]
            except queue.Empty:
                response["result"] = []
        elif self.path.endswith("/sendMessage"):
            messages.put(data)
        elif self.path == "/v1/assembly-series/reports":
            response = {"active": [], "reports": []}
        elif self.path.endswith("/recovery"):
            assert data["chat"] == 42 and data["task"] == task
            if resumed.is_set():
                status = 409
            elif data["action"] == "options":
                response = {"eligible": True, "alternative": "test/model"}
            else:
                decisions.append(data)
                resumed.set()
                response = {"resumed": True}
        elif self.path.startswith("/v1/workflow-runs/"):
            state = "succeeded" if resumed.is_set() else "blocked"
            response = {"run": {"status": state, "assembly": True, "repository": "test"},
                        "steps": [{"step_id": "w5", "role": "worker", "status": state,
                                   "task_id": task, "error_code": "merge_conflict:01234567:test.rs",
                                   "prompt": "Task: Merge tests\nprivate-example"}]}
        elif self.path == "/v1/tasks":
            assert data["fallback_role"] == "front"
            response = {"id": "diagnosis"}
        elif self.path == "/v1/tasks/diagnosis":
            response = {"status": "succeeded"}
        elif self.path.startswith("/v1/tasks/diagnosis/events"):
            response = [{"type": "result", "payload": {"text": "fix"}, "ingest_id": 1}]
        elif self.path.endswith("/history"):
            response = {"seq": 1}
        elif self.path.startswith("/v1/tasks/"):
            response = [] if "/events" in self.path else {}
        self.send_response(status)
        self.end_headers()
        self.wfile.write(json.dumps(response).encode())

    do_POST = do_GET


def expect(needle):
    until = time.monotonic() + 10
    while time.monotonic() < until:
        data = messages.get(timeout=10)
        assert "private-example" not in data["text"], data
        if needle in data["text"]:
            return data
    raise AssertionError(needle)


def tap(key, index, chat=42):
    updates.put({"update_id": index, "callback_query": {"id": str(index),
                 "data": key, "message": {"chat": {"id": chat}}}})


with ThreadingHTTPServer(("127.0.0.1", 0), Mock) as server, tempfile.TemporaryDirectory() as home:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    (Path(home) / f"pending-{run}.json").write_text(json.dumps(
        {"chat": 42, "conversation": "conv", "run": run}))
    proc = subprocess.Popen([sys.argv[1], "run", "--control-plane", url, "--token", "dummy",
                             "--telegram", "mock"], env={
        "HOME": home, "AGENTGRID_GATEWAY_ADMINS": "42,43", "AGENTGRID_TELEGRAM_API": url,
        "AGENTGRID_GATEWAY_TOKEN_FILE": str(Path(home) / "gateway.token")})
    try:
        expect("blocked")
        menu = expect("Recovery ·")
        buttons = {b["text"]: b["callback_data"]
                   for row in menu["reply_markup"]["inline_keyboard"] for b in row}
        assert len(buttons) == 8 and all(len(b) <= 64 for b in buttons.values())
        tap(buttons["Retry affected step"], 1, chat=43)
        expect("unavailable")
        tap(buttons["Cancel assembly"], 2)
        expect("Cancel assembly")
        tap(buttons["Keep paused"], 3)
        expect("No changes")
        assert not decisions
        tap(buttons["Provide instructions"], 4)
        prompt = expect("Recovery ID")
        updates.put({"update_id": 5, "message": {"message_id": 6, "chat": {"id": 42},
                     "text": "Keep both transition tests", "reply_to_message": {
                         "from": {"is_bot": True}, "text": prompt["text"]}}})
        expect("Resuming")
        expect("succeeded")
        tap(buttons["Retry affected step"], 6)
        expect("unavailable")
        assert len(decisions) == 1 and "Keep both transition tests" in decisions[0]["guidance"]
        print("Telegram recovery, chat isolation, cancellation confirmation and stale click OK")
    finally:
        proc.terminate()
        proc.wait(timeout=5)
