"""Run the built CLI against an isolated fake router and model server."""

import json
import os
import subprocess
import sys
import threading
import tempfile
from pathlib import Path
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

base = {"model": "m", "messages": [{"role": "user", "content": "hello"}]}
completion = {"choices": [{"message": {"role": "assistant", "content": "hi"}}]}
jobs = [
    (base, 200),
    ({**base, "stream": True}, 400),
    ({**base, "model": "another-model"}, 400),
    ({**base, "n": 1}, 502),
    ({**base, "temperature": 1}, 502),
    ({**base, "top_p": 1}, 502),
    (base, 200),
]
done = threading.Event()
errors = []
local_calls = []
results = []
polls = 0


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body=b"", **headers):
        self.send_response(status)
        for key, val in headers.items():
            self.send_header(key, val)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        assert self.headers.get("Authorization") is None
        if self.server.is_router:
            if self.path == "/healthz":
                return self.reply(200, b"ok")
            if self.path != "/api/models/wanted":
                return self.reply(404, b"{}")
            return self.reply(200, b'{"models":["m"]}', Content_Type="application/json")
        if self.server.ollama:
            if self.path != "/api/tags":
                return self.reply(404, b"{}")
            models = self.server.models
            return self.reply(200, json.dumps({"models":[{"name": model} for model in models]}).encode(),
                              Content_Type="application/json")
        if self.path != "/v1/models":
            return self.reply(404, b"{}")
        return self.reply(200, json.dumps({"data":[{"id": model} for model in self.server.models]}).encode(),
                          Content_Type="application/json")

    def do_POST(self):
        global polls
        try:
            obj = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if self.server.is_router:
                assert self.headers["Authorization"] == "Bearer fake-token"
                if self.path == "/agent/poll":
                    assert obj == {"model": "m", "rate": 3600000000}
                    polls += 1
                    if polls == 1 or len(results) == len(jobs):
                        return self.reply(204)
                    assert polls == len(results) + 2, "overlapping polls"
                    return self.reply(200, json.dumps({"id": str(len(results)), "body": jobs[len(results)][0]}).encode())
                assert self.path == "/agent/result"
                idx = len(results)
                assert obj["id"] == str(idx) and obj["status"] == jobs[idx][1], obj
                assert obj["body"] == completion if obj["status"] == 200 else "error" in obj["body"]
                results.append(obj)
                self.reply(204)
                if len(results) == len(jobs):
                    done.set()
            elif self.server.ollama:
                assert self.path == "/api/chat"
                assert self.headers.get("Authorization") is None
                assert obj == {"model":"m","messages":base["messages"],"stream":False}
                local_calls.append(obj)
                self.reply(200, b'{"message":{"content":"hi"},"done":true}')
            else:
                assert self.path == "/v1/chat/completions"
                assert self.headers.get("Authorization") is None
                local_calls.append(obj)
                if "n" in obj:
                    return self.reply(307, Location="/not-allowed")
                if "temperature" in obj:
                    return self.reply(200, b'{"x":"' + b"x" * 1048576 + b'"}')
                if "top_p" in obj:
                    return self.reply(200, b"not valid JSON")
                self.reply(200, json.dumps(completion).encode())
        except BaseException as exc:
            errors.append(exc)
            done.set()


with ExitStack() as stack:
    def server(router, *, ollama=False, models=None):
        s = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
        s.is_router = router
        s.ollama = ollama
        s.models = models or ["m"]
        threading.Thread(target=s.serve_forever, daemon=True).start()
        stack.callback(s.shutdown)
        return f"http://127.0.0.1:{s.server_port}"

    catalog = server(True)
    config = Path(stack.enter_context(tempfile.TemporaryDirectory())) / "instance.json"
    clean = {k:v for k,v in os.environ.items() if not k.startswith("SMI_")}
    saved = dict(clean, SMI_CONFIG_FILE=str(config))
    settings = dict(saved, SMI_ROUTER_URL=server(True), SMI_LOCAL_URL=server(False),
                    SMI_WANTED_MODELS_URL=catalog + "/api/models/wanted",
                    SMI_INSTANCE_TOKEN="fake-token", SMI_RATE="3600000000", SMI_MODEL="m",
                    HTTP_PROXY="http://127.0.0.1:1", ALL_PROXY="http://127.0.0.1:1", NO_PROXY="")
    for rate in ["0", "-1", "1.1", "3600000001"]:
        bad = subprocess.run(sys.argv[1:], env={**settings, "SMI_RATE": rate}, timeout=3, capture_output=True)
        assert bad.returncode == 2 and b"SMI_RATE" in bad.stderr, bad
    def cli(*args, input=None, env=saved):
        return subprocess.run([*sys.argv[1:], *args], input=input, env=env, text=True,
                              capture_output=True, timeout=5)

    assert "smi-agent install" in cli().stderr
    answers = "\n".join([settings[key] for key in ("SMI_INSTANCE_TOKEN", "SMI_ROUTER_URL",
                        "SMI_WANTED_MODELS_URL", "SMI_RATE", "SMI_LOCAL_URL", "SMI_MODEL")]) + "\n"
    installed = cli("install", input=answers)
    assert installed.returncode == 0 and "fake-token" not in installed.stdout + installed.stderr
    if os.name == "posix":
        assert config.stat().st_mode & 0o077 == 0
    original = config.read_bytes()
    assert cli("install").returncode == 2
    assert cli("install", "--force", input=answers.replace("3600000000", "0")).returncode == 2
    assert config.read_bytes() == original
    assert cli("install", "--force", input=answers).returncode == 0
    assert cli("test", env=dict(saved, SMI_ROUTER_URL=catalog)).returncode == 2
    assert cli("test", env=dict(saved, SMI_MODEL="missing")).returncode == 2
    assert cli("test").returncode == 0
    stats = cli("stats")
    assert stats.returncode == 0 and "Available models: 1" in stats.stdout and "  m" in stats.stdout
    assert polls == 0 and local_calls == []
    proc = subprocess.Popen(sys.argv[1:], env=saved)
    try:
        assert done.wait(10), "timed out waiting for agent"
        if errors:
            raise errors[0]
        assert local_calls == [jobs[i][0] for i in (0, 3, 4, 5, 6)]
        assert len(results) == len(jobs)
    finally:
        proc.terminate()
        proc.wait(timeout=3)

    jobs = [(base, 200)]
    polls = 0
    results = []
    local_calls = []
    done = threading.Event()
    ollama_router = server(True)
    ollama_local = server(False, ollama=True)
    ollama_settings = dict(settings, SMI_ROUTER_URL=ollama_router, SMI_LOCAL_URL=ollama_local)
    ollama_settings.pop("SMI_MODEL")
    proc = subprocess.Popen(sys.argv[1:], env=ollama_settings, stderr=subprocess.PIPE)
    try:
        assert done.wait(10), "timed out waiting for Ollama agent"
        assert len(results) == 1 and results[0]["body"] == completion
        assert local_calls == [{"model":"m","messages":base["messages"],"stream":False}]
    finally:
        proc.terminate()
        proc.wait(timeout=3)

    polls = 0
    results = []
    local_calls = []
    done = threading.Event()
    missing_local = server(False, models=["other"])
    missing_settings = dict(settings, SMI_LOCAL_URL=missing_local)
    missing_settings.pop("SMI_MODEL")
    missing = subprocess.run(sys.argv[1:], env=missing_settings, timeout=5, capture_output=True)
    assert missing.returncode == 2
    assert b"wanted: m" in missing.stderr and b"available: other" in missing.stderr, missing.stderr
print("PASS: OpenAI-compatible, Ollama, missing model, and startup rate validation")
