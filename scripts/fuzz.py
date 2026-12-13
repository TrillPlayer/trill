#!/usr/bin/env python3
"""Bounded, offline libFuzzer runs on the real Trill and player test binaries."""
import argparse
import base64
import json
import os
from pathlib import Path
import platform
import resource
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "target/fuzz"
SEEDS = {
    "server": [
        b"\0HELO" + bytes(36) + b"Model=test,MaxSampleRate=44100,flc",
        b"\0IPAD\0NAME\0JSON\0UUID\0VERS", b"\0STAT" + bytes(53),
        b'\1\x12\x03src\x22\x02ns\x32\x02{}',
        b'\2<rss><channel><title>A</title><item><title>B</title><enclosure url="https://media.invalid/a"/></item></channel></rss>',
        b"\2#EXT-X-PROGRAM-DATE-TIME:2026-01-01T00:00:00Z\n#EXTINF:1,\na.ts\n#EXTINF:2,\nb.ts",
        b"\3" + base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="),
        b"\3cover_300x300.jpg", b"\3\x89PNG\r\n\x1a\n", b"\3\xff\xd8\xff\xe0",
        b'\4{"title":"Example","duration_ms":99}', b"\4https://media.invalid/",
        "\4İİİİİİİ feat. A".encode(), b"\5\xff\xf8\x19\x00\x00\x00",
        b"\6ID3\x04" + bytes(6), b"\6fLaC\x80\0\0\x22" + bytes(34),
    ],
    "player": [
        b"\0\0\4vers\0\x06audg\x01\x02",
        b"\1HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nab",
        b"\1HTTP/1.1 200 OK\r\nX-Trill-PCM: framed\r\n\r\n\0\0\0\2ab\0\0\0\0",
        b"\2s1p1321" + bytes(17) + b"GET /stream HTTP/1.0\r\n\r\n",
    ],
}


def build(target):
    clang = subprocess.check_output(["clang", "-print-resource-dir"], text=True).strip()
    library = Path(clang) / f"lib/linux/libclang_rt.fuzzer_no_main-{platform.machine()}.a"
    if not library.exists():
        raise SystemExit(f"Missing clang compiler-rt library {library}")
    args = ["--bin", "trill"] if target == "server" else ["--manifest-path", "slimproto-player/Cargo.toml", "--lib"]
    flags = ["level=3", "inline-8bit-counters", "pc-table", "trace-compares"]
    cmd = ["cargo", "rustc", "--profile", "test", "--locked", "--offline", "-j", "3",
           "--message-format=json-render-diagnostics", *args, "--", "--cfg", "trill_fuzz",
           "-Cpasses=sancov-module", *["-Cllvm-args=-sanitizer-coverage-" + f for f in flags],
           f"-Clink-arg={library}", "-Clink-arg=-lstdc++"]
    messages = subprocess.check_output(cmd, cwd=ROOT, text=True)
    binaries = [m["executable"] for m in map(json.loads, messages.splitlines()) if m.get("executable")]
    binary, = binaries
    if b"fuzz_driver::run" not in subprocess.check_output([binary, "--list"]):
        raise SystemExit("Missing fuzz entry point")
    return binary


def limit():
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    resource.setrlimit(resource.RLIMIT_AS, (1536 << 20, 1536 << 20))
    os.nice(10)


def run(target, seconds):
    work = OUT / target
    corpus = work / "corpus"
    corpus.mkdir(parents=True, exist_ok=True)
    for i, seed in enumerate(SEEDS[target]):
        (corpus / f"seed-{i}").write_bytes(seed)
    # Small real files, such as the audio worker's formats (fuzz/seeds/).
    for seed in sorted((ROOT / "fuzz/seeds" / target).glob("*.bin")):
        (corpus / f"seed-{seed.stem}").write_bytes(seed.read_bytes())
    binary = build(target)
    flags = ["corpus", "-max_len=4096", "-timeout=5", "-rss_limit_mb=768",
             "-print_final_stats=1", f"-max_total_time={seconds}"]
    with (work / "last.log").open("w") as log:
        result = subprocess.run([binary, "--ignored", "--exact", "fuzz_driver::run", "--nocapture"],
                                cwd=work, stdout=log, stderr=subprocess.STDOUT,
                                env={"TRILL_FUZZ_ARGS": "\n".join(flags), "PATH": "/usr/bin:/bin"},
                                timeout=seconds + 45, preexec_fn=limit)
    print(target, work / "last.log", flush=True)
    lines = (work / "last.log").read_text(errors="replace").splitlines()
    print("\n".join(line for line in lines if "stat::" in line or "panicked" in line or "DONE " in line))
    return result.returncode == 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=60, help="seconds per target, excluding build")
    parser.add_argument("--target", choices=list(SEEDS))
    options = parser.parse_args()
    if options.seconds < 1:
        parser.error("--seconds must be positive")
    targets = [options.target] if options.target else SEEDS
    sys.exit(0 if all([run(target, options.seconds) for target in targets]) else 1)
