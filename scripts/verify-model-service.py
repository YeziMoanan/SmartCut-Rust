"""Check discovery, a synthetic probe and a complete edit through the real SmartCut CLI."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


SENTENCES = ["先检查电源。", "嗯，那个。", "测量之前必须把旋钮调到电压档。", "讲完了。"]
FIXTURE_MODEL = "studio/team-chat:latest"


def verify(cli, provider, endpoint, model, *, fixture=False):
    with tempfile.TemporaryDirectory(prefix="SmartCut 模型接入 ") as temp:
        root = Path(temp)
        env = dict(os.environ, SMARTCUT_DATABASE=str(root / "state.db"))
        if fixture:
            env["SMARTCUT_RANK_API_KEY"] = "synthetic-service-key"
        elif provider in ("ollama", "lmstudio"):
            env.pop("SMARTCUT_RANK_API_KEY", None)

        def call(*args, succeeds=True):
            result = subprocess.run([str(cli), *args, "--json"], env=env, capture_output=True, timeout=300)
            body = json.loads(result.stdout.decode("utf-8").splitlines()[-1])
            assert (result.returncode == 0) == succeeds, body
            assert body["ok"] == succeeds, body
            assert b"synthetic-service-key" not in result.stdout + result.stderr
            return body

        service = ["--provider", provider, "--endpoint", endpoint]
        found = call("model-service", "--action", "list", *service)
        assert model in found["models"], found
        trial = call("model-service", "--action", "test", *service, "--model", model)
        assert trial["model"] == model, trial
        speech = [dict(startMs=i * 1000, endMs=(i + 1) * 1000) for i in range(len(SENTENCES))]
        ranking = dict(provider=provider, endpoint=endpoint, model=model, consent=False,
                       segments=[dict(id=i, text=s) for i, s in enumerate(SENTENCES)])
        request = dict(durationMs=4000, targetPercent=50, speech=speech, ranking=ranking)
        path = root / "request.json"

        def suggest(succeeds):
            path.write_text(json.dumps(request, ensure_ascii=False), encoding="utf-8")
            return call("suggest-plan", "--request", str(path), "--python", "smartcut-missing-python.exe", succeeds=succeeds)

        suggest(False)
        ranking["consent"] = True
        result = suggest(True)
        ranked = result["ranking"]
        assert ranked["model"] == model and sorted(ranked["rankedIds"]) == list(range(len(speech))), ranked
        assert [r["id"] for r in ranked["reasons"]] == ranked["rankedIds"]
        keep = result["suggestion"]["keep"]
        assert keep and all(0 <= row["startMs"] < row["endMs"] <= 4000 for row in keep), keep
        if fixture:
            assert keep == [speech[0], speech[2]], keep
        print(f"{provider} · {model}: found, tested and ranked {len(speech)} sentences; kept {keep}")


class ChatFixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_json(self, code, data):
        raw = json.dumps(data).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def authorized(self):
        return self.headers.get("Authorization") == "Bearer synthetic-service-key"

    def do_GET(self):
        self.server.seen.append("list")
        if self.path != "/tenant/v1/models" or not self.authorized():
            return self.send_json(401, {})
        self.send_json(200, {"data": [{"id": FIXTURE_MODEL}]})

    def do_POST(self):
        size = int(self.headers["Content-Length"])
        payload = json.loads(self.rfile.read(size))
        if self.path != "/tenant/v1/chat/completions" or payload.get("model") != FIXTURE_MODEL or not self.authorized():
            return self.send_json(400, {})
        prompt = json.dumps(payload["messages"], ensure_ascii=False)
        actual = all(sentence in prompt for sentence in SENTENCES)
        self.server.seen.append("rank" if actual else "probe")
        labels = ["B", "D", "A", "C"] if actual else ["A"]
        answer = {"labels": [{"id": i, "label": label} for i, label in enumerate(labels)]}
        self.send_json(200, {"choices": [{"message": {"content": json.dumps(answer)}}]})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--endpoint", help="Test an existing local model service using only the four synthetic sentences.")
    parser.add_argument("--provider", default="ollama", choices=["ollama", "lmstudio"])
    parser.add_argument("--model")
    parser.add_argument("--desktop-checks", type=Path, help="Also check the WPF named-pipe path with the fixture.")
    args = parser.parse_args()
    if args.endpoint or args.model:
        if not (args.endpoint and args.model):
            parser.error("Specify both --endpoint and --model")
        return verify(args.cli.resolve(), args.provider, args.endpoint, args.model)
    with ThreadingHTTPServer(("127.0.0.1", 0), ChatFixture) as server:
        server.seen = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            verify(args.cli.resolve(), "openai", f"http://127.0.0.1:{server.server_port}/tenant/v1", FIXTURE_MODEL, fixture=True)
            assert server.seen == ["list", "probe", "rank"], server.seen
            if args.desktop_checks:
                server.seen.clear()
                endpoint = f"http://127.0.0.1:{server.server_port}/tenant/v1"
                subprocess.run(["dotnet", args.desktop_checks.resolve(), "service", args.cli.resolve(), endpoint],
                               check=True, timeout=120)
                assert server.seen == ["list", "probe", "rank"], server.seen
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
