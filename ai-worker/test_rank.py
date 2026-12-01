import json
import os
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import patch

from pathlib import Path
from rank import ASSISTANT, assistant_suffix, rank_remote


class LocalTemplateTests(unittest.TestCase):
    def test_publisher_templates_choose_non_thinking_generation_prompt(self):
        template = "<|im_start|> … <|im_end|>"
        q3 = {"general.architecture": "qwen3", "tokenizer.chat_template": template}
        self.assertEqual(assistant_suffix(q3, Path("Qwen3-4B-Instruct-2507-Q4_K_M.gguf")), ASSISTANT)
        for size in (8, 14):
            file = Path(f"Qwen3-{size}B-Q4_K_M.gguf")
            with self.assertRaises(ValueError): assistant_suffix(q3, file)
            self.assertEqual(assistant_suffix({**q3, "tokenizer.chat_template": template+" enable_thinking"}, file),
                             ASSISTANT+"<think>\n\n</think>\n\n")
        with self.assertRaises(ValueError): assistant_suffix(q3, Path("unsupported.gguf"))


class RemoteRankingTests(unittest.TestCase):
    def setUp(self):
        self.requests = []
        self.mode = "ok"

        class Handler(BaseHTTPRequestHandler):
            def do_POST(handler):
                payload = json.loads(handler.rfile.read(int(handler.headers["Content-Length"])))
                self.requests.append((handler.path, handler.headers, payload))
                if self.mode == "redirect":
                    handler.send_response(307)
                    handler.send_header("Location", "/unexpected")
                    handler.end_headers()
                    return
                if self.mode == "auth":
                    handler.send_error(401, "private-server-message")
                    return
                answer = json.dumps({"labels": [{"id": 0, "label": "D"}, {"id": 1 if self.mode == "ok" else 0, "label": "A"}]})
                if handler.path == "/claude":
                    response = {"content": [{"type": "text", "text": answer}]}
                elif handler.path.startswith("/gemini"):
                    response = {"candidates": [{"content": {"parts": [{"text": answer}]}}]}
                else:
                    response = {"choices": [{"message": {"content": answer}}]}
                handler.send_response(200)
                handler.end_headers()
                handler.wfile.write(json.dumps(response).encode())

            def log_message(self, *args):
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.url = f"http://127.0.0.1:{self.server.server_port}/"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def rank(self, provider, **overrides):
        path = provider + ("/{model}" if provider == "gemini" else "")
        config = dict(provider=provider, endpoint=self.url + path, model="test", consent=True)
        return rank_remote(config | overrides, [(0, "填充"), (1, "关键结论")])

    def test_provider_contracts_use_headers_and_reorder_only_known_ids(self):
        with patch.dict(os.environ, SMARTCUT_RANK_API_KEY="fixture"):
            for provider in ("openai", "claude", "gemini"):
                with self.subTest(provider=provider):
                    self.assertEqual(self.rank(provider)["rankedIds"], [1, 0])
                    path, headers, payload = self.requests[-1]
                    self.assertNotIn("fixture", path)
                    self.assertNotIn("fixture", json.dumps(payload))
                    if provider == "gemini":
                        self.assertEqual(path, "/gemini/test")
                        self.assertEqual(headers["x-goog-api-key"], "fixture")
                        text = payload["contents"][0]["parts"][0]["text"]
                    else:
                        text = payload["messages"][0]["content"]
                        self.assertEqual(payload["model"], "test")
                        if provider == "openai":
                            self.assertEqual(headers["Authorization"], "Bearer fixture")
                        else:
                            self.assertEqual(headers["x-api-key"], "fixture")
                            self.assertEqual(headers["anthropic-version"], "2023-06-01")
                    self.assertIn("关键结论", text)

    def test_validation_and_consent_prevent_requests(self):
        for invalid in (dict(consent=False), dict(endpoint="http://example.com"),
                        dict(endpoint=self.url + "?key=secret"), dict(endpoint="https://a:b@example.org")):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                self.rank("openai", **invalid)
        self.assertFalse(self.requests)

    def test_redacted_errors_and_no_redirects_or_foreign_ids(self):
        for mode, message in (("invalid", "无效"), ("redirect", "HTTP 307"), ("auth", "HTTP 401")):
            self.mode = mode
            with self.subTest(mode=mode), self.assertRaisesRegex(ValueError, message) as problem:
                self.rank("openai")
            self.assertNotIn("private-server-message", str(problem.exception))
        self.assertEqual(len(self.requests), 3)
