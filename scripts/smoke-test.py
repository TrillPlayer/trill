#!/usr/bin/env python3
"""End-to-end smoke test against real squeezelite players.

Needs: squeezelite, ffmpeg (to make the test library), a built Trill binary.
Usage: scripts/smoke-test.py [--quick] [path/to/trill]

Generates a test library, starts the server on spare ports, connects two
real-time-paced squeezelite players and checks playback, seeking, gapless
transitions, sync accuracy, parental controls, the CLI, Cometd and the
Jive menu API. Quick mode checks library and protocol integration.
"""
import argparse
from datetime import datetime
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json, os, re, shutil, socket, subprocess, sys, tempfile, time, urllib.request
from threading import Thread

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HTTP, CLI, SLIM = 29000, 29090, 23483
K, B = "aa:bb:cc:00:00:11", "aa:bb:cc:00:00:12"
SINK = r'''
import sys, time, os
BPS = 176400; SLICE = 0.005; n = int(BPS*SLICE) & ~3
fd = sys.stdin.fileno(); t0 = time.monotonic(); k = 0
while True:
    got = 0
    while got < n:
        b = os.read(fd, n - got)
        if not b: sys.exit(0)
        got += len(b)
    k += 1
    d = t0 + k*SLICE - time.monotonic()
    if d > 0: time.sleep(d)
    elif d < -0.5: t0 = time.monotonic(); k = 0
'''

results = []
def check(name, ok, detail=""):
    results.append(ok)
    print(f"  {'PASS' if ok else 'FAIL'}  {name}{'  (' + str(detail) + ')' if detail != '' else ''}")

def rpc(player, cmd, cookie=None):
    headers = {"Cookie": cookie} if cookie else {}
    req = urllib.request.Request(f"http://127.0.0.1:{HTTP}/jsonrpc.js", json.dumps({"id": 1, "method": "slim.request", "params": [player, cmd]}).encode(), headers)
    return json.loads(urllib.request.urlopen(req, timeout=10).read())

def res(player, cmd):
    return rpc(player, cmd).get("result", {})

def api(method, path, body=None, cookie=None):
    h = {"content-type": "application/json"}
    if cookie:
        h["Cookie"] = cookie
    req = urllib.request.Request(f"http://127.0.0.1:{HTTP}{path}", json.dumps(body).encode() if body is not None else None, h, method=method)
    try:
        return json.loads(urllib.request.urlopen(req, timeout=10).read())
    except urllib.error.HTTPError as e:
        return {"http": e.code, **json.loads(e.read())}

def login_admin():
    admin = api("POST", "/api/people", {"name": "Smoke admin", "role": "admin", "pin": "2468"})
    req = urllib.request.Request(f"http://127.0.0.1:{HTTP}/api/login",
        json.dumps({"user_id": admin["id"], "pin": "2468"}).encode(), {"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=10) as reply:
        return reply.headers["Set-Cookie"].split(";", 1)[0]

def wait_for(predicate, timeout=10):
    deadline = time.monotonic() + timeout
    while True:
        try:
            value = predicate()
            if value:
                return value
        except (urllib.error.URLError, ConnectionError):
            pass
        if time.monotonic() >= deadline:
            return None
        time.sleep(0.1)

def verify_queues(by):
    print("earlier queues")
    album = lambda player: (res(player, ["status", 0, 1, "tags:l"]).get("playlist_loop") or [{}])[0].get("album")
    rpc(K, ["playlistcontrol", "cmd:load", f"album_id:{by['Northern Lights']}"])
    wait_for(lambda: res(K, ["status"])["mode"] == "play")
    rpc(K, ["playlistcontrol", "cmd:load", f"album_id:{by['Tidal']}"])
    saved = res(K, ["status"]).get("queue_saved") or {}
    check("replacing a queue saves the old one", saved.get("reason") == "replaced" and saved.get("playing"), saved)
    check("earlier queues are listed", res(K, ["queuehistory", "items"]).get("count", 0) >= 1)
    rpc(K, ["queuehistory", "restore", f"id:{saved.get('id')}", "play:1"])
    st = res(K, ["status"])
    check("undo puts it back and plays", album(K) == "Northern Lights" and st["mode"] == "play", (album(K), st["mode"]))
    rpc(K, ["playlist", "clear"])
    saved = res(K, ["status"]).get("queue_saved") or {}
    rpc(K, ["queuehistory", "restore", f"id:{saved.get('id')}"])
    check("a cleared queue can be restored", saved.get("reason") == "cleared" and album(K) == "Northern Lights", saved)
    # Walking a queue round the house: Bedroom gets its own queue back.
    rpc(B, ["playlistcontrol", "cmd:load", f"album_id:{by['Clean Cuts']}"]); rpc(B, ["stop"])
    rpc(K, ["play"]); wait_for(lambda: res(K, ["status"])["mode"] == "play")
    rpc(K, ["transfer", f"to:{B}"])
    check("the queue moves to Bedroom", album(B) == "Northern Lights" and res(B, ["status"])["mode"] == "play", album(B))
    rpc(B, ["transfer", f"to:{K}"])
    sb = res(B, ["status"])
    check("Bedroom gets its own queue back, stopped", album(B) == "Clean Cuts" and sb["mode"] == "stop", (album(B), sb["mode"]))
    check("the moved queue carries on in the Kitchen", album(K) == "Northern Lights" and res(K, ["status"])["mode"] == "play")
    for player in (K, B):
        rpc(player, ["stop"]); rpc(player, ["playlist", "clear"])

def verify_native_radio_and_podcasts(music, port):
    print("internet radio and podcasts")
    class QuietFiles(SimpleHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def copyfile(self, source, outputfile):
            try:
                super().copyfile(source, outputfile)
            except (BrokenPipeError, ConnectionResetError):
                pass  # The listener has read enough to identify the stream.

    with ThreadingHTTPServer(("127.0.0.1", port), partial(QuietFiles, directory=music)) as media:
        thread = Thread(target=media.serve_forever, daemon=True)
        thread.start()
        try:
            source = f"http://127.0.0.1:{media.server_port}/Aurora%20Lane/Second%20Wind/01.mp3"
            feed_url = f"http://127.0.0.1:{media.server_port}/test-feed.xml"
            with open(os.path.join(music, "test-feed.xml"), "w") as feed:
                feed.write(f'<rss version="2.0"><channel><title>Smoke Podcast</title><item><title>Episode one</title><enclosure url="{source}" type="audio/mpeg" /></item></channel></rss>')
            blocked = rpc(K, ["podcasts", "subscribe", f"url:http://127.0.0.1:{HTTP}/"])
            check("reject other private feed ports", "private media address" in str(blocked))
            subscribed = res(K, ["podcasts", "subscribe", f"url:{feed_url}"])
            show = res(K, ["podcasts", "episodes", f"id:{subscribed.get('key')}"])
            check("native RSS subscription and episode list", show.get("show", {}).get("title") == "Smoke Podcast" and show.get("count") == 1)

            settings = "/api/internet-radio"
            stations = lambda: res(K, ["internet-radio", "stations"])
            check("built-in radio starts disabled", stations().get("enabled") is False)
            check("the directory is closed while radio is off", "turned off" in str(rpc(K, ["internet-radio", "directory"]).get("error", "")))
            api("PUT", settings, {"action": "enable", "enabled": True})
            api("PUT", settings, {"action": "adopt", "title": "Smoke Radio | MP3", "stream": source,
                                  "logo": "https://example.com/logo.png", "country_code": "gb", "tags": ["Jazz", "jazz", "soul"],
                                  "codec": "MP3", "bitrate": 128})
            adopted = stations()["stations_loop"]
            check("adopted stations use saved station IDs", len(adopted) == 1 and adopted[0]["url"].startswith("trill:station:"))
            check("adopted stations keep their card details", adopted[0]["title"] == "Smoke Radio" and adopted[0]["country_code"] == "GB"
                  and adopted[0]["tags"] == ["jazz", "soul"] and adopted[0]["bitrate"] == 128 and adopted[0]["logo"].startswith("https://"))
            station = adopted[0]
            rpc(K, ["playlist", "play", station["url"], station["title"]])
            check("adopted MP3 stream plays", bool(wait_for(lambda: res(K, ["status"]).get("time", 0) > 0)))
            api("PUT", settings, {"action": "enable", "enabled": False})
            check("disabling radio stops and hides adopted stations", res(K, ["status"])["mode"] == "stop" and stations()["stations_loop"] == [])
            check("disabled adopted station cannot play", "unavailable" in str(rpc(K, ["playlist", "play", station["url"]]).get("error", "")))
            api("PUT", settings, {"action": "enable", "enabled": True})
            check("re-enabling keeps adopted stations", stations()["stations_loop"] == adopted)
            api("PUT", settings, {"action": "remove", "id": station["id"]})
            check("removing a station drops it from the catalogue", stations()["stations_loop"] == [])
        finally:
            media.shutdown()
            thread.join()

def verify_protocols(album_id):
    print("protocols")
    with socket.create_connection(("127.0.0.1", CLI), timeout=5) as sock, sock.makefile("rw") as stream:
        stream.write(f"{K} mode ?\n")
        stream.flush()
        line = stream.readline().strip()
    check("telnet CLI", " mode " in line, line)
    # Home Assistant's Squeezebox integration: UDP discovery (its request ends
    # with a bare VERS tag), then serverstatus naming the server.
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
        udp.settimeout(3)
        udp.sendto(b"eIPAD\0NAME\0JSON\0UUID\0VERS", ("127.0.0.1", SLIM))
        reply = udp.recv(1500)
    check("discovery answers Home Assistant", reply.startswith(b"E") and b"JSON" in reply and b"VERS" in reply, reply)
    status = res("", ["serverstatus", "-", "-", "prefs:libraryname"])
    check("serverstatus names the server for Home Assistant", status.get("libraryname") == "Smoke" and "uuid" in status, status.get("libraryname"))

    def post(messages):
        request = urllib.request.Request(f"http://127.0.0.1:{HTTP}/cometd", json.dumps(messages).encode())
        with urllib.request.urlopen(request, timeout=40) as response:
            return json.load(response)

    cid = post([{"channel": "/meta/handshake", "version": "1.0"}])[0]["clientId"]
    channel = f"/{cid}/s"
    post([{"channel": "/slim/subscribe", "clientId": cid,
           "data": {"request": [K, ["status", "-", 1]], "response": channel}}])
    rpc(K, ["playlistcontrol", "cmd:load", f"album_id:{album_id}"])
    got = post([{"channel": "/meta/connect", "clientId": cid, "connectionType": "long-polling"}])
    check("cometd pushes status on change", any(m["channel"] == channel for m in got))
    home = res(K, ["menu", 0, 100, "direct:1"])
    albums = next(i for i in home["item_loop"] if i.get("id") == "sqAlbums")["actions"]["go"]
    items = res(K, albums["cmd"] + [0, 100] + [f"{k}:{v}" for k, v in albums["params"].items()])["item_loop"]
    check("jive menus browse albums", len(items) == 9)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require-sandbox", action="store_true", help="require the media sandbox on Linux")
    parser.add_argument("--quick", action="store_true", help="check library and protocols without timing audio")
    parser.add_argument("binary", nargs="?", default=os.path.join(ROOT, "target/release/trill"))
    args = parser.parse_args()
    for tool in ("squeezelite", "ffmpeg"):
        if not shutil.which(tool):
            sys.exit(f"{tool} not found")
    tmp = tempfile.mkdtemp(prefix="sqz-smoke-")
    music, data = os.path.join(tmp, "music"), os.path.join(tmp, "data")
    subprocess.run([os.path.join(ROOT, "scripts/make-test-library.sh"), music, "1" if args.quick else "12"], check=True, stdout=subprocess.DEVNULL)
    sink = os.path.join(tmp, "sink.py"); open(sink, "w").write(SINK)
    config = os.path.join(tmp, "config.toml")
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1", 0))
        media_port = reserved.getsockname()[1]
    with open(config, "w") as settings:
        if args.require_sandbox:
            settings.write("require_media_sandbox = true\n")
        settings.write(f'[network]\nprivate_media = ["127.0.0.1:{media_port}"]\n')
        settings.write("[cast]\nenabled = false\n")
    procs = []
    log_path = os.path.join(tmp, "server.log")
    try:
        with open(log_path, "w") as log:
            procs.append(subprocess.Popen([args.binary, "--config", config, "--bind", "127.0.0.1", "-m", music, "-d", data,
                "--http-port", str(HTTP), "--cli-port", str(CLI), "--slimproto-port", str(SLIM),
                "-n", "Smoke", "--log", "trill=trace"], stdout=log, stderr=log))
        def scan_complete():
            scan = api("GET", "/api/scan")
            return scan.get("tracks") and not scan.get("running")
        if not wait_for(scan_complete, timeout=15):
            raise RuntimeError("The smoke-test server did not finish scanning")
        for name, mac in (("Kitchen", K), ("Bedroom", B)):
            sl = subprocess.Popen(["squeezelite", "-s", f"127.0.0.1:{SLIM}", "-n", name, "-m", mac, "-o", "-", "-a", "16", "-r", "44100-44100"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            procs.append(sl)
            procs.append(subprocess.Popen([sys.executable, "-I", sink], stdin=sl.stdout))
            sl.stdout.close()
        if not wait_for(lambda: res("", ["players", 0, 10]).get("count") == 2):
            raise RuntimeError("The smoke-test players did not connect")
        print("library")
        albums = res("", ["albums", 0, 100, "tags:la"])["albums_loop"]
        check("scan found albums", len(albums) == 9, len(albums))
        by = {a["album"]: a["id"] for a in albums}
        check("compilation grouped as Various Artists", any(a["album"] == "Summer Mix" and a["artist"] == "Various Artists" for a in albums))
        check("search", res("", ["search", 0, 10, "term:wind"])["tracks_count"] == 4)
        if args.quick:
            verify_queues(by)
            verify_protocols(by["Tidal"])
            print(f"\n{sum(results)}/{len(results)} passed")
            return 0 if all(results) else 1

        print("playback")
        check("two players connected", res("", ["players", 0, 10])["count"] == 2)
        rpc(K, ["playlistcontrol", "cmd:load", f"album_id:{by['Northern Lights']}"])
        wait_for(lambda: res(K, ["status"])["time"] > 1)
        st = res(K, ["status"]); check("playing", st["mode"] == "play" and st["time"] > 1, st["time"])
        rpc(K, ["time", "10"])
        wait_for(lambda: res(K, ["status"])["playlist_cur_index"] == "1", timeout=6)
        st = res(K, ["status"]); check("seek + gapless into next track", st["playlist_cur_index"] == "1" and st["time"] < 3, (st["playlist_cur_index"], st["time"]))
        recent = res(K, ["albums", 0, 10, "sort:recentlyplayed"])
        check("recently played groups multiple tracks into one album", [a["album"] for a in recent.get("albums_loop", [])] == ["Northern Lights"])
        rpc(K, ["pause", "1"]); time.sleep(1.2); t1 = res(K, ["status"])["time"]; time.sleep(1); t2 = res(K, ["status"])
        check("pause holds position", t2["mode"] == "pause" and abs(t2["time"] - t1) < 0.05)
        rpc(K, ["pause", "0"])
        check("resume", bool(wait_for(lambda: res(K, ["status"])["mode"] == "play")))
        rpc(K, ["mixer", "volume", "55"]); check("volume", res(K, ["mixer", "volume", "?"])["_volume"] == 55)

        verify_queues(by)
        verify_native_radio_and_podcasts(music, media_port)

        web = api("POST", "/api/webplayer/claim", {"device": "test-browser", "tab": "1"})
        rpc(web["player"], ["playlistcontrol", "cmd:load", f"album_id:{by['Northern Lights']}"])
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{HTTP}" + web["stream"], timeout=10) as audio:
                data = audio.read(8192)
                check("browser player decodes and encodes over pipes",
                      audio.headers.get_content_type() == "audio/mpeg" and len(data) == 8192 and data[:1] == b"\xff")
        finally:
            rpc(web["player"], ["stop"])

        print("sync")
        rpc(K, ["stop"])
        rpc(B, ["sync", K])
        rpc(K, ["playlistcontrol", "cmd:load", f"album_id:{by['Northern Lights']}"])
        def group_position():
            sb, sk = res(B, ["status"]), res(K, ["status"])
            return sb.get("sync_master") == K and sb["mode"] == "play" and abs(sb["time"] - sk["time"]) < 0.25
        wait_for(group_position, timeout=6)
        sb, sk = res(B, ["status"]), res(K, ["status"])
        check("group formed", sb.get("sync_master") == K and sb["mode"] == "play")
        check("members agree on position", abs(sb["time"] - sk["time"]) < 0.25, round(sb["time"] - sk["time"], 3))
        def settled_drift():
            with open(log_path, errors="replace") as log:
                drifts = [int(sample) for sample in re.findall(r"drift (-?\d+) ms", log.read())]
            recent = drifts[-5:]
            return recent if len(recent) == 5 and max(map(abs, recent)) < 30 else None
        settled = wait_for(settled_drift, timeout=14)
        check("last five sync drift samples under 30 ms", bool(settled), settled)
        with open(log_path) as log:
            lg = log.read()
        check("synced start happened", "synced start of 2 players" in lg)
        rpc(B, ["sync", "-"])
        check("unsync", res(B, ["status"]).get("sync_master") is None)

        print("parental controls")
        api("PUT", "/api/profiles/kids", {"block_explicit": True, "blocked_genres": ["Metal"], "max_volume": 30})
        api("PUT", f"/api/players/{B}/prefs", {"profile": "kids"})
        kid_albums = [a["album"] for a in res(B, ["albums", 0, 100])["albums_loop"]]
        check("browse filtered for kids", "Heavy Stones" not in kid_albums and "Clean Cuts" not in kid_albums, kid_albums)
        rpc(B, ["mixer", "volume", "90"]); check("volume capped", res(B, ["mixer", "volume", "?"])["_volume"] == 30)
        rpc(B, ["stop"])
        rpc(B, ["playlistcontrol", "cmd:load", f"album_id:{by['Heavy Stones']}"])
        check("blocked album not played", res(B, ["status"])["mode"] != "play")
        rpc(B, ["sync", K])
        rpc(K, ["playlistcontrol", "cmd:load", f"album_id:{by['Clean Cuts']}"])
        check("group stops rather than play blocked music to kids room",
              bool(wait_for(lambda: res(K, ["status"])["mode"] == "stop", timeout=4)))
        rpc(B, ["sync", "-"])
        tomorrow = (datetime.now().weekday() + 1) % 7
        api("PUT", "/api/profiles/kids", {"schedule": [{"days": [tomorrow], "start": "03:00", "end": "03:01"}]})
        r = rpc(B, ["playlistcontrol", "cmd:load", f"album_id:{by['Tidal']}"])
        check("listening schedule enforced", "not allowed" in r.get("error", ""), r.get("error"))
        api("DELETE", "/api/profiles/kids")

        print("time's up, locks and child devices")
        api("PUT", "/api/profiles/kids", {"power_off": True, "fade_secs": 3, "lock_settings": True})
        api("PUT", f"/api/players/{B}/prefs", {"profile": "kids"})
        rpc(B, ["sync", K])
        rpc(K, ["playlistcontrol", "cmd:load", f"album_id:{by['Tidal']}"])
        wait_for(lambda: res(K, ["status"]).get("time", 0) > 0)
        api("POST", f"/api/players/{B}/timer", {"seconds": 1})
        mid = res(B, ["status"])
        check("stop timer shows in status", "parental_stop_in" in mid)
        wait_for(lambda: res(B, ["status"])["power"] == 0, timeout=8)
        sk, sb = res(K, ["status"]), res(B, ["status"])
        check("timer fades out and switches the kids room off", sb["power"] == 0, sb.get("parental_message"))
        check("the rest of the group keeps playing", sk["mode"] == "play")
        check("switching back on is refused", "over" in rpc(B, ["power", "1"]).get("error", ""))
        api("POST", f"/api/players/{B}/timer", {"clear": True})
        check("cancelling the timer allows it again", rpc(B, ["power", "1"]).get("error") is None and res(B, ["status"])["power"] == 1)
        cookie = login_admin()
        check("locked room can't be renamed without an admin", "Only an admin" in rpc(B, ["name", "Hacked"]).get("error", ""))
        check("locked room can't be synced without an admin", "Only an admin" in rpc(K, ["sync", B]).get("error", ""))
        check("signed-in admin can rename it", rpc(B, ["name", "Bedroom"], cookie).get("error") is None)
        api("PUT", "/api/profiles/kids", {"lock_settings": True, "controllers": ["127.0.0.1"]}, cookie=cookie)
        names = [p["name"] for p in res("", ["players", 0, 10])["players_loop"]]
        check("child's device only sees its room", names == ["Bedroom"], names)
        check("child's device can't control other rooms", "can't control" in rpc(K, ["pause", "1"]).get("error", ""))
        check("child's device can't edit rules", api("PUT", "/api/profiles/kids", {}).get("http") == 403)
        check("child's device can still control its room", rpc(B, ["mixer", "volume", "20"]).get("error") is None)
        api("DELETE", "/api/profiles/kids", cookie=cookie)
        verify_protocols(by["Tidal"])
        print(f"\n{sum(results)}/{len(results)} passed")
        return 0 if all(results) else 1
    except Exception:
        if os.path.exists(log_path):
            with open(log_path) as log:
                print("".join(log.readlines()[-12:]), file=sys.stderr, end="")
        raise
    finally:
        for p in procs:
            p.terminate()
        for p in procs:
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
        shutil.rmtree(tmp, ignore_errors=True)

if __name__ == "__main__":
    sys.exit(main())
