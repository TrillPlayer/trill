#!/usr/bin/env python3
"""Drag, flick and tap the web app's volume sliders against an isolated server.

Run with python3 scripts/test-volume-sliders.py. Needs Node, and the builds and
programs slimproto-player/tests/trill.py needs, whose server and players it uses.
"""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "slimproto-player/tests"))
import trill


def verify(port, _log):
    trill.until("both players connected", lambda: trill.rpc(port, "", "serverstatus", 0, 10)["player count"] == 2)
    trill.rpc(port, trill.RUST, "sync", trill.REFERENCE)
    subprocess.run(["node", ROOT / "scripts/test-volume-sliders.mjs", str(port), trill.RUST, trill.REFERENCE],
                   check=True, timeout=180)


trill.verify = verify
trill.main()
