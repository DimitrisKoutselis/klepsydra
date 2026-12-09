"""Stand-in for the Entra ID token endpoint, for tests/auth_test.py only.

The test passes code = "<nonce>|<email>|<tenant>"; the mock answers with an id_token carrying those claims.
"""

import base64
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs


def b64(d):
    return base64.urlsafe_b64encode(json.dumps(d).encode()).rstrip(b"=").decode()


class H(BaseHTTPRequestHandler):
    def do_POST(self):
        form = {k: v[0] for k, v in parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode()).items()}
        nonce, email, tenant = form["code"].split("|")
        claims = {"aud": form["client_id"], "tid": tenant, "nonce": nonce, "exp": int(time.time()) + 600,
                  "preferred_username": email}
        body = json.dumps({"id_token": f"{b64({'alg': 'none'})}.{b64(claims)}.sig"}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)


HTTPServer(("0.0.0.0", int(sys.argv[1]) if len(sys.argv) > 1 else 8000), H).serve_forever()
