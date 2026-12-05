#!/usr/bin/env python3
"""Exercise the Android download and progress contract against a temporary Trill."""
import contextlib
import http.client
import json
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
SERVER = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/release/trill"


def spare_ports():
    with contextlib.ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(3)]
        for listener in sockets:
            listener.bind(("127.0.0.1", 0))
        return [listener.getsockname()[1] for listener in sockets]


def verify(root, port):
    def request(method, path, data=None, cookie=None, headers=None):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            options = {"Content-Type": "application/json", **(headers or {})}
            if cookie:
                options["Cookie"] = cookie
            conn.request(method, path, None if data is None else json.dumps(data), options)
            reply = conn.getresponse()
            return reply.status, reply.headers, reply.read()
        finally:
            conn.close()

    def api(method, path, data=None, cookie=None, status=200):
        code, _, response = request(method, path, data, cookie)
        assert code == status, (method, path, code, response)
        return json.loads(response)

    def login(user, pin=""):
        status, headers, body = request("POST", "/api/login", {"user_id": user, "pin": pin})
        assert status == 200, body
        return headers["Set-Cookie"].split(";", 1)[0]

    deadline = time.monotonic() + 10
    cmd = {"id": 1, "method": "slim.request", "params": ["", ["albums", 0, 10, "library_id:audiobooks"]]}
    while True:
        try:
            albums = api("POST", "/jsonrpc.js", cmd)["result"]["albums_loop"]
            if albums:
                break
        except OSError:
            pass
        if time.monotonic() >= deadline:
            raise RuntimeError((root / "test.log").read_text())
        time.sleep(0.1)

    book = albums[0]["id"]
    prefix = "/api/mobile/v1"
    manifest_path = f"{prefix}/download/album/{book}"
    position_path = f"{prefix}/books/{book}/position"
    admin_id = api("POST", "/api/people", {"name": "Adult one", "role": "admin", "pin": "1234"})["id"]
    admin = login(admin_id, "1234")
    api("GET", manifest_path, status=401)
    first = api("GET", manifest_path, cookie=admin)["download"]
    assert first["book_id"] == int(book) and first["updated"] is None
    assert api("GET", f"{prefix}/download/current-book/0", cookie=admin)["download"] is None

    track, = first["tracks"]
    media = f"{prefix}/media/{track['id']}"
    code, headers, original = request("GET", media, cookie=admin)
    assert code == 200 and len(original) == track["bytes"] and headers["ETag"] == track["revision"]
    api("GET", media, status=401)

    code, headers, resumed = request("GET", media, cookie=admin, headers={
        "Range": "bytes=12-38", "If-Range": track["revision"],
    })
    assert code == 206 and resumed == original[12:39]
    assert headers["Content-Range"] == f"bytes 12-38/{len(original)}"
    assert request("GET", media, cookie=admin, headers={"Range": "bytes=-10"})[2] == original[-10:]
    assert request("GET", media, cookie=admin, headers={"Range": f"bytes={len(original)}-"})[0] == 416
    assert request("GET", media, cookie=admin, headers={
        "Range": "bytes=12-", "If-Range": '"stale"',
    })[2] == original

    event = {"track_id": track["id"], "offset_ms": 1200, "previous_position_ms": 0, "previous_updated": None}
    position = api("PUT", position_path, event, admin)
    assert position["position_ms"] == 1200
    assert api("PUT", position_path, event, admin) == position
    other_event = {**event, "offset_ms": 2300}
    assert api("PUT", position_path, other_event, admin, status=409) == position
    api("PUT", position_path, {**event, "track_id": track["id"] + 1}, admin, status=400)
    current = api("GET", f"{prefix}/download/current-book/0", cookie=admin)["download"]
    assert current["book_id"] == int(book) and current["position_ms"] == 1200
    assert current["tracks"] == first["tracks"]

    adult_two = login(api("POST", "/api/people", {"name": "Adult two", "role": "adult"}, admin)["id"])
    assert api("GET", f"{prefix}/download/current-book/0", cookie=adult_two)["download"] is None
    api("PUT", "/api/profiles/Kids", {"all_audiobooks": True}, admin)
    child = login(api("POST", "/api/people", {"name": "Child", "role": "child", "profile": "Kids"}, admin)["id"])
    api("GET", manifest_path, cookie=child, status=403)
    api("GET", media, cookie=child, status=403)
    api("PUT", position_path, event, child, status=403)


def main():
    with tempfile.TemporaryDirectory(prefix="trill-android-api-") as temp:
        root = Path(temp)
        books = root / "books"
        books.mkdir()
        subprocess.run([
            "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "anullsrc=r=44100:cl=mono", "-t", "4",
            "-metadata", "title=Chapter One", "-metadata", "album=Test Audiobook", "-metadata", "artist=Test Author",
            str(books / "01.flac"),
        ], check=True)
        config = root / "test.toml"
        config.write_text("[cast]\nenabled = false\n")
        http, cli, slim = spare_ports()
        with (root / "test.log").open("w") as log:
            server = subprocess.Popen([
                SERVER, "--bind", "127.0.0.1", "--http-port", str(http), "--cli-port", str(cli), "--slimproto-port", str(slim),
                "--config", config, "--data-dir", root, "--audiobooks", books,
            ], stdout=log, stderr=subprocess.STDOUT)
            try:
                verify(root, http)
            finally:
                server.terminate()
                server.wait(timeout=10)
    print("PASS: adult-only downloads, per-listener current book, HTTP range retries, and progress conflicts")


if __name__ == "__main__":
    main()
