"""A fake OpenAI-compatible /chat/completions for tests: echoes the last user message upper-cased, and answers judge
requests (system prompt starting "You grade") with a score of 1 when the output contains the expected output.

    python tests/mock_llm.py 8000      # then LLM_BASE_URL=http://<host>:8000
"""

import json
import re
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        msgs = body["messages"]
        last = msgs[-1]["content"]
        if msgs[0]["role"] == "system" and msgs[0]["content"].startswith("You grade"):
            out = re.search(r"OUTPUT:\n(.*?)(\n\nEXPECTED OUTPUT:\n(.*))?$", last, re.S)
            ok = out.group(3) is None or out.group(3).strip().lower() in out.group(1).lower()
            text = "```json\n" + json.dumps({"score": 1 if ok else 0, "reason": "matches" if ok else "differs"}) + "\n```"
        else:
            text = last.upper()
        reply = {"model": body.get("model", "mock"), "choices": [{"message": {"role": "assistant", "content": text}}],
                 "usage": {"prompt_tokens": 10, "completion_tokens": 5}}
        data = json.dumps(reply).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


HTTPServer(("0.0.0.0", int(sys.argv[1]) if len(sys.argv) > 1 else 8000), Handler).serve_forever()
