#!/usr/bin/env python3
"""Run via isolated.sh. One empty-target release build (warm crate/toolchain cache),
then demo timings and PTY smoke. No network or real HOME. Unique host tree counts
exclude the root, include proc-macro paths, and deduplicate cargo tree's (*) rows.
"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

root = Path(__file__).resolve().parent.parent
os.chdir(root)
engine = sys.argv[1] if len(sys.argv) > 1 else "onig"
assert engine in ("onig", "fancy")
features = ["--no-default-features", "--features", f"{engine},merman"]
evidence = root / "evidence"
evidence.mkdir(exist_ok=True)


def call(args, **kwargs):
    return subprocess.run(args, check=True, text=True, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, **kwargs).stdout


def count(edges):
    text = call(["cargo", "tree", "--locked", "--offline", "-e", edges,
                 "--prefix", "none", "--format", "{p}", *features])
    packages = {re.match(r"^([^ ]+ v[^ ]+)", line)[1] for line in text.splitlines()}
    packages.discard("s5b-render v0.0.0")
    return len(packages)


with tempfile.TemporaryDirectory(prefix=f"measure-{engine}-", dir=root / "target") as target:
    env = dict(os.environ, CARGO_TARGET_DIR=target)
    start = time.monotonic()
    build_log = call(["cargo", "build", "--release", "--locked", "--offline", *features], env=env)
    seconds = time.monotonic() - start
    binary = Path(target) / "release" / "demo"
    # Keep default snapshots under out/; alternative outputs stay temporary.
    cwd = root if engine == "onig" else Path(target)
    demo_log = call([str(binary)], cwd=cwd)
    pty_log = call([sys.executable, "scripts/pty_mouse_smoke.py", str(binary)])
    summary = {
        "engine": engine, "features": f"{engine},merman", "rustc": call(["rustc", "--version"]).strip(),
        "platform": call(["uname", "-sm"]).strip(), "logical_cpus": os.cpu_count(),
        "clean_target_release_seconds": round(seconds, 3),
        "stripped_demo_bytes": binary.stat().st_size,
        "normal_host_packages_excluding_root": count("normal"),
        "normal_build_host_packages_excluding_root": count("normal,build"),
        "method": "one empty target dir, warm registry/toolchain cache; no sccache; default Cargo parallelism; wall clock includes linker; profile.release strip=true; full demo including crossterm",
    }
    (evidence / f"{engine}-measure.json").write_text(json.dumps(summary, indent=2) + "\n")
    (evidence / f"{engine}-build.txt").write_text(build_log.replace(str(root), "<SPIKE>"))
    (evidence / f"{engine}-demo.txt").write_text(demo_log + pty_log)
    print(json.dumps(summary, indent=2))
    print(demo_log + pty_log)
