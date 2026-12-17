"""Run the Flutter UI against disposable desk-server and synthetic desktops.

python -B app/tool/test_widget_session.py (Windows/macOS/Linux, OpenSSL 1.1.1+).
Pass --matrix NEW_ROOT OLD_ROOT to exercise five prebuilt combinations and a SQLite upgrade.
No installed app, keychain, administrator privileges or real desktop required.
"""
import argparse
import base64
from contextlib import ExitStack, closing
import hmac
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
HOST = "127.0.0.1"
FLUTTER = shutil.which("flutter") or "flutter"
SERVER = "desk-server.exe" if os.name == "nt" else "desk-server"
AGENT = "desk-agent.exe" if os.name == "nt" else "desk-agent"
DESKTOP = Path("examples") / ("desktop.exe" if os.name == "nt" else "desktop")
LIBRARY = {"darwin": "libdesk_ffi.dylib", "win32": "desk_ffi.dll"}.get(sys.platform, "libdesk_ffi.so")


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


def serve(stack, work, server, port):
    process = start(stack, [server, "serve", "-config", work / "config.yaml"])
    context = ssl.create_default_context(cafile=str(work / "cert.pem"))
    for _ in range(100):
        try:
            with context.wrap_socket(socket.create_connection((HOST, port), timeout=1), server_hostname=HOST):
                return context
        except ConnectionRefusedError:
            if process.poll() is not None:
                raise RuntimeError("desk-server failed to start")
            time.sleep(0.05)
    raise RuntimeError("desk-server readiness timed out")


def exercise(work, target, stack, *, server=None, app=ROOT / "app", desktop=None):
    server = server or work / SERVER
    desktop = desktop or target / DESKTOP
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
        subprocess.run([server, "admin", "init", "-config", config],
                       input=(password + "\n").encode(), check=True, stdout=subprocess.DEVNULL)
    context = serve(stack, work, server, port)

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
        agent = start(stack, [desktop, "agent"])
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

    # The app trusts the server's CA the way a user arranges it: in its connection
    # settings, before any sign-in. The synthetic agents still read SSL_CERT_FILE.
    env = dict(os.environ, SSL_CERT_FILE=str(work / "cert.pem"), SSL_CERT_DIR="",
               DESK_TEST_CA=(work / "cert.pem").read_text(),
               DESK_TEST_AGENT=str(target / AGENT),
               DESK_TEST_SYNC=str(work),
               DESK_TEST_LIB=str(target / LIBRARY), DESK_TEST_ORIGIN=origin,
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
        cwd=app, env=env))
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


def check_upgrade(work, server):
    """Use only the final disposable old-server database. Never print row contents."""
    path = work / "data/desk.db"
    flags = {"devices": "secure_desktop_access", "sessions": "secure_desktop"}
    before = {}
    with closing(sqlite3.connect(path)) as db:
        for table, flag in flags.items():
            cursor = db.execute(f"SELECT * FROM {table} ORDER BY id")
            columns = [item[0] for item in cursor.description]
            rows = cursor.fetchall()
            if not rows or flag in columns:
                raise RuntimeError(f"expected populated pre-upgrade {table}")
            before[table] = columns, rows
    port = int(json.loads((work / "config.yaml").read_text())["listen"].split(":")[-1])
    with ExitStack() as stack:
        serve(stack, work, server, port)
    with closing(sqlite3.connect(path)) as db:
        for table, flag in flags.items():
            columns, rows = before[table]
            fields = ", ".join(f'"{column}"' for column in columns)
            if db.execute(f"SELECT {fields} FROM {table} ORDER BY id").fetchall() != rows:
                raise RuntimeError(f"upgrade changed original {table} values")
            if db.execute(f"SELECT 1 FROM {table} WHERE {flag} IS NOT 0 LIMIT 1").fetchone():
                raise RuntimeError(f"upgrade did not disable {table}.{flag}")
            print(f"upgrade {table} OK ({len(rows)} rows, {flag}=0)")


def matrix(new, old):
    """Keep Flutter, its local helper and FFI together. Each case gets a fresh DB."""
    new, old = new.resolve(), old.resolve()
    if new == old:
        raise ValueError("matrix requires two separate builds")
    for root in (new, old):
        target = root / "core/target/debug"
        for path in [root / "server" / SERVER, root / "app/test/widget_session.dart",
                     target / AGENT, target / LIBRARY, target / DESKTOP]:
            if not path.is_file():
                raise FileNotFoundError(f"missing matrix input: {path}")
    cases = [(new, new, new), (new, old, new), (new, new, old),
             (old, new, new), (old, old, new)]
    for server, controller, device in cases:
        print(f"server={server} controller={controller} device={device}", flush=True)
        with tempfile.TemporaryDirectory(prefix="desk-widget-") as directory:
            work = Path(directory).resolve()
            with ExitStack() as stack:
                exercise(work, controller / "core/target/debug", stack,
                         server=server / "server" / SERVER, app=controller / "app",
                         desktop=device / "core/target/debug" / DESKTOP)
            if server == old and controller == old:
                check_upgrade(work, new / "server" / SERVER)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--matrix", nargs=2, type=Path, metavar=("NEW_ROOT", "OLD_ROOT"),
                        help="use prebuilt server, app and core/target/debug in each tree")
    args = parser.parse_args()
    if args.matrix:
        try:
            return matrix(*args.matrix)
        except (FileNotFoundError, ValueError) as e:
            parser.error(str(e))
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
