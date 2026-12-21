#!/usr/bin/env python3
"""Read, check or update Trill's shared application release version."""

import argparse
from pathlib import Path
import re
import tomllib

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
group = parser.add_mutually_exclusive_group()
group.add_argument("--set", dest="update", metavar="X.Y.Z")
group.add_argument("--check-tag", metavar="vX.Y.Z")
args = parser.parse_args()
version = args.update or tomllib.loads((root / "Cargo.toml").read_text())["package"]["version"]
if not re.fullmatch(r"(0|[1-9][0-9]{0,3})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})", version):
    parser.error("Expected a canonical numeric major.minor.patch")
if int(version.split(".")[0]) > 2099 or version == "0.0.0":
    parser.error("Version outside Android versionCode range")
if args.check_tag and args.check_tag != "v" + version:
    parser.error(f"Expected v{version}")
major, minor, patch = map(int, version.split("."))
changes = {root / "android/version.properties":
           f"versionName={version}\nversionCode={major * 1000000 + minor * 1000 + patch}\n"}
if not args.update:
    for file, contents in changes.items():
        if file.read_text() != contents:
            parser.error(f"Out of sync: {file}")
for folder in (root, root / "relay", root / "android/rust-player"):
    manifest = folder / "Cargo.toml"
    package = tomllib.loads(manifest.read_text())["package"]
    if not args.update and package["version"] != version:
        parser.error(f"Out of sync: {manifest}")
    old = f'name = "{package["name"]}"\nversion = "{package["version"]}"'
    for file in (manifest, folder / "Cargo.lock"):
        data = file.read_text()
        if data.count(old) != 1:
            parser.error(f"Review {file}")
        changes[file] = data.replace(old, f'name = "{package["name"]}"\nversion = "{version}"')
if args.update:
    for file, contents in changes.items():
        file.write_text(contents)
print(version)
