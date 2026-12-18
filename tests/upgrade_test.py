"""Upgrade check: data written by the last release must survive the move to this build on the same databases.

    python tests/upgrade_test.py before   # against the old server: a project, a prompt and a trace (key kept in a file)
    python tests/upgrade_test.py after    # against the new server, same Postgres and ClickHouse: all still there

KLEPSYDRA_HOST and KLEPSYDRA_ADMIN_TOKEN as for the e2e test. Uses only the API, no SDK, so it works with any release.
"""

import json
import os
import sys
import time
import urllib.request
import uuid
from datetime import datetime, timezone

HOST = os.environ.get("KLEPSYDRA_HOST", "http://localhost:3000")
STATE = os.environ.get("UPGRADE_STATE", "upgrade_state.json")


def call(method, path, body=None, key=None):
    req = urllib.request.Request(HOST + path, data=None if body is None else json.dumps(body).encode(), method=method,
                                 headers={"Authorization": "Bearer " + (key or os.environ["KLEPSYDRA_ADMIN_TOKEN"]),
                                          "Content-Type": "application/json"})
    return json.loads(urllib.request.urlopen(req).read() or b"null")


if sys.argv[1:] == ["before"]:
    key = call("POST", "/admin/projects", {"name": "upgrade"})["api_key"]
    call("POST", "/v1/prompts", {"name": "greet", "template": [{"role": "user", "content": "Hi {{name}}"}],
                                 "config": None, "labels": ["production"]}, key)
    trace = str(uuid.uuid4())
    now = datetime.now(timezone.utc).isoformat()
    call("POST", "/v1/ingest", {"spans": [{"id": trace, "trace_id": trace, "parent_id": None, "name": "before-upgrade",
                                           "kind": "generation", "model": "gpt-4o-mini", "input": "q", "output": "a",
                                           "start_time": now, "end_time": now, "input_tokens": 10, "output_tokens": 5}]}, key)
    for _ in range(20):  # ingestion is asynchronous
        if call("GET", "/v1/traces", key=key):
            break
        time.sleep(0.5)
    json.dump({"key": key, "trace": trace}, open(STATE, "w"))
    print("before: written")
elif sys.argv[1:] == ["after"]:
    s = json.load(open(STATE))
    traces = call("GET", "/v1/traces", key=s["key"])  # the old API key still works
    assert [t["trace_id"] for t in traces] == [s["trace"]], traces
    assert call("GET", f"/v1/traces/{s['trace']}", key=s["key"]), "trace spans lost"
    assert call("GET", "/v1/prompts/greet?label=production", key=s["key"])["version"] == 1
    print("after: all data still there")
else:
    sys.exit(__doc__)
