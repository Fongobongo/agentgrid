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


def replay(binary, mode, retry=False, status=False, missing=False):
    text = "Делай всё по очереди с комитетами и пушами"
    if status:
        text = "Что дальше?"
    manual = ["old/name.md"] if missing else []
    scan = {"paths": ["strategy/sprint.md", "release/NEXT.txt"], "missing": manual, "truncated": False}
    reports = []
    warning = ("Коммит и пуш сейчас невозможны: git-директория только на чтение "
               "и remote не настроен, правки останутся uncommitted.")
    history, tasks, assemblies = [], [], []
    done, resumed, ack = threading.Event(), threading.Event(), threading.Event()
    series, deliveries, acknowledgements = [], [], []
    current = {"id": "test-series", "run_id": "run-1", "position": 1,
               "total": 2, "status": "running"}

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
                # A fresh process polls from offset zero, even if an old long poll is in flight.
                if json.loads(data)["offset"] > 5:
                    response["result"] = []
                else:
                    response["result"] = [{"update_id": 5, "message": message}]
            elif path.endswith("/sendMessage"):
                body = json.loads(data)
                if body["text"] == "checkpoint":
                    deliveries.append(body["chat_id"])
                    response["ok"] = not retry or len(deliveries) > 1
                elif "test-series" in body["text"] or len(history) == 2:
                    done.set()
            elif path.endswith("/assembly-series"):
                if self.command == "POST":
                    series.append(json.loads(data))
                response = current if series else None
            elif path.endswith("/assembly-series/reports"):
                response = {"active": [], "reports": []}
                if resumed.is_set() and not ack.is_set():
                    response["reports"] = [
                        {"chat_id": 42, "run_id": "run-1", "text": "checkpoint"},
                        {"chat_id": 99, "run_id": "other", "text": "checkpoint"},
                    ]
            elif path.endswith("/ack"):
                acknowledgements.append((path, len(deliveries)))
                ack.set()
            elif path.endswith("/chat/42"):
                response = {"conversation_id": "c"}
            elif path.endswith("/conversations/c"):
                response = {"repository": "demo", "adapter": "dsh"}
            elif path.endswith("/history"):
                history.append(json.loads(data))
                response = {"seq": 31 + len(history)}
            elif path.endswith("/messages"):
                response = {"items": [{"seq": 31, "role": "assistant", "created_at": "",
                                       "content": "В docs/PLAN.md остались пункты 1 и 2. " + warning}]}
            elif path.endswith("/model-catalog"):
                response = {"items": []}
            elif path.endswith("/models"):
                response = {"effective": {}}
            elif path.endswith("/projects/demo/plans"):
                response = {"revision": "repo:1", "manual": manual, "scan": None}
                if self.command == "PUT":
                    reports.append(json.loads(data))
                    response.update(scan=scan)
            elif path.endswith("/push-mode"):
                response = mode
            elif path.endswith("/tasks"):
                tasks.append(json.loads(data))
                response = {"id": "t"}
            elif path.endswith("/tasks/t"):
                response = {"status": "succeeded"}
            elif path.endswith("/events"):
                result = ("Не могу создать /agentgrid-git/index.lock. Read-only file system."
                          if len(tasks) == 2 else 'SUFFICIENT: {"items":["first","second"]}')
                response = []
                if len(tasks) == 1:
                    result = "strategy/sprint.md §1.1 — проверить откат при ошибке"
                    response.append({"ingest_id": 1, "attempt_id": "a", "type": "status",
                                     "payload": {"kind": "project_plans", "scan": scan}})
                elif status:
                    result = "ANSWER: Можно проверить откат при ошибке. " + warning
                response.append({"ingest_id": 2, "attempt_id": "a", "type": "result",
                                 "payload": {"text": result}})
            elif path.endswith("/assembly"):
                assemblies.append(json.loads(data))
                response = {"id": f"run-{len(assemblies)}"}
            elif path.endswith("/projection"):
                response = {"steps": [{"role": "verifier", "verdict": "succeeded",
                                       "commit_sha": "a" * 40, "publication": {
                                           "repository": "test/demo", "sha": "a" * 40,
                                           "branch": "master", "status": "pushed"}}]}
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
                if not path.endswith("/getUpdates") and not done.is_set():
                    raise

        do_POST = do_GET
        do_PUT = do_GET

    with ThreadingHTTPServer(("127.0.0.1", 0), Mock) as server, tempfile.TemporaryDirectory() as home:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}"
        env = {"HOME": home, "AGENTGRID_GATEWAY_ADMINS": "42", "AGENTGRID_TELEGRAM_API": url}
        def launch():
            return subprocess.Popen([binary, "run", "--control-plane", url,
                                     "--token", "demo", "--telegram", "mock"], env=env)

        proc = launch()
        try:
            assert done.wait(10), (len(tasks), len(assemblies), len(history))
            assert history[0] == {"role": "user", "content": text}
            assert reports == [{"revision": "repo:1", "manual": manual, "scan": scan}]
            assert all(t["fallback_role"] == "front" for t in tasks)
            assert "docs/PLAN.md" not in tasks[0]["prompt"]
            if missing:
                assert not series and not assemblies and len(tasks) == 1
                assert "old/name.md" in tasks[0]["prompt"]
                assert all(path in history[1]["content"] for path in manual + scan["paths"])
                print("missing manual plan OK")
                return
            assert len(tasks) == (2 if status else 3)
            assert all(path in tasks[1]["prompt"] for path in scan["paths"])
            assert all("uncommitted" not in t["prompt"] for t in tasks)
            if status:
                assert not series and not assemblies
                assert "Read the current project plan" in tasks[0]["prompt"]
                assert "проверить откат при ошибке" in tasks[1]["prompt"]
                answer = history[1]["content"]
                assert "проверить откат" in answer and "основную ветку" in answer
                assert "uncommitted" not in answer and "невозможны" not in answer
                print("plan status OK")
                return
            if mode == "default":
                assert not assemblies and len(series) == 1
                item = series[0]
                assert (item["chat_id"], item["message_id"], item["conversation_id"]) == (42, 7, "c")
                assert item["goals"] == ["first", "second"]
                request = item["request"]
                assert request.get("base_commit") is None
                proc.terminate()
                proc.wait(timeout=5)
                done.clear()
                resumed.set()
                proc = launch()
                assert done.wait(10) and ack.wait(10)
                count = 2 if retry else 1
                assert deliveries == [42] * count
                assert acknowledgements == [("/v1/assembly-series/reports/run-1/ack", count)]
                assert len(series) == len(history) == 1 and len(tasks) == 3
            else:
                assert not series and len(assemblies) == 1
                assert history[1]["role"] == "assistant" and "index.lock" not in history[1]["content"]
                request = assemblies[0]
                assert all(item in request["goal"] for item in ["first", "second"])
            assert request["post_merge_review"] and request["auto_push"]
            print(mode, "retry" if retry else "normal", "OK")
        finally:
            proc.terminate()
            proc.wait(timeout=5)
            server.shutdown()


if __name__ == "__main__":
    gateway = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(
        os.getenv("CARGO_TARGET_DIR", "target")) / "debug" / "agentgrid-gateway"
    replay(gateway, "default", missing=True)
    replay(gateway, "default", status=True)
    for case in [("default", False), ("default", True), ("branch", False), ("off", False)]:
        replay(gateway, *case)
