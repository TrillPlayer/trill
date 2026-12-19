#!/usr/bin/env python3
"""Exercise the actual Trill and relay binaries on temporary loopback ports.

Build both in debug mode first. Uses only the Python standard library.
"""
import hashlib
import hmac
import http.client
import json
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
HOST = "127.0.0.1"


def check(condition, name):
    if not condition:
        raise RuntimeError(name)
    print("PASS", name)


def main(directory, processes):
    ports = []
    sockets = []
    for _ in range(4):
        sock = socket.socket()
        sock.bind((HOST, 0))
        sockets.append(sock)
        ports.append(sock.getsockname()[1])
    relay, http_port, slim, cli = ports
    key = secrets.token_hex(32)
    servers = directory / "servers"
    servers.write_text(f"test {key}\n")
    config = directory / "trill.toml"
    config.write_text(f"""
[network]
trusted_proxies = ["127.0.0.1"]
[cast]
enabled = false
[library]
intake = false
[remote]
relay = "public.invalid:7443"
private_relay = "{HOST}:{relay}"
server = "test"
token = "{key}"
""")
    for sock in sockets:
        sock.close()
    music = directory / "music"
    music.mkdir()
    for args in [
        [ROOT / "relay/target/debug/trill-relay", "--listen", f"{HOST}:{relay}", "--servers", servers],
        [ROOT / "target/debug/trill", "--config", config, "--bind", HOST, "-m", music,
         "-d", directory / "data", "--http-port", str(http_port), "--cli-port", str(cli),
         "--slimproto-port", str(slim)],
    ]:
        processes.append(subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))

    def request(path, body=None, method=None, **headers):
        conn = http.client.HTTPConnection(HOST, http_port, timeout=4)
        try:
            conn.request(method or ("POST" if body is not None else "GET"), path,
                         json.dumps(body) if body is not None else None,
                         {"Content-Type": "application/json", **headers})
            response = conn.getresponse()
            return response.status, response.headers, response.read()
        finally:
            conn.close()

    for _ in range(100):
        if any(p.poll() is not None for p in processes):
            raise RuntimeError("test process exited")
        try:
            if json.loads(request("/api/remote")[2])["connected"]:
                break
        except OSError:
            pass
        time.sleep(0.1)
    else:
        raise RuntimeError("relay connection timed out")
    check(request("/", Host="attacker.invalid")[0] == 403, "unknown Host")
    check(request("/jsonrpc.js", {}, Origin="https://attacker.invalid")[0] == 403, "cross-site command")
    check(request("/", **{"X-Forwarded-For": "malformed"})[0] == 403, "invalid forwarded address")
    check(request("/", **{"X-Forwarded-For": "8.8.8.8"})[0] == 403, "forwarded public address")
    with socket.create_connection((HOST, cli), timeout=3) as s:
        s.sendall(b"x" * 65536)
        check(s.recv(1) == b"", "CLI rejects unbounded lines")
    admin = json.loads(request("/api/people", {"name": "Test", "role": "admin", "pin": "654321"})[2])
    check(request("/api/state")[0] == 403, "admin endpoint locked")
    credentials = {"user_id": admin["id"], "pin": "654321"}
    status, headers, _ = request("/api/login", credentials, **{"X-Forwarded-Proto": "https"})
    check(status == 200 and "Secure" in headers["Set-Cookie"] and headers["Cache-Control"] == "no-store",
          "secure proxy cookie and no-store")
    cookie = headers["Set-Cookie"].split(";")[0]
    check(request("/api/remote/pair", {})[0] == 403, "anonymous pairing denied")
    pair = json.loads(request("/api/remote/pair", {"name": "Temporary device"}, Cookie=cookie)[2])
    check(pair["relay"] == "public.invalid:7443", "home and app relay addresses separate")
    device = pair["device_id"]

    def knock():
        s = socket.create_connection((HOST, relay), timeout=5)
        timestamp, nonce = int(time.time()), secrets.token_hex(16)
        msg = f"trill-relay|test|{device}|{timestamp}|{nonce}".encode()
        proof = hmac.digest(bytes.fromhex(pair["door"]), msg, "sha256").hex()
        s.sendall(f"TRILL-CLIENT 2 test {device} {timestamp} {nonce} {proof}\n".encode())
        return s

    for _ in range(10):
        raw = knock()
        if raw.recv(3, socket.MSG_WAITALL) == b"OK\n":
            break
        raw.close()
        time.sleep(0.1)
    else:
        raise RuntimeError("relay refused paired device")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Pinned SHA-256 checked before sending the token.
    def reconnect():
        conn = knock()
        if conn.recv(3, socket.MSG_WAITALL) != b"OK\n":
            conn.close()
            raise RuntimeError("expected connection to temporary paired device")
        tunnel = context.wrap_socket(conn)
        if hashlib.sha256(tunnel.getpeercert(binary_form=True)).hexdigest() != pair["fingerprint"]:
            tunnel.close()
            raise RuntimeError("temporary tunnel certificate changed")
        return tunnel

    with context.wrap_socket(raw) as tunnel:
        fingerprint = hashlib.sha256(tunnel.getpeercert(binary_form=True)).hexdigest()
        check(fingerprint == pair["fingerprint"] and tunnel.version() == "TLSv1.3", "pinned TLS tunnel")
        tunnel.sendall(f"{pair['token']} {http_port}\n".encode())
        check(tunnel.recv(3) == b"OK\n", "device token")
        tunnel.sendall(f"GET /api/remote HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nX-Forwarded-For: 127.0.0.1\r\n\r\n".encode())
        reply = http.client.HTTPResponse(tunnel)
        reply.begin()
        check(json.loads(reply.read())["remote"], "remote address cannot be spoofed")
        with reconnect() as rejected:
            rejected.sendall(f"{pair['token']} {cli}\n".encode())
            check(rejected.recv(80) == b"ERR port\n", "CLI unavailable over paired TLS")
        with reconnect() as rejected:
            rejected.sendall(f"invalid {http_port}\n".encode())
            check(rejected.recv(80) == b"ERR unknown device\n", "door proof alone cannot authorize a tunnel")
        with reconnect() as concurrent:
            concurrent.sendall(f"{pair['token']} {slim}\n".encode())
            check(concurrent.recv(3) == b"OK\n", "concurrent player and web connections")
            check(request(f"/api/remote/devices/{device}", method="DELETE", Cookie=cookie)[0] == 200, "device forgotten")
            check(concurrent.recv(1) == b"", "revocation closes concurrent player connection")
        check(tunnel.recv(1) == b"", "active tunnel revoked")
    second = json.loads(request("/api/remote/pair", {}, Cookie=cookie)[2])
    check(second["address"] != pair["address"], "no reuse of a revoked device address")
    refused = False
    for _ in range(20):
        with knock() as old:
            refused = not old.recv(3)
        if refused:
            break
        time.sleep(0.05)
    check(refused, "old pairing rejected after replacement")
    request("/api/logout", {}, Cookie=cookie)
    check(request("/api/state", Cookie=cookie)[0] == 403, "logout revokes cookie")
    endpoint = "/api/security/sessions"
    check(request(endpoint, method="DELETE")[0] == 403, "anonymous revocation denied")
    cookies = [request("/api/login", credentials)[1]["Set-Cookie"].split(";")[0] for _ in range(2)]
    check(json.loads(request(endpoint, method="DELETE", Cookie=cookies[0])[2])["revoked"] == 2,
          "admin signs out all sessions")
    check(all(request("/api/state", Cookie=c)[0] == 403 for c in cookies), "revoked cookies rejected")
    credentials["pin"] = "wrong"
    codes = [request("/api/login", credentials)[0] for _ in range(11)]
    check(codes == [403] * 10 + [429], "PIN attempt limit")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="trill-security-") as tmp:
        children = []
        try:
            main(Path(tmp), children)
        finally:
            for child in children:
                child.terminate()
            for child in children:
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
