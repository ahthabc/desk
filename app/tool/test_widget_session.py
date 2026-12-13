"""Run the Flutter UI against disposable desk-server and synthetic desktops.

python -B app/tool/test_widget_session.py (Windows/macOS/Linux, OpenSSL 1.1.1+).
No installed app, keychain, administrator privileges or real desktop required.
"""
import base64
from contextlib import ExitStack
import hmac
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
HOST = "127.0.0.1"
FLUTTER = shutil.which("flutter") or "flutter"
SERVER = "desk-server.exe" if os.name == "nt" else "desk-server"


def totp(secret):
    digest = hmac.digest(base64.b32decode(secret), (int(time.time()) // 30).to_bytes(8, "big"), "sha1")
    offset = digest[-1] & 15
    value = int.from_bytes(digest[offset:offset + 4], "big") & 0x7fffffff
    return f"{value % 1000000:06d}"


def certificate(work):
    # OpenSSL 1.1.1 requires a distinguished_name section even with -subj.
    (work / "req.cnf").write_text("[req]\ndistinguished_name = dn\n[dn]\n", encoding="ascii")
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
        "-nodes", "-keyout", "key.pem", "-out", "cert.pem", "-days", "1",
        "-config", "req.cnf", "-subj", "/CN=Desk test", "-addext", "subjectAltName=IP:" + HOST,
        "-addext", "extendedKeyUsage=serverAuth",
    ], cwd=work, check=True, stderr=subprocess.DEVNULL)
    return ssl.PEM_cert_to_DER_cert((work / "cert.pem").read_text()).hex()


def device_key():
    # OpenSSL exports Ed25519 in PKCS#8 and SubjectPublicKeyInfo. The last
    # 32 bytes are the seed and public key respectively (RFC 8410).
    private = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519", "-outform", "DER"])
    public = subprocess.check_output(["openssl", "pkey", "-inform", "DER", "-pubout", "-outform", "DER"],
                                     input=private)
    if len(private) != 48 or len(public) != 44:
        raise RuntimeError("Unexpected Ed25519 key encoding")
    return private[-32:].hex(), public[-32:].hex()


def start(stack, command):
    process = stack.enter_context(subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE))
    stack.callback(process.kill)
    return process


def exercise(work, target, stack):
    cert = certificate(work)
    password = secrets.token_hex(16)
    with socket.socket() as listener, socket.socket(type=socket.SOCK_DGRAM) as udp:
        listener.bind((HOST, 0))
        udp.bind((HOST, 0))
        port = listener.getsockname()[1]
        addr = f"{HOST}:{port}"
        relay = f"{HOST}:{udp.getsockname()[1]}"
        origin = "https://" + addr
        config = work / "config.yaml"
        config.write_text(json.dumps({
            "listen": addr, "origin": origin, "data_dir": str(work / "data"),
            "roles": ["control", "relay"], "udp_listen": relay,
            "tls": {"cert": str(work / "cert.pem"), "key": str(work / "key.pem")},
            "relays": [{"address": relay, "secret": secrets.token_hex(16)}],
        }))
        server = work / SERVER
        subprocess.run([server, "admin", "init", "-config", config],
                       input=(password + "\n").encode(), check=True, stdout=subprocess.DEVNULL)
    process = start(stack, [server, "serve", "-config", config])
    context = ssl.create_default_context(cafile=str(work / "cert.pem"))
    for _ in range(100):
        try:
            with context.wrap_socket(socket.create_connection((HOST, port), timeout=1), server_hostname=HOST):
                break
        except ConnectionRefusedError:
            if process.poll() is not None:
                raise RuntimeError("desk-server failed to start")
            time.sleep(0.05)

    def post(path, body, token=""):
        conn = http.client.HTTPSConnection(HOST, port, context=context, timeout=5)
        headers = {"Content-Type": "application/json", "Origin": origin}
        if token:
            headers["Authorization"] = "Bearer " + token
        try:
            conn.request("POST", "/api/" + path, json.dumps(body), headers)
            response = conn.getresponse()
            if response.status != 200:
                raise RuntimeError(f"{path}: HTTP {response.status}")
            return json.load(response)["data"]
        finally:
            conn.close()

    challenge = post("auth/login", {"client": "web", "username": "admin", "password": password})
    setup = post("auth/totp/setup", {"challengeToken": challenge["challengeToken"]})
    admin = post("auth/totp/activate", {"challengeToken": setup["challengeToken"],
                                       "code": totp(setup["secret"])})["accessToken"]
    user_password = secrets.token_hex(16)
    user = post("admin/users", {"role": "user", "username": "alice", "password": user_password}, admin)
    modes = ["view", "pause", "switch", "relay", "hidden"]
    token = post("admin/enrollment-tokens", {"maxUses": len(modes),
                                             "expiresAtMs": int(time.time() + 60) * 1000}, admin)
    agents = {}
    hidden = ""
    for mode in modes:
        seed, public = device_key()
        device = post("device/enroll", {"hostname": mode, "os": "windows" if mode == "switch" else "linux",
                                         "token": token["token"],
                                         "publicKey": public})
        if mode == "hidden":
            hidden = device["deviceId"]
        else:
            post("admin/policies", {"name": mode, "subjectType": "user", "subjectId": user["id"],
                                    "targetType": "device", "targetId": device["deviceId"],
                                    "permission": "view" if mode == "view" else "control"}, admin)
        agent = start(stack, [target / "examples" / ("desktop.exe" if os.name == "nt" else "desktop"), "agent"])
        if mode != "hidden":
            agents[mode] = agent
        payload = {"origin": origin, "cert": cert, "mode": mode, "seed": seed,
                   "device_id": device["deviceId"], "key_id": device["keyId"],
                   "ticket_public_key": device["ticketPublicKey"]}
        if mode == "switch":
            payload["select_desktop"] = "rdp"
        agent.stdin.write(json.dumps(payload).encode() + b"\n")
        agent.stdin.close()
        if agent.stdout.readline() != b"READY\n":
            raise RuntimeError(f"{mode} agent failed to start")

    library = {"darwin": "libdesk_ffi.dylib", "win32": "desk_ffi.dll"}.get(sys.platform, "libdesk_ffi.so")
    env = dict(os.environ, SSL_CERT_FILE=str(work / "cert.pem"), SSL_CERT_DIR="",
               DESK_TEST_AGENT=str(target / ("desk-agent.exe" if os.name == "nt" else "desk-agent")),
               DESK_TEST_SYNC=str(work),
               DESK_TEST_LIB=str(target / library), DESK_TEST_ORIGIN=origin,
               DESK_TEST_HIDDEN=hidden, DESK_TEST_PASSWORD=user_password, DESK_TEST_PYTHON=sys.executable)
    def check_inventory(online, allowed, device_id=None):
        deadline = time.monotonic() + 35
        while time.monotonic() < deadline:
            conn = http.client.HTTPSConnection(HOST, port, context=context, timeout=5)
            try:
                conn.request("GET", "/api/admin/devices", headers={"Authorization": "Bearer " + admin})
                response = conn.getresponse()
                if response.status != 200:
                    raise RuntimeError(f"inventory: HTTP {response.status}")
                rows = [d for d in json.load(response)["data"]["items"] if d["method"] == "desktop"]
            finally:
                conn.close()
            if len(rows) > 1 or rows and rows[0]["state"] != "pending":
                raise RuntimeError("Unexpected duplicate or approved desktop registration")
            if rows and rows[0]["online"] == online and rows[0].get("remoteControlAllowed") == allowed:
                if device_id and rows[0]["id"] != device_id:
                    raise RuntimeError("Device identity changed")
                return rows[0]["id"]
            if online and test.poll() is not None:
                break
            time.sleep(0.1)
        raise RuntimeError(f"Desktop inventory did not reach online={online}, allowed={allowed}")

    test = stack.enter_context(subprocess.Popen(
        [FLUTTER, "test", "--no-pub", "--reporter", "expanded", "test/widget_session.dart"],
        cwd=ROOT / "app", env=env))
    stack.callback(test.kill)
    local_id = None
    for step in ("registered", "enabled", "disabled"):
        local_id = check_inventory(True, step == "enabled", local_id)
        (work / "inventory.tmp").write_text(local_id)
        (work / "inventory.tmp").replace(work / step)
    if test.wait(timeout=65):
        raise RuntimeError("Flutter desktop integration failed")
    check_inventory(False, None, local_id)
    print("Local device registration, signed presence, remote switch and logout OK")
    for mode, agent in agents.items():
        path = b"relay" if mode == "relay" else b"direct"
        if agent.wait(timeout=5) or agent.stdout.read().strip() != b"PATH " + path:
            raise RuntimeError(f"{mode} agent failed to verify desktop events and path")
        print(f"{mode} OK")


def main():
    with tempfile.TemporaryDirectory(prefix="desk-widget-") as directory, ExitStack() as stack:
        work = Path(directory).resolve()
        subprocess.run([FLUTTER, "pub", "get", "--enforce-lockfile"], cwd=ROOT / "app", check=True)
        subprocess.run(["go", "build", "-o", work / SERVER, "./cmd/desk-server"],
                       cwd=ROOT / "server", env=dict(os.environ, CGO_ENABLED="0"), check=True)
        for args in [["-p", "desk-agent"], ["-p", "desk-ffi", "--lib"], ["-p", "desk-session", "--example", "desktop"]]:
            subprocess.run(["cargo", "build", "--locked", *args], cwd=ROOT / "core", check=True)
        target = ROOT / "core" / os.environ.get("CARGO_TARGET_DIR", "target") / "debug"
        exercise(work, target, stack)


if __name__ == "__main__":
    if sys.argv[1:] == ["--totp"]:
        print(totp(input()))
    else:
        main()
