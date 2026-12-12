"""List every locked crates.io dependency, including build and target-only crates."""

from collections import defaultdict
import os
from pathlib import Path
import subprocess
import tomllib
import tarfile
import hashlib

root = Path(__file__).resolve().parents[2]
cache = Path(os.environ.get("CARGO_HOME", Path.home()/".cargo")) / "registry"
projects = defaultdict(set)
for path in sorted(set(subprocess.check_output(["git", "ls-files", "*Cargo.lock"], cwd=root, text=True).splitlines()) | {"slimproto-player/Cargo.lock"}):
    lock = root / path
    for info in tomllib.loads(lock.read_text())["package"]:
        if "source" not in info:
            continue
        key = (info["name"], info["version"], info["checksum"])
        projects[key].add(str(Path(path).parent) if "/" in path else "server")

lines = ["crate\tversion\tdeclared terms\tlockfiles\tsha256"]
for (name, version, checksum), users in sorted(projects.items()):
    package = f"{name}-{version}"
    archive = next((cache / "cache").glob(f"index.crates.io-*/{package}.crate"))
    if hashlib.sha256(archive.read_bytes()).hexdigest() != checksum:
        raise ValueError(package)
    with tarfile.open(archive) as crate:
        manifest = tomllib.load(crate.extractfile(package + "/Cargo.toml"))["package"]
    lines.append("\t".join((name, version, manifest.get("license","REVIEW"), ", ".join(sorted(users)), checksum)))
Path(__file__).with_name("rust-dependencies.tsv").write_text("\n".join(lines)+"\n")
print(len(lines)-1, "verified crate versions")
