#!/usr/bin/env python3
"""Put a signed app bundle on a Google Play testing track.

  PLAY_TOKEN=... packaging/play-upload.py BUNDLE VERSION_NAME VERSION_CODE [TRACK]

TRACK is internal unless given. Production is refused: release that by hand.
Running it again for a version Play already has is safe.
"""
import json
import os
import pathlib
import sys
import urllib.error
import urllib.request

PACKAGE = "com.trillplayer.android"
API = "https://androidpublisher.googleapis.com"
PATH = f"/androidpublisher/v3/applications/{PACKAGE}/edits"
NOTES = pathlib.Path(__file__).parent.parent / "fastlane/metadata/android/en-US/changelogs"


class PlayError(Exception):
    pass


def call(method, path, body=None, kind="application/json"):
    data = json.dumps(body).encode() if isinstance(body, dict) else body
    request = urllib.request.Request(API + path, data=data, method=method, headers={
        "Authorization": "Bearer " + os.environ["PLAY_TOKEN"], "Content-Type": kind})
    try:
        with urllib.request.urlopen(request, timeout=600) as reply:
            return json.loads(reply.read() or b"{}")
    except urllib.error.HTTPError as error:
        text = error.read().decode(errors="replace")
        try:
            text = json.loads(text)["error"]["message"]
        except (ValueError, KeyError, TypeError):
            pass
        raise PlayError(f"{error.code}: {text}") from None


def upload(bundle, name, code, track):
    edit = call("POST", PATH, {})["id"]
    base = f"{PATH}/{edit}"
    done = False
    try:
        known = {int(b["versionCode"]) for b in call("GET", f"{base}/bundles").get("bundles", [])}
        if code not in known:
            got = call("POST", f"/upload{base}/bundles?uploadType=media", bundle.read_bytes(), "application/octet-stream")
            if int(got["versionCode"]) != code:
                raise PlayError(f"the bundle is version code {got['versionCode']}, not {code}")
        live = [r for r in call("GET", f"{base}/tracks/{track}").get("releases", [])
                if str(code) in r.get("versionCodes", []) and r.get("status") == "completed"]
        if live:
            return "is already there"

        release = {"name": name, "versionCodes": [str(code)], "status": "completed"}
        notes = NOTES / f"{code}.txt"
        if notes.exists():
            language = call("GET", f"{base}/details")["defaultLanguage"]
            release["releaseNotes"] = [{"language": language, "text": notes.read_text().strip()}]
        # Never pull back store changes that Google is still reviewing.
        commit = f"{base}:commit?changesInReviewBehavior=ERROR_IF_IN_REVIEW"
        result = "is out to testers"
        call("PUT", f"{base}/tracks/{track}", {"track": track, "releases": [release]})
        try:
            call("POST", commit)
        except PlayError as error:
            # Google allows only drafts until the app's setup is finished.
            if "draft app" not in str(error).lower():
                raise
            release["status"] = "draft"
            call("PUT", f"{base}/tracks/{track}", {"track": track, "releases": [release]})
            call("POST", commit)
            result = "is a draft. Open it in Play Console and publish it"
        done = True
        return result
    finally:
        if not done:
            try:
                call("DELETE", base)
            except (PlayError, OSError):
                pass


def main():
    if len(sys.argv) not in (4, 5):
        sys.exit(__doc__)
    bundle, name, code = pathlib.Path(sys.argv[1]), sys.argv[2], int(sys.argv[3])
    track = sys.argv[4] if len(sys.argv) == 5 else "internal"
    if track == "production":
        sys.exit("Release to production from Play Console.")
    try:
        print(f"Trill {name} ({code}) on Google Play's {track} track {upload(bundle, name, code, track)}.")
    except PlayError as error:
        sys.exit(f"Google Play refused: {error}")


if __name__ == "__main__":
    main()
