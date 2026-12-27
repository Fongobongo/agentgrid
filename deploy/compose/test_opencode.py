"""OpenCode routing tests without Docker or provider calls."""
from io import BytesIO
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch, Mock

bridge = runpy.run_path(str(Path(__file__).with_name("opencode")))


class OpenCode(unittest.TestCase):
    def route(self, status, service="/host/service.json"):
        config = dict(project="grid", state="/state", service=service, dns="1.1.1.1")
        with patch("pathlib.Path.cwd", return_value=Path("/state/tmp/request")), \
                patch("sys.stdin") as stdin, patch("subprocess.run") as run:
            stdin.buffer = BytesIO(b"complete prompt")
            run.side_effect = [Mock(returncode=status), Mock(returncode=0)]
            bridge["launch"](["run", "--archived"], config)
            for call in run.call_args_list:
                self.assertEqual(call.kwargs["input"], b"complete prompt")
            return [call.args[0] for call in run.call_args_list]

    def test_no_retry_after_model_response(self):
        for status in (0, 1, 137):
            host, = self.route(status)
            self.assertIn("--network=host", host)
            self.assertIn("--rm", host)
            self.assertNotIn("--standalone", host)

    def test_unavailable_or_missing_service(self):
        for status in (78, 125):
            _, fallback = self.route(status)
            self.assertIn("--standalone", fallback)
            self.assertIn("--network=bridge", fallback)
            self.assertNotIn("service.json", " ".join(fallback))

    def test_disabled(self):
        fallback, = self.route(0, "")
        self.assertIn("--standalone", fallback)

    def test_no_credentials_to_remote_server(self):
        path = Mock()
        path.read_text.return_value = '{"url":"http://example.org:8080","password":"example"}'
        with self.assertRaises(ValueError):
            bridge["host_server"](path)
