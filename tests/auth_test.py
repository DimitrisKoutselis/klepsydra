"""Sign-in and access checks for the ONE method the running server uses (KLEPSYDRA_AUTH_METHOD); run it once per method.
SMTP points at Mailpit (password and otp) and AZURE_AUTHORITY at tests/mock_azure.py (azure). See README, "Test".

    KLEPSYDRA_HOST=... KLEPSYDRA_ADMIN_TOKEN=... KLEPSYDRA_ADMIN_EMAIL=... KLEPSYDRA_ADMIN_PASSWORD=... \
    AZURE_TENANT_ID=... MAILPIT=http://127.0.0.1:8025 python tests/auth_test.py
"""

import http.client
import json
import os
import re
import urllib.request
from urllib.parse import parse_qs, quote, urlparse
from uuid import uuid4

HOST = urlparse(os.environ.get("KLEPSYDRA_HOST", "http://127.0.0.1:3000"))
MAILPIT = os.environ.get("MAILPIT", "http://127.0.0.1:8025")
TENANT = os.environ.get("AZURE_TENANT_ID", "")
RUN = uuid4().hex[:6]  # unique emails per run
# test passwords are built per run, so no password string sits in the code for secret scanners to flag
ALICE_PW, ALICE_NEW, ALICE_NEXT = (f"{RUN}-alice-{n}" for n in ("first", "own", "next"))


def call(method, path, body=None, cookie=None, headers=None):
    c = http.client.HTTPConnection(HOST.hostname, HOST.port)
    h = {"Content-Type": "application/json", **(headers or {})}
    if cookie:
        h["Cookie"] = cookie
    c.request(method, path, json.dumps(body) if body is not None else None, h)
    r = c.getresponse()
    raw = r.read()
    try:
        data = json.loads(raw)
    except ValueError:
        data = raw.decode()
    return r.status, r.headers, data


def session_cookie(headers):
    for v in headers.get_all("Set-Cookie") or []:
        if v.startswith("klepsydra_session=") and not v.startswith("klepsydra_session=;"):
            return v.split(";")[0]
    raise AssertionError(f"no session cookie in {headers.get_all('Set-Cookie')}")


admin = {"Authorization": "Bearer " + os.environ["KLEPSYDRA_ADMIN_TOKEN"]}
p1 = call("POST", "/admin/projects", {"name": f"auth-p1-{RUN}"}, headers=admin)[2]["project_id"]
p2 = call("POST", "/admin/projects", {"name": f"auth-p2-{RUN}"}, headers=admin)[2]["project_id"]
alice, bob, carol = (f"{n}-{RUN}@example.com" for n in ("alice", "bob", "carol"))
assert call("POST", "/admin/users", {"email": alice, "password": "short"}, headers=admin)[0] == 400
assert call("POST", "/admin/users", {"email": alice.upper(), "password": ALICE_PW, "project_ids": [p1]}, headers=admin)[0] == 200
assert call("POST", "/admin/users", {"email": bob, "project_ids": [p1]}, headers=admin)[0] == 200
assert call("POST", "/admin/users", {"email": carol, "project_ids": [p2]}, headers=admin)[0] == 200
assert call("POST", "/admin/users", {"email": alice}, headers=admin)[0] == 409

config = call("GET", "/auth/config")[2]
METHOD = config["method"]
print("method:", METHOD, "signup:", config["signup"])
# only the configured method answers
assert call("POST", "/auth/password", {"email": alice, "password": "x"})[0] == (404 if METHOD != "password" else 401)
assert (call("POST", "/auth/otp/request", {"email": alice})[0] == 404) == (METHOD != "otp")
assert (call("GET", "/auth/azure/login")[0] == 404) == (METHOD != "azure")


def latest_code(to):
    msgs = json.load(urllib.request.urlopen(f"{MAILPIT}/api/v1/search?query={quote('to:' + to)}"))["messages"]
    assert msgs, f"no email for {to}"
    text = json.load(urllib.request.urlopen(f"{MAILPIT}/api/v1/message/{msgs[0]['ID']}"))["Text"]
    return re.search(r"\b(\d{6})\b", text).group(1)


def no_projects_until_granted(cookie, user_email):
    """A self-created account sees nothing until an admin adds it to a project."""
    me = call("GET", "/auth/me", cookie=cookie)[2]
    assert me["email"] == user_email and not me["is_admin"] and me["projects"] == [], me
    assert call("GET", "/v1/traces", cookie=cookie, headers={"X-Klepsydra-Project": p1})[0] == 403
    assert call("PUT", f"/admin/users/{me['id']}", {"project_ids": [p1]}, headers=admin)[0] == 200
    assert [p["id"] for p in call("GET", "/auth/me", cookie=cookie)[2]["projects"]] == [p1]
    assert call("GET", "/v1/traces", cookie=cookie, headers={"X-Klepsydra-Project": p1})[0] == 200


cc = None
if METHOD == "password":
    assert call("POST", "/auth/password", {"email": alice, "password": "wrong-pass-1"})[0] == 401
    assert call("POST", "/auth/password", {"email": bob, "password": "anything-1"})[0] == 401  # no password set
    s, h, _ = call("POST", "/auth/password", {"email": alice.upper(), "password": ALICE_PW})
    assert s == 200, s
    ca = session_cookie(h)
    # an admin-set password is temporary: nothing works until alice replaces it
    assert call("GET", "/auth/me", cookie=ca)[2]["must_change_password"] is True
    assert call("GET", "/v1/traces", cookie=ca, headers={"X-Klepsydra-Project": p1})[0] == 403
    assert call("POST", "/auth/change-password", {"password": ALICE_PW}, cookie=ca)[0] == 400  # same as before
    assert call("POST", "/auth/change-password", {"password": RUN}, cookie=ca)[0] == 400  # under 8 characters
    assert call("POST", "/auth/change-password", {"password": ALICE_NEW}, cookie=ca)[0] == 200
    assert call("POST", "/auth/change-password", {"password": ALICE_NEXT}, cookie=ca)[0] == 400  # nothing pending now
    assert call("POST", "/auth/password", {"email": alice, "password": ALICE_PW})[0] == 401
    me = call("GET", "/auth/me", cookie=ca)[2]
    assert me["must_change_password"] is False
    assert me["email"] == alice and not me["is_admin"] and [p["id"] for p in me["projects"]] == [p1], me
    assert call("GET", "/v1/traces", cookie=ca, headers={"X-Klepsydra-Project": p1})[0] == 200
    assert call("GET", "/v1/traces", cookie=ca, headers={"X-Klepsydra-Project": p2})[0] == 403
    assert call("GET", "/v1/traces", cookie=ca)[0] == 400
    assert call("GET", "/v1/traces")[0] == 401
    assert call("GET", "/admin/users", cookie=ca)[0] == 403
    for _ in range(10):
        call("POST", "/auth/password", {"email": f"x-{RUN}@example.com", "password": "wrong-pass-1"})
    assert call("POST", "/auth/password", {"email": f"x-{RUN}@example.com", "password": "wrong-pass-1"})[0] == 429

    s, h, _ = call("POST", "/auth/password", {"email": os.environ["KLEPSYDRA_ADMIN_EMAIL"], "password": os.environ["KLEPSYDRA_ADMIN_PASSWORD"]})
    cadm = session_cookie(h)
    assert call("GET", "/admin/users", cookie=cadm)[0] == 200
    assert call("GET", "/v1/traces", cookie=cadm, headers={"X-Klepsydra-Project": p2})[0] == 200  # admins see every project
    me_admin = call("GET", "/auth/me", cookie=cadm)[2]
    assert call("PUT", f"/admin/users/{me_admin['id']}", {"is_admin": False}, cookie=cadm)[0] == 400
    assert call("DELETE", f"/admin/users/{me_admin['id']}", cookie=cadm)[0] == 400

    # sign-up proves the email by a code, then the account sees nothing until granted
    assert config["signup"]
    dave = f"dave-{RUN}@example.com"
    assert call("POST", "/auth/signup/request", {"email": dave})[0] == 200
    code = latest_code(dave)
    assert call("POST", "/auth/signup", {"email": dave, "code": code, "password": "short"})[0] == 400  # code not spent
    assert call("POST", "/auth/signup", {"email": dave, "code": "000000" if code != "000000" else "111111", "password": "dave-pass-1"})[0] == 401
    s, h, _ = call("POST", "/auth/signup", {"email": dave, "code": code, "password": "dave-pass-1", "name": "Dave"})
    assert s == 200, s
    no_projects_until_granted(session_cookie(h), dave)
    assert call("POST", "/auth/password", {"email": dave, "password": "dave-pass-1"})[0] == 200
    # the same flow resets a forgotten password and keeps the account's projects and role
    assert call("POST", "/auth/signup/request", {"email": carol})[0] == 200
    s, h, _ = call("POST", "/auth/signup", {"email": carol, "code": latest_code(carol), "password": "carol-new-1"})
    assert s == 200
    me = call("GET", "/auth/me", cookie=session_cookie(h))[2]
    assert [p["id"] for p in me["projects"]] == [p2] and not me["is_admin"], me
    cc = ca


# --- email code ---
if METHOD == "otp":
    assert config["signup"]
    assert call("POST", "/auth/otp/request", {"email": bob})[0] == 200
    code = latest_code(bob)
    assert call("POST", "/auth/otp/verify", {"email": bob, "code": "000000" if code != "000000" else "111111"})[0] == 401
    s, h, _ = call("POST", "/auth/otp/verify", {"email": bob, "code": code})
    assert s == 200, s
    cc = session_cookie(h)
    me = call("GET", "/auth/me", cookie=cc)[2]
    assert me["email"] == bob and [p["id"] for p in me["projects"]] == [p1], me
    assert call("POST", "/auth/otp/verify", {"email": bob, "code": code})[0] == 401  # one use only
    # a new address gets a code too, and the code creates the account
    stranger = f"stranger-{RUN}@example.com"
    assert call("POST", "/auth/otp/request", {"email": stranger})[0] == 200
    s, h, _ = call("POST", "/auth/otp/verify", {"email": stranger, "code": latest_code(stranger)})
    assert s == 200, s
    no_projects_until_granted(session_cookie(h), stranger)
    assert call("POST", "/auth/signup/request", {"email": stranger})[0] == 404  # password sign-up is off


# --- Azure SSO ---
if METHOD == "azure":
    assert not config["signup"]  # admins add Azure users
    def azure(email, tenant=TENANT, tamper_state=False):
        s, h, _ = call("GET", "/auth/azure/login")
        assert s in (302, 303, 307), s
        q = parse_qs(urlparse(h["Location"]).query)
        assert q["code_challenge_method"] == ["S256"] and q["client_id"] and q["redirect_uri"][0].endswith("/auth/azure/callback")
        oidc = next(v.split(";")[0] for v in h.get_all("Set-Cookie") if v.startswith("klepsydra_oidc="))
        state = "forged" if tamper_state else q["state"][0]
        code = quote(f"{q['nonce'][0]}|{email}|{tenant}")
        return call("GET", f"/auth/azure/callback?code={code}&state={state}", cookie=oidc)


    s, h, _ = azure(carol)
    assert h["Location"] == "/", h["Location"]
    cc = session_cookie(h)
    me = call("GET", "/auth/me", cookie=cc)[2]
    assert me["email"] == carol and [p["id"] for p in me["projects"]] == [p2], me
    for bad in (azure(f"nobody-{RUN}@example.com"), azure(carol, tenant="99999999-9999-9999-9999-999999999999"),
                azure(carol, tamper_state=True)):
        assert bad[1]["Location"].startswith("/#login_error="), bad[1]["Location"]
        assert not any(v.startswith("klepsydra_session=") and "Max-Age=0" not in v for v in bad[1].get_all("Set-Cookie") or [])

# --- logout ---
assert call("POST", "/auth/logout", {}, cookie=cc)[0] == 200
assert call("GET", "/auth/me", cookie=cc)[0] == 401

print("auth OK")
