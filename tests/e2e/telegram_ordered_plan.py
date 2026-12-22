"""Run against a built gateway with local HTTP doubles for Telegram and AgentGrid."""

import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse


def replay(binary, mode, publication, expected_runs):
    text = "Делай всё по очереди с комитетами и пушами"
    history, tasks, assemblies, updates = [], [], [], []
    done = threading.Event()

    class Mock(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            path = urlparse(self.path).path
            data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            response = {"ok": True, "result": True}
            if path.endswith("/getUpdates"):
                time.sleep(0.05)
                message = {"chat": {"id": 42, "type": "private"}, "from": {"id": 42},
                           "message_id": 7, "text": text}
                response["result"] = [] if updates else [{"update_id": 5, "message": message}]
                updates.append(True)
            elif path.endswith("/sendMessage"):
                if len(history) == 2:
                    done.set()
            elif path.endswith("/chat/42"):
                response = {"conversation_id": "c"}
            elif path.endswith("/conversations/c"):
                response = {"repository": "demo", "adapter": "dsh"}
            elif path.endswith("/history"):
                history.append(json.loads(data))
                response = {"seq": 31 + len(history)}
            elif path.endswith("/messages"):
                response = {"items": [{"seq": 31, "role": "assistant", "created_at": "",
                                       "content": "В docs/PLAN.md остались пункты 1 и 2."}]}
            elif path.endswith("/model-catalog"):
                response = {"items": []}
            elif path.endswith("/models"):
                response = {"effective": {}}
            elif path.endswith("/push-mode"):
                response = mode
            elif path.endswith("/tasks"):
                tasks.append(json.loads(data))
                response = {"id": "t"}
            elif path.endswith("/tasks/t"):
                response = {"status": "succeeded"}
            elif path.endswith("/events"):
                result = ("Не могу создать /agentgrid-git/index.lock. Read-only file system."
                          if len(tasks) == 1 else 'SUFFICIENT: {"items":["first","second"]}')
                response = [{"ingest_id": 1, "attempt_id": "a", "type": "result",
                             "payload": {"text": result}}]
            elif path.endswith("/assembly"):
                assemblies.append(json.loads(data))
                response = {"id": f"run-{len(assemblies)}"}
            elif path.endswith("/projection"):
                response = {"steps": [{"role": "verifier", "verdict": "succeeded",
                                       "commit_sha": "a" * 40, "publication": {
                                           "repository": "test/demo", "sha": "a" * 40,
                                           "branch": "master", "status": publication}}]}
            elif "/workflow-runs/" in path:
                response = {"run": {"status": "succeeded"}}
            payload = json.dumps(response).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            try:
                self.wfile.write(payload)
            except (BrokenPipeError, ConnectionResetError):
                if not done.is_set():
                    raise

        do_POST = do_GET

    with ThreadingHTTPServer(("127.0.0.1", 0), Mock) as server, tempfile.TemporaryDirectory() as home:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}"
        env = {"HOME": home, "AGENTGRID_GATEWAY_ADMINS": "42", "AGENTGRID_TELEGRAM_API": url}
        proc = subprocess.Popen([binary, "run", "--control-plane", url,
                                 "--token", "demo", "--telegram", "mock"], env=env)
        try:
            assert done.wait(10), (len(tasks), len(assemblies), len(history))
            assert history[0] == {"role": "user", "content": text}
            assert history[1]["role"] == "assistant" and "index.lock" not in history[1]["content"]
            assert len(tasks) == 2 and all(t["fallback_role"] == "front" for t in tasks)
            assert all("docs/PLAN.md" in t["prompt"] for t in tasks)
            assert len(assemblies) == expected_runs
            assert all(a["post_merge_review"] and a["auto_push"] for a in assemblies)
            if mode == "default":
                assert [a["goal"] for a in assemblies] == ["first", "second"][:expected_runs]
                assert assemblies[0].get("base_commit") is None
                if expected_runs == 2:
                    assert assemblies[1]["base_commit"] == "a" * 40
                if publication == "failed":
                    assert "Следующий пункт не запущен" in history[1]["content"]
            else:
                assert all(item in assemblies[0]["goal"] for item in ["first", "second"])
            print(mode, publication, expected_runs, "OK")
        finally:
            proc.terminate()
            proc.wait(timeout=5)
            server.shutdown()


if __name__ == "__main__":
    gateway = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(
        os.getenv("CARGO_TARGET_DIR", "target")) / "debug" / "agentgrid-gateway"
    for case in [("default", "pushed", 2), ("default", "failed", 1),
                 ("branch", "pushed", 1), ("off", "disabled", 1)]:
        replay(gateway, *case)
