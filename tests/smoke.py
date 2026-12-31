"""Run the built CLI against an isolated fake router and model server."""

import json
import os
import subprocess
import sys
import threading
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
    def server(router):
        s = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
        s.is_router = router
        threading.Thread(target=s.serve_forever, daemon=True).start()
        stack.callback(s.shutdown)
        return f"http://127.0.0.1:{s.server_port}"

    settings = dict(os.environ, SMI_ROUTER_URL=server(True), SMI_LOCAL_URL=server(False),
                    SMI_INSTANCE_TOKEN="fake-token", SMI_RATE="3600000000", SMI_MODEL="m",
                    HTTP_PROXY="http://127.0.0.1:1", ALL_PROXY="http://127.0.0.1:1", NO_PROXY="")
    for rate in ["0", "-1", "1.1", "3600000001"]:
        bad = subprocess.run(sys.argv[1:], env={**settings, "SMI_RATE": rate}, timeout=3, capture_output=True)
        assert bad.returncode == 2 and b"SMI_RATE" in bad.stderr, bad
    proc = subprocess.Popen(sys.argv[1:], env=settings)
    try:
        assert done.wait(10), "timed out waiting for agent"
        if errors:
            raise errors[0]
        assert local_calls == [jobs[i][0] for i in (0, 3, 4, 5, 6)]
        assert len(results) == len(jobs)
    finally:
        proc.terminate()
        proc.wait(timeout=3)
print("PASS: idle, 7 jobs, 5 local calls, 4 invalid startup rates")
