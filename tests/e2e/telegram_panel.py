"""Local Telegram and cloudflared doubles for the gateway's panel commands."""
import json
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

requests = [(77, "/panel"), (42, "/panel"), (42, "/cp@KRIBot"), (42, "/panel")]
answers = []
lookups = []
done = threading.Event()


class Mock(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        code = 200
        data = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))) or b"{}")
        response = {"ok": True, "result": True}
        if self.path.endswith("/getUpdates"):
            time.sleep(0.05)
            offset = data.get("offset", 0)
            response["result"] = []
            if offset < len(requests) and offset <= len(answers) + 1:
                chat, text = requests[offset]
                response["result"].append({"update_id": offset, "message": {
                    "message_id": offset + 1, "chat": {"id": chat, "type": "private"},
                    "from": {"id": chat}, "text": text}})
        elif self.path.endswith("/sendMessage"):
            answers.append((data["chat_id"], data["text"]))
            if len(answers) >= 3:
                done.set()
        elif self.path in ("/ready", "/quicktunnel"):
            assert "Authorization" not in self.headers
            lookups.append(self.path)
            if len(answers) >= 2:
                code = 503
            response = {"hostname": f"panel-{len(answers)}.trycloudflare.com"}
        elif self.path.endswith("/assembly-series/reports"):
            response = {"active": [], "reports": []}
        else:
            raise AssertionError(self.path)
        self.send_response(code)
        self.end_headers()
        try:
            self.wfile.write(json.dumps(response).encode())
        except BrokenPipeError:
            if not done.is_set():
                raise

    do_POST = do_GET


with ThreadingHTTPServer(("127.0.0.1", 0), Mock) as server, tempfile.TemporaryDirectory() as home:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    proc = subprocess.Popen([sys.argv[1], "run", "--control-plane", url, "--token", "dummy",
                             "--telegram", "mock"], env={
        "HOME": home, "AGENTGRID_GATEWAY_ADMINS": "42", "AGENTGRID_TELEGRAM_API": url,
        "AGENTGRID_TUNNEL_METRICS_PORT": str(server.server_port)})
    try:
        assert done.wait(10), (answers, lookups)
        assert [chat for chat, _ in answers] == [42, 42, 42]
        for i in range(2):
            assert f"https://panel-{i}.trycloudflare.com" in answers[i][1]
        assert "https://" not in answers[2][1] and "недоступен" in answers[2][1]
        assert lookups == ["/ready", "/quicktunnel"] * 2 + ["/ready"]
        print("Telegram panel access, hostname rotation and outage OK")
    finally:
        proc.terminate()
        proc.wait(timeout=5)
        server.shutdown()
