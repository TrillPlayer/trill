#!/usr/bin/env python3
"""Make the content pack for the app's built-in demo.

    make-pack.py <media folder> <output folder> [trill]

The media folder holds the recordings that catalogue.json names: an unpacked
older pack will do. The covers are here. A temporary Trill reads them, and its own
answers go in the pack, so the demo shows exactly what a server would. Make a
new pack when the web interface starts asking for something else. Needs ffmpeg.
"""
import json
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
import zipfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
MEDIA, OUT = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
SERVER = Path(sys.argv[3]).resolve() if len(sys.argv) > 3 else ROOT / "target/release/trill"
CATALOGUE = json.loads((HERE / "catalogue.json").read_text())["albums"]
# Demo.kt reads this. Raise it, and the pack's address there, if the layout changes.
FORMAT = 1


def spare_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def library(root):
    """Lay the media out as folders with tags, as a household would have it."""
    files = {}
    for album in CATALOGUE:
        folder = root / album["kind"] / album["artist"] / album["title"]
        folder.mkdir(parents=True)
        shutil.copy(HERE / "covers" / album["cover"], folder / "cover.jpg")
        for number, (file, title) in enumerate(album["tracks"], 1):
            path = folder / f"{number:02}.opus"
            tags = {"title": title, "artist": album["artist"], "album_artist": album["artist"], "album": album["title"],
                    "date": album["year"], "genre": album["genre"], "track": f"{number}/{len(album['tracks'])}"}
            subprocess.run(["ffmpeg", "-loglevel", "error", "-i", MEDIA / file, "-map", "0:a", "-c", "copy", "-map_metadata", "-1",
                            *(part for key, value in tags.items() for part in ("-metadata", f"{key}={value}")), path], check=True)
            files[title] = (file, album["cover"])
    return files


class Trill:
    def __init__(self, port):
        self.base = f"http://127.0.0.1:{port}"
        self.cookie = ""

    def http(self, path, body=None):
        request = urllib.request.Request(self.base + path, None if body is None else json.dumps(body).encode(),
                                         {"Content-Type": "application/json", "Cookie": self.cookie})
        with urllib.request.urlopen(request, timeout=20) as reply:
            self.cookie = (reply.headers["Set-Cookie"] or self.cookie).split(";")[0]
            return json.loads(reply.read())

    def rpc(self, *command):
        reply = self.http("/jsonrpc.js", {"id": 1, "method": "slim.request", "params": ["", list(command)]})
        if "error" in reply:
            raise RuntimeError(f"{command}: {reply['error']}")
        return reply["result"]


def credits(album):
    """Shown on the album's page in place of what a server would look up."""
    art, page = album["art"].rsplit(" ", 1)
    licence = "Free of copyright (CC0)" if album["licence"].startswith("CC0") else "In the public domain"
    return f"{album['by']}. {licence}, from {album['source']}\n\nCover picture: {art} Smithsonian American Art Museum (CC0), {page}"


def record(trill, files):
    everything = "tags:abcdegijlopqrstxyACDEGHIJKPSTW"
    albums, tracks, answers = [], [], {}

    def keep(*command):
        answers[" ".join(command)] = trill.rpc(*command[:1], *(["0", "5000"] if command[-1] == "previews:1" else []), *command[1:])

    for kind in ("music", "audiobooks"):
        rows = trill.rpc("albums", 0, 1000, "tags:adeijklqswyCDESX", "sort:album", f"library_id:{kind}")["albums_loop"]
        for album in rows:
            album["library"] = kind
            for track in trill.rpc("titles", 0, 500, f"album_id:{album['id']}", everything, "sort:tracknum")["titles_loop"]:
                file, cover = files[track["title"]]
                tracks.append({**track, "library": kind, "file": file, "cover": cover})
            about = credits(next(a for a in CATALOGUE if a["title"] == album["album"]))
            if kind == "audiobooks":
                answers[f"bookextra album_id:{album['id']}"] = {"synopsis": about}
            else:
                answers[f"albuminfo album_id:{album['id']}"] = {"text": about}
            keep(*(("bookinfo",) if kind == "audiobooks" else ("albumdetails",)), f"album_id:{album['id']}")
        albums += rows
    artists = trill.rpc("artists", 0, 1000, "role_id:ALBUMARTIST", "tags:s")["artists_loop"]
    keep("genres", "previews:1")
    keep("years", "previews:1")
    prefs = trill.http("/api/me/prefs")
    return {"format": FORMAT, "albums": albums, "tracks": tracks, "artists": artists, "prefs": prefs, "answers": answers}


def main():
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        files = library(root / "library")
        port = spare_port()
        (root / "trill.toml").write_text('name = "Trill demo"\n[cast]\nenabled = false\n[library]\nintake = false\n')
        with (root / "log").open("w") as log:
            server = subprocess.Popen([SERVER, "-c", root / "trill.toml", "-d", root / "data", "-m", root / "library/music",
                                       "-b", root / "library/book", "--bind", "127.0.0.1", "--http-port", str(port),
                                       "--cli-port", str(spare_port()), "--slimproto-port", str(spare_port())],
                                      stdout=log, stderr=log)
            try:
                trill = Trill(port)
                wanted = len(CATALOGUE)
                for _ in range(200):
                    try:
                        if sum(trill.rpc("albums", 0, 1, f"library_id:{kind}")["count"] for kind in ("music", "audiobooks")) == wanted:
                            break
                    except OSError:
                        pass
                    time.sleep(0.1)
                else:
                    raise RuntimeError((root / "log").read_text())
                trill.http("/api/setup/begin", {})
                user = trill.http("/api/people", {"name": "Demo", "role": "admin", "pin": "1234"})
                trill.http("/api/login", {"user_id": user["id"], "pin": "1234"})
                pack = record(trill, files)
            finally:
                server.terminate()
                server.wait()

    files = [MEDIA / t["file"] for t in pack["tracks"]] + [HERE / "covers" / a["cover"] for a in CATALOGUE]
    OUT.mkdir(parents=True, exist_ok=True)
    # The recordings and covers are compressed already.
    with zipfile.ZipFile(OUT / "trill-demo.zip", "w") as archive:
        def add(name, data, how):
            archive.writestr(name, data, how)
        add("library.json", json.dumps(pack, ensure_ascii=False, separators=(",", ":")), zipfile.ZIP_DEFLATED)
        for file in files:
            add(file.name, file.read_bytes(), zipfile.ZIP_STORED)
    size = (OUT / "trill-demo.zip").stat().st_size
    print(f"{len(pack['tracks'])} recordings, {size / 1e6:.1f} MB")


main()
