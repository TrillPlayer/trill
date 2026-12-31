#!/usr/bin/env python3
"""Announcements over real squeezelite players, measured from what they play.

Needs: squeezelite, ffmpeg, a built Trill binary and a debug build of
slimproto-player. Typed messages go to a stand-in for Piper unless you give
one. Usage:

  scripts/test-announcements.py [--browser] [--piper HOST:PORT] [path/to/trill]

Starts a private server on spare ports with its own library and two players,
sends announcements to one player and to a group, and checks the recorded
output: how long the music is silent, how far it's turned down, and that it
carries on in time and at full volume.
"""
import argparse, array, base64, importlib.util, io, json, math, os, re, shutil, socket, subprocess, sys, tempfile, time, urllib.request, wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from statistics import median
from threading import Thread

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
spec = importlib.util.spec_from_file_location("smoke", os.path.join(ROOT, "scripts/smoke-test.py"))
smoke = importlib.util.module_from_spec(spec); spec.loader.exec_module(smoke)
smoke.HTTP, CLI, SLIM = 29100, 29190, 23583
A, B, C = "aa:bb:cc:00:00:21", "aa:bb:cc:00:00:22", "02:18:92:00:00:23"
RATE, SONG_HZ, VOICE_HZ = 44100, 441, 1500
check, res, rpc, api, wait_for = smoke.check, smoke.res, smoke.rpc, smoke.api, smoke.wait_for

# Reads the player's output in real time, keeping it. The first line of the
# .t file is the monotonic time of sample 0.
SINK = smoke.SINK.replace("fd = sys.stdin", "out = open(sys.argv[1], 'wb', buffering=0); open(sys.argv[1] + '.t', 'w').write(repr(time.monotonic())); fd = sys.stdin") \
    .replace("        got += len(b)", "        out.write(b); got += len(b)")


def record(path, since=0):
    """The left channel from a sample on, -1 to 1."""
    with open(path, "rb") as f:
        f.seek(since * 4)
        data = f.read()
    return [v / 32768 for v in array.array("h", data[:len(data) // 4 * 4])[::2]]


def level(x, hz, window=0.02):
    """The level of a tone in each window, in dB."""
    n = int(RATE * window)
    wave_c = [math.cos(2 * math.pi * hz * i / RATE) for i in range(n)]
    wave_s = [math.sin(2 * math.pi * hz * i / RATE) for i in range(n)]
    out = []
    for at in range(0, len(x) - n + 1, n):
        part = x[at:at + n]
        size = math.hypot(sum(map(float.__mul__, part, wave_c)), sum(map(float.__mul__, part, wave_s))) * 2 / n
        out.append(20 * math.log10(size + 1e-6))
    return out


def first(levels, above):
    return next((i for i, v in enumerate(levels) if v > above), len(levels))


def share(levels, above):
    return sum(v > above for v in levels) / max(1, len(levels))


def tone_wav(secs):
    out = io.BytesIO()
    with wave.open(out, "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(24000)
        w.writeframes(array.array("h", (int(math.sin(2 * math.pi * VOICE_HZ * i / 24000) * 9000) for i in range(int(24000 * secs)))).tobytes())
    return base64.b64encode(out.getvalue()).decode()


def away_route(source="127.77.9.9", listen="127.0.0.2"):
    """The server's ports as a device paired through the relay reaches them."""
    links = []
    def carry(a, b):
        try:
            while data := a.recv(65536): b.sendall(data)
        except OSError: pass
        for s in (a, b):
            try: s.shutdown(socket.SHUT_RDWR)
            except OSError: pass
    def serve(listener, port):
        while True:
            near = listener.accept()[0]
            try: far = socket.create_connection(("127.0.0.1", port), source_address=(source, 0))
            except OSError:  # the server is restarting
                near.close(); continue
            links.append(near)
            for pair in ((near, far), (far, near)): Thread(target=carry, args=pair, daemon=True).start()
    for port in (smoke.HTTP, SLIM):
        Thread(target=serve, args=(socket.create_server((listen, port)), port), daemon=True).start()
    def drop():
        while links:
            try: links.pop().shutdown(socket.SHUT_RDWR)
            except OSError: pass
    return listen, drop


def stand_in_piper():
    """Says everything as a second of the voice's tone."""
    listener = socket.create_server(("127.0.0.1", 0))
    def event(kind, data, payload=b""):
        body = json.dumps(data).encode()
        return json.dumps({"type": kind, "data_length": len(body), "payload_length": len(payload)}).encode() + b"\n" + body + payload
    def answer(conn):
        with conn, conn.makefile("rb") as f:
            head = json.loads(f.readline()); f.read(head.get("data_length", 0))
            pcm = array.array("h", (int(math.sin(2 * math.pi * VOICE_HZ * i / 22050) * 9000) for i in range(22050))).tobytes()
            form = {"rate": 22050, "width": 2, "channels": 1}
            conn.sendall(event("audio-start", form) + event("audio-chunk", form, pcm) + event("audio-stop", {}))
    def serve():
        while True:
            answer(listener.accept()[0])
    Thread(target=serve, daemon=True).start()
    return f"127.0.0.1:{listener.getsockname()[1]}"


class Media(BaseHTTPRequestHandler):
    """/live.mp3 is a station, sent in real time without an end; /show.mp3 an episode."""
    song = b""
    def log_message(self, *_): pass
    def do_GET(self):
        live = self.path == "/live.mp3"
        feed = self.path == "/feed.xml"
        body = self.song
        if feed:
            body = (f'<rss version="2.0"><channel><title>Show</title><item><title>One</title><enclosure url="http://127.0.0.1:{self.server.server_port}/show.mp3" '
                    'type="audio/mpeg" /></item></channel></rss>').encode()
        start = 0
        if not live and (asked := self.headers.get("Range")): start = int(asked.split("=")[1].split("-")[0])
        self.send_response(206 if start else 200)
        self.send_header("Content-Type", "text/xml" if feed else "audio/mpeg")
        if start: self.send_header("Content-Range", f"bytes {start}-{len(body) - 1}/{len(body)}")
        if not live: self.send_header("Content-Length", str(len(body) - start)); self.send_header("Accept-Ranges", "bytes")
        self.end_headers()
        try:
            if not live: self.wfile.write(body[start:]); return
            began, sent = time.monotonic(), 0
            while True:
                # Three seconds at once, as stations do, then as it's heard.
                due = int((time.monotonic() - began + 3) * 40000)
                while sent < due:
                    part = body[sent % len(body):][:due - sent]; self.wfile.write(part); sent += len(part)
                time.sleep(0.05)
        except OSError: pass


BEEPS = [1100 + 170 * i for i in range(16)]


def numbered(n):
    """A message of n beeps, each at its own pitch, to see which are heard."""
    x = array.array("h", bytes(4410))
    for hz in BEEPS[:n]:
        x.extend(int(12000 * min(1, k / 200, (8820 - k) / 200) * math.sin(2 * math.pi * hz * k / RATE)) for k in range(8820))
        x.extend(array.array("h", bytes(4410)))
    out = io.BytesIO()
    with wave.open(out, "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(RATE); w.writeframes(x.tobytes())
    return base64.b64encode(out.getvalue()).decode()


def beeps_lost(x, n):
    """Which of n beeps weren't heard in full, or were out of place."""
    lost, first = [], None
    for i, hz in enumerate(BEEPS[:n]):
        on = [k for k, v in enumerate(level(x, hz)) if v > -22]
        at = on[0] if on else 0
        if i == 0: first = at
        if len(on) * 20 < 150 or abs((at - first) * 20 - i * 250) > 60: lost.append(i + 1)
    return lost


def measure(label, path, since):
    x = record(path, since)
    song, voice = level(x, SONG_HZ), level(x, VOICE_HZ)
    full = median(song[:20])
    runs, start = [], None
    for i, v in enumerate(song + [full]):
        if v < full - 45 and start is None: start = i
        if v >= full - 45 and start is not None: runs.append((i - start) * 20); start = None
    begins = first(voice, -30)
    under, end = median(song[begins + 10:begins + 60]) - full, median(song[-20:]) - full
    peak, spoke = max(map(abs, x)), sum(v > -30 for v in voice) * 20
    print(f"    {label}: silent {sum(runs)} ms {runs}, ducked {under:.1f} dB, after {end:+.2f} dB, peak {peak:.3f}")
    check(f"{label}: the voice is heard", spoke >= 1500, spoke)
    check(f"{label}: one gap, under a second", len(runs) == 1 and runs[0] < 1000, runs)
    check(f"{label}: music about 20 dB down under it", -23 < under < -17, round(under, 1))
    check(f"{label}: and back at full volume", abs(end) < 0.3, round(end, 2))
    check(f"{label}: nothing clips", peak < 0.999)
    # No clicks: a jump between samples bigger than the tone could make.
    jump = max(abs(b - a) for a, b in zip(x[-RATE:], x[-RATE + 1:]))
    check(f"{label}: smooth afterwards", jump < 0.08, round(jump, 3))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--piper")
    parser.add_argument("--pulse", metavar="SERVER:SINK", help="also record Trill's own player through this PulseAudio sink, such as a "
        "module-null-sink of a private server, taking 0.1, 0.9 and 1.9 s of audio at a time")
    parser.add_argument("--browser", action="store_true", help="try the dialog in Chromium instead (needs playwright-core on NODE_PATH)")
    parser.add_argument("binary", nargs="?", default=os.path.join(ROOT, "target/release/trill"))
    args = parser.parse_args()
    tmp = tempfile.mkdtemp(prefix="trill-announce-")
    music = os.path.join(tmp, "music/Tones"); os.makedirs(music)
    for n in (1, 2):
        subprocess.run(["ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i", f"sine={SONG_HZ}:r={RATE}:d=60,volume=2", "-ac", "2",
            "-metadata", f"title=Tone {n}", "-metadata", "artist=Tones", "-metadata", "album=Tones", "-metadata", f"track={n}", f"{music}/{n}.flac"], check=True)
    subprocess.run(["ffmpeg", "-loglevel", "error", "-i", f"{music}/1.flac", "-b:a", "320k", "-ar", "44100", f"{tmp}/song.mp3"], check=True)
    Media.song = open(f"{tmp}/song.mp3", "rb").read()
    media = ThreadingHTTPServer(("127.0.0.1", 0), Media); media.daemon_threads = True
    Thread(target=media.serve_forever, daemon=True).start()
    sink, config, log_path = (os.path.join(tmp, n) for n in ("sink.py", "config.toml", "server.log"))
    open(sink, "w").write(SINK)
    with open(config, "w") as f:
        f.write(f'[cast]\nenabled = false\n[network]\nprivate_media = ["127.0.0.1:{media.server_port}"]\n')
        f.write(f'[announce]\npiper = "{args.piper or stand_in_piper()}"\n')
        if not args.piper: f.write("speed = 0\n")  # its one tone isn't words to time
    server = [args.binary, "--config", config, "--bind", "127.0.0.1", "-m", os.path.dirname(music), "-d", os.path.join(tmp, "data"),
        "--http-port", str(smoke.HTTP), "--cli-port", str(CLI), "--slimproto-port", str(SLIM), "-n", "Announce test", "--log", "trill=debug"]
    procs, files = [], {A: os.path.join(tmp, "a.pcm"), B: os.path.join(tmp, "b.pcm")}
    done = False
    now = lambda id: os.path.getsize(files[id]) // 4
    try:
        with open(log_path, "w") as log:
            procs.append(subprocess.Popen(server, stdout=log, stderr=log))
        assert wait_for(lambda: (s := api("GET", "/api/scan")).get("tracks") and not s.get("running"), 15), "scan"
        for name, mac in (("SyncTestA", A), ("SyncTestB", B)):
            player = subprocess.Popen(["squeezelite", "-s", f"127.0.0.1:{SLIM}", "-n", name, "-m", mac, "-o", "-", "-a", "16", "-r", "44100-44100"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            procs += [player, subprocess.Popen([sys.executable, "-I", sink, files[mac]], stdin=player.stdout)]
            player.stdout.close()
        assert wait_for(lambda: res("", ["players", 0, 10]).get("count") == 2), "players"
        message = {"audio": tone_wav(2), "players": [A]}
        check("nobody signed in: refused", api("POST", "/api/announce", message).get("http") == 401)
        cookie = smoke.login_admin()
        album = res("", ["albums", 0, 10])["albums_loop"][0]["id"]
        for id in (A, B): rpc(id, ["mixer", "volume", "100"])
        if args.browser:
            api("PUT", f"/api/players/{B}/prefs", {"name": "SyncTestB in the upstairs study"}, cookie); rpc(B, ["sleep", "3000"])
            code = subprocess.run(["node", os.path.join(ROOT, "scripts/test-announce-dialog.mjs"), f"http://127.0.0.1:{smoke.HTTP}", cookie, A, B]).returncode
            done = code == 0
            return code

        def play(id):
            rpc(id, ["playlistcontrol", "cmd:load", f"album_id:{album}"])
            assert wait_for(lambda: res(id, ["status"])["time"] > 4), "playing"

        def position():
            st = res(A, ["status"]); return st["time"] - time.monotonic()

        print("one player")
        play(A)
        since, before = now(A), position()
        sent = api("POST", "/api/announce", message, cookie)
        check("sent", sent.get("sent") == ["SyncTestA"], sent)
        time.sleep(9)
        measure("alone", files[A], since)
        check("the queue and song are the same", res(A, ["status"])["playlist_cur_index"] == "0")
        lost = position() - before
        check("the song is where it would be, less the gap", -1.2 < lost < 0.1, round(lost, 2))
        volume = res(A, ["status"])["mixer volume"]
        check("volume setting untouched", volume == 100, volume)
        # The next song follows on with nothing in between.
        rpc(A, ["time", "50"]); time.sleep(2)
        api("POST", "/api/announce", message, cookie); time.sleep(7)
        since = now(A)
        assert wait_for(lambda: res(A, ["status"])["playlist_cur_index"] == "1", 15); time.sleep(2)
        song = level(record(files[A], since), SONG_HZ)
        kept = share(song, median(song) - 6)
        check("then the next song, without a gap", kept > 0.99, round(kept, 3))

        print("a group")
        rpc(A, ["stop"]); rpc(B, ["sync", A]); play(A); time.sleep(4)
        since = {id: now(id) for id in (A, B)}
        sent = api("POST", "/api/announce", {**message, "players": [B]}, cookie)
        check("both hear it", sorted(sent.get("sent", [])) == ["SyncTestA", "SyncTestB"], sent)
        time.sleep(9)
        for id, name in ((A, "group A"), (B, "group B")): measure(name, files[id], since[id])
        starts = []
        for id in (A, B):
            voice = level(record(files[id], since[id]), VOICE_HZ, 0.005)
            t0 = float(open(files[id] + ".t").read())
            starts.append(t0 + (since[id] / RATE) + first(voice, -30) * 0.005)
        check("the voice starts together", abs(starts[0] - starts[1]) < 0.05, f"{(starts[0] - starts[1]) * 1000:+.0f} ms")

        print("idle and off")
        rpc(A, ["stop"]); rpc(B, ["sync", "-"]); rpc(B, ["power", "0"]); time.sleep(1)
        since = {id: now(id) for id in (A, B)}
        heard = lambda id: sum(v > -30 for v in level(record(files[id], since[id]), VOICE_HZ)) * 20
        sent = api("POST", "/api/announce", {"audio": message["audio"]}, cookie)
        check("all players: only the one that's on", sent.get("sent") == ["SyncTestA"], sent)
        time.sleep(5)
        check("it plays by itself, once", 1900 <= heard(A) <= 2300 and heard(B) == 0, (heard(A), heard(B)))
        check("then stops", res(A, ["status"])["mode"] == "stop")
        api("POST", "/api/announce", {**message, "players": [B]}, cookie); time.sleep(5)
        check("chosen by name, an off player wakes", 1900 <= heard(B) <= 2300, heard(B))
        check("and goes off again", res(B, ["status"])["power"] == 0)
        print("typed")
        since[A] = now(A)
        preview = api("POST", "/api/announce/preview", {"text": "Dinner is ready"}, cookie)
        check("preview is a WAV", base64.b64decode(preview.get("audio", ""))[:4] == b"RIFF", preview.get("error", ""))
        sent = api("POST", "/api/announce", {"text": "Dinner is ready", "players": [A]}, cookie)
        check("sent", sent.get("sent") == ["SyncTestA"], sent)
        time.sleep(4)
        spoke = sum(abs(v) > 0.02 for v in record(files[A], since[A])) / RATE
        check("speech is played", spoke > 0.3, round(spoke, 2))

        print("soundboard")
        horns = os.path.join(tmp, "data/soundboard/Horns"); os.makedirs(horns)
        open(os.path.join(horns, "Toot!.wav"), "wb").write(base64.b64decode(message["audio"]))
        sounds = api("GET", "/api/announce", None, cookie)["sounds"]
        check("a new file is listed", sounds == [{"id": "Horns/Toot!.wav", "group": "Horns", "name": "Toot!"}], sounds)
        preview = api("POST", "/api/announce/preview", {"sound": "Horns/Toot!.wav"}, cookie)
        check("it can be heard here first", preview.get("audio") == message["audio"], preview.get("error", ""))
        play(A); since[A] = now(A)
        sent = api("POST", "/api/announce", {"sound": "Horns/Toot!.wav", "players": [A]}, cookie)
        check("sent", sent.get("sent") == ["SyncTestA"], sent)
        time.sleep(9)
        measure("sound", files[A], since[A])
        rpc(A, ["stop"])

        print("live radio")
        station = f"http://127.0.0.1:{media.server_port}"
        api("PUT", "/api/internet-radio", {"action": "enable", "enabled": True}, cookie)
        api("PUT", "/api/internet-radio", {"action": "adopt", "title": "Tone FM", "stream": f"{station}/live.mp3"}, cookie)
        radio = res(A, ["internet-radio", "stations"])["stations_loop"][0]["url"]
        def tune(id):
            rpc(id, ["playlist", "play", radio, "Tone FM"])
            assert wait_for(lambda: res(id, ["status"]).get("time", 0) > 4, 20), "radio"
        tune(A); since[A] = now(A)
        api("POST", "/api/announce", message, cookie); time.sleep(9)
        measure("radio", files[A], since[A])
        rpc(A, ["stop"])
        # Trill's own players get the station compressed, so it's fetched again.
        client = os.path.join(ROOT, "slimproto-player/target/debug/slimproto-player")
        if os.path.exists(client):
            with open(os.path.join(tmp, "player.log"), "w") as log:
                procs.append(subprocess.Popen([client, f"127.0.0.1:{SLIM}", "-m", C, "-n", "SyncTestC", "--clock"], stdout=log, stderr=log))
            assert wait_for(lambda: res("", ["players", 0, 10]).get("count") == 3), "Trill player"
            tune(C); before = res(C, ["status"])["time"] - time.monotonic()
            api("POST", "/api/announce", {**message, "players": [C]}, cookie); time.sleep(10)
            log = open(log_path).read()
            check("Trill player: radio is mixed too", f"{C}: announcement over stream" in log and f"{C}: announcement by itself" not in log)
            st = res(C, ["status"]); lost = st["time"] - time.monotonic() - before
            check("Trill player: and carries on", st["mode"] == "play" and -8 < lost < 0.3, round(lost, 2))
            rpc(C, ["stop"])

        print("away from home")
        host, drop = away_route()
        # Trill's own player, as on a phone. It takes AAC but can't be recorded,
        # so the stream it's sent is fetched and measured instead.
        D = "02:18:92:00:00:24"
        with open(os.path.join(tmp, "away.log"), "w") as log:
            procs.append(subprocess.Popen([client, f"{host}:{SLIM}", "-m", D, "-n", "SyncTestD", "--clock"], stdout=log, stderr=log))
        listed = lambda: {p["name"]: p for p in api("GET", "/api/announce", None, cookie)["players"]}
        assert wait_for(lambda: "SyncTestD" in listed(), 15), "away player"
        check("the picker says it's away", listed()["SyncTestD"]["away"] is True and "away" in listed()["SyncTestD"]["note"])
        rpc(D, ["mixer", "volume", "100"]); play(D)
        sent = api("POST", "/api/announce", {"audio": message["audio"]}, cookie)
        check("all players leaves it out", "SyncTestD" not in sent.get("sent", ["SyncTestD"]), sent)
        time.sleep(4); before = res(D, ["status"])["time"] - time.monotonic()
        sent = api("POST", "/api/announce", {**message, "players": [D]}, cookie)
        check("chosen by name, it's sent", sent.get("sent") == ["SyncTestD"], sent)
        time.sleep(9); st = res(D, ["status"]); lost = st["time"] - time.monotonic() - before
        check("the song carries on", st["mode"] == "play" and -1.5 < lost < 0.3, round(lost, 2))
        seq = re.findall(rf"{D}: stream seq (\d+) -> Mixed .*out: Aac\(192000\)", open(log_path).read())
        check("it's sent as AAC, like its music", bool(seq))
        stream = urllib.request.urlopen(f"http://{host}:{smoke.HTTP}/stream.mp3?player={D}&seq={seq[-1]}", timeout=10).read()
        raw = subprocess.run(["ffmpeg", "-loglevel", "error", "-f", "aac", "-i", "-", "-f", "s16le", "-ac", "2", "-ar", str(RATE), "-"], input=stream, capture_output=True, check=True).stdout
        x = [v / 32768 for v in array.array("h", raw)[::2]]
        song, voice = level(x, SONG_HZ), level(x, VOICE_HZ); begins = first(voice, -30)
        full = median(song[-100:-10]); under = median(song[begins + 10:begins + 60]) - full
        check("ducked under the voice", -23 < under < -17, round(under, 1))
        check("nothing clips", max(map(abs, x)) < 0.999)
        kbps = len(stream) * 8 / (len(x) / RATE) / 1000
        check("within mobile data's means", kbps < 210, f"{kbps:.0f} kbps")
        api("PUT", f"/api/players/{D}/prefs", {"announce_volume": 80}, cookie)
        rpc(D, ["mixer", "volume", "40"])
        api("POST", "/api/announce", {**message, "players": [D]}, cookie); time.sleep(1.5); drop()
        back = wait_for(lambda: res(D, ["status"]).get("player_connected") and res(D, ["status"])["mode"] == "play" and "SyncTestD" in listed(), 40)
        time.sleep(8)
        st = res(D, ["status"])
        check("a dropped link: it comes back at its own volume", bool(back) and st["mixer volume"] == 40, (back, st["mixer volume"]))
        rpc(D, ["stop"])

        print("every part of a message")
        rpc(A, ["stop"]); rpc(A, ["mixer", "volume", "100"]); time.sleep(1)
        for n in (1, 4, 12):
            time.sleep(5); start = now(A)
            api("POST", "/api/announce", {"audio": numbered(n), "players": [A]}, cookie); time.sleep(4 + n / 4)
            lost = beeps_lost(record(files[A], start), n)
            check(f"{n} beeps by themselves", not lost, lost)
        if args.pulse:
            at, sink_name = args.pulse.rsplit(":", 1)
            env, E = {**os.environ, "PULSE_SERVER": at}, "02:18:92:00:00:25"
            for gulp in (100, 900, 1900):
                hold = subprocess.Popen(["parec", "-d", f"{sink_name}.monitor", f"--latency-msec={gulp}", "--raw"], stdout=subprocess.DEVNULL, env=env)
                player = subprocess.Popen([client, f"127.0.0.1:{SLIM}", "-m", E, "-n", "SyncTestE", "--pulse", sink_name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
                procs += [hold, player]
                assert wait_for(lambda: res(E, ["status"]).get("player_connected"), 15), "PulseAudio player"
                rpc(E, ["mixer", "volume", "100"])
                for over in ("nothing", "a song"):
                    if over == "a song": play(E)
                    for n in (1, 4, 12):
                        path = os.path.join(tmp, "e.pcm")
                        with open(path, "wb") as out:
                            tape = subprocess.Popen(["parec", "-d", f"{sink_name}.monitor", "--format=s16le", f"--rate={RATE}", "--channels=2", f"--latency-msec={gulp}", "--raw"], stdout=out, env=env)
                            time.sleep(2)
                            api("POST", "/api/announce", {"audio": numbered(n), "players": [E]}, cookie); time.sleep(9 + n / 4)
                            tape.terminate(); tape.wait()
                        lost = beeps_lost(record(path), n)
                        check(f"{n} beeps over {over}, {gulp} ms at a time", not lost, lost)
                        time.sleep(3)
                rpc(E, ["stop"])
                for p in (player, hold): p.terminate(); p.wait()
                time.sleep(2)

        print("podcast")
        key = res(A, ["podcasts", "subscribe", f"url:{station}/feed.xml"]).get("key")
        episode = res(A, ["podcasts", "episodes", f"id:{key}"])["episodes"][0]
        rpc(A, ["podcasts", "play", f"id:{episode['id']}"])
        assert wait_for(lambda: res(A, ["status"]).get("time", 0) > 5, 20), "podcast"
        at, since[A] = res(A, ["status"])["time"], now(A)
        api("POST", "/api/announce", message, cookie); time.sleep(6)
        song = level(record(files[A], since[A]), SONG_HZ); voice = level(record(files[A], since[A]), VOICE_HZ)
        during = song[first(voice, -30) + 5:first(voice, -30) + 90]
        check("it stops for the voice", max(during) < -45 and len(during) == 85, round(max(during), 1))
        st = res(A, ["status"])
        check("and carries on from the same place", st["mode"] == "play" and at < st["time"] < at + 4.5, (round(at, 1), round(st["time"], 1)))

        print("restarting part-way")
        api("PUT", f"/api/players/{A}/prefs", {"announce_volume": 80}, cookie)
        rpc(A, ["mixer", "volume", "40"]); play(A)
        api("POST", "/api/announce", {**message, "players": [A, B]}, cookie); time.sleep(1.2)
        procs[0].terminate(); procs[0].wait()
        with open(log_path, "a") as log: procs[0] = subprocess.Popen(server, stdout=log, stderr=log)
        assert wait_for(lambda: res(A, ["status"]).get("mode") == "play", 30), "carries on"
        time.sleep(3); st = res(A, ["status"])
        check("the song and volume come back", st["playlist_cur_index"] == "0" and st["mixer volume"] == 40 and st["time"] > 4, (st["time"], st["mixer volume"]))
        off = wait_for(lambda: res(B, ["status"]).get("player_connected") and res(B, ["status"])["power"] == 0, 10)
        check("the player it woke is off", bool(off))
        done = True
        print(f"\n{sum(smoke.results)}/{len(smoke.results)} passed")
        return 0 if all(smoke.results) else 1
    finally:
        for p in procs: p.terminate()
        for p in procs: p.wait()
        if done and all(smoke.results): shutil.rmtree(tmp)
        else: print("kept", tmp)


if __name__ == "__main__":
    sys.exit(main())
