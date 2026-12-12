#!/usr/bin/env python3
"""End-to-end native playback with synthetic fixtures, a temporary library and loopback HTTP."""
import contextlib
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def ports():
    with contextlib.ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(3)]
        for s in sockets:
            s.bind(("127.0.0.1", 0))
        return [str(s.getsockname()[1]) for s in sockets]


def fixtures(root):
    music = root / "music"
    music.mkdir()
    tone = ["ffmpeg", "-loglevel", "error", "-f", "lavfi", "-i",
            "sine=frequency=440:sample_rate=48000:duration=8", "-ac", "2"]
    for ext in ["flac", "opus", "m4a", "mp3"]:
        subprocess.run(tone + ["-metadata", "album=" + ext, "-metadata", "title=Tone",
                               str(music / ("tone." + ext))], check=True)
    aac = tone + ["-c:a", "aac", "-b:a", "128k"]
    subprocess.run(aac + ["-f", "hls", "-hls_time", "2", "audio.m3u8"], cwd=root, check=True)
    subprocess.run(aac + ["-f", "hls", "-hls_time", "2", "-hls_segment_type", "fmp4",
                          "fragmented.m3u8"], cwd=root, check=True)
    subprocess.run(aac + ["-f", "dash", "-seg_duration", "2", "audio.mpd"], cwd=root, check=True)
    (root / "master.m3u8").write_text('#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\naudio.m3u8\n')


class Station(SimpleHTTPRequestHandler):
    # Serve a sliding playlist with an overlap. The stream needs to refresh
    # before it can play more than the first two seconds of the fixture.
    def do_GET(self):
        if self.path != "/live.m3u8":
            return super().do_GET()
        self.server.views += 1
        body = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:2,\naudio0.ts\n"
        if self.server.views > 2:  # resolver probe, initial fetch, refresh
            body += "#EXTINF:2,\naudio1.ts\n#EXTINF:2,\naudio2.ts\n#EXT-X-ENDLIST\n"
        self.send_response(200)
        self.send_header("Content-Type", "application/vnd.apple.mpegurl")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())

    def log_message(self, *_):
        pass


def verify(port, media):
    base = "http://127.0.0.1:" + port
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def api(path, data=None):
        req = urllib.request.Request(base + path, None if data is None else json.dumps(data).encode(),
                                     {"Content-Type": "application/json"})
        with opener.open(req, timeout=5) as response:
            return json.load(response)

    def rpc(player, cmd):
        return api("/jsonrpc.js", {"id": 1, "method": "slim.request", "params": [player, cmd]})["result"]

    for _ in range(150):
        try:
            if api("/api/scan").get("tracks") == 4:
                break
        except OSError:
            pass
        time.sleep(.1)
    else:
        raise RuntimeError("Scan failed")
    albums = rpc("", ["albums", 0, 100])["albums_loop"]
    assert len(albums) == 4, albums
    commands = [(a["album"], ["playlistcontrol", "cmd:load", "album_id:" + str(a["id"])]) for a in albums]
    for path in ("master.m3u8", "live.m3u8", "fragmented.m3u8", "audio.mpd", "music/tone.mp3"):
        commands.append((path, ["playlist", "play", f"http://127.0.0.1:{media}/{path}"]))
    for index, (label, cmd) in enumerate(commands):
        web = api("/api/webplayer/claim", {"device": f"native-test-{index}", "tab": "1"})
        player = web["player"]
        try:
            rpc(player, cmd)
            with opener.open(base + web["stream"], timeout=10) as response:
                assert response.headers.get_content_type() == "audio/mpeg"
                data = response.read(120000)
            assert len(data) == 120000 and data[0] == 255
            # Independently check the encoded tone rather than accepting silence.
            pcm = subprocess.check_output(["ffmpeg", "-v", "error", "-f", "mp3", "-i", "-",
                                           "-ac", "1", "-ar", "8000", "-f", "s16le", "-"], input=data)
            samples = memoryview(pcm).cast("h")[19000:27000]
            assert len(samples) == 8000 and max(samples) > 500
            crossings = sum(a < 0 <= b for a, b in zip(samples, samples[1:]))
            assert abs(crossings - 440) < 5, (label, crossings)
            print("PASS", label, crossings, "Hz", flush=True)
        finally:
            rpc(player, ["stop"])


def main():
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/trill").resolve()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        fixtures(root)
        handler = partial(Station, directory=tmp)
        with ThreadingHTTPServer(("127.0.0.1", 0), handler) as media:
            media.views = 0
            threading.Thread(target=media.serve_forever, daemon=True).start()
            http, cli, slim = ports()
            cfg = root / "trill.toml"
            cfg.write_text('disable_ffmpeg = true\nrequire_ffmpeg_sandbox = true\n'
                           f'[network]\nprivate_media = ["127.0.0.1:{media.server_port}"]\n[cast]\nenabled = false\n')
            log = root / "server.log"
            with log.open("w") as output:
                proc = subprocess.Popen([binary, "--bind", "127.0.0.1", "--config", cfg,
                                         "-m", root / "music", "-d", root / "data", "--http-port", http,
                                         "--cli-port", cli, "--slimproto-port", slim, "--log", "trill=debug"],
                                        stdout=output, stderr=output, env={**os.environ, "PATH": tmp})
            try:
                verify(http, media.server_port)
            except Exception:
                print(log.read_text()[-2500:])
                raise
            finally:
                proc.terminate()
                proc.wait(timeout=10)
                media.shutdown()


if __name__ == "__main__":
    main()
