#!/usr/bin/env python3
"""Optional crates.io RESEARCH, not a test. Run explicitly with --network.
Never run from validate.sh; only public registry metadata is requested.
"""
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import json
from pathlib import Path
import sys
from urllib.error import HTTPError
from urllib.request import Request, urlopen

assert sys.argv[1:] == ["--network"], "explicit --network is required"
root = Path(__file__).resolve().parent.parent
names = ["tui-markdown", "pulldown-cmark", "syntect", "two-face", "fancy-regex",
         "similar", "diffy", "imara-diff", "merman", "ratatui", "crossterm", "unicode-width", "unicode-segmentation",
         "ratatui-markdown", "mdstream", "markdown-ratatui", "typesetter",
         "codewandler-markdown-ratatui", "rutui-markdown", "hjkl-markdown-tui",
         "the-other-tui-markdown", "clankerdiff-ratatui", "ratatui-diff", "termimad"]
codex = ["codex-tui", "codex-ansi-escape", "codex-common", "codex-mermaid",
         "codex-markdown", "codex-diff", "codex-render", "codex-protocol"]


def get(path):
    req = Request("https://crates.io/api/v1/" + path, headers={"User-Agent": "demi-s5b-render-survey"})
    try:
        with urlopen(req, timeout=30) as r:
            return json.load(r)
    except HTTPError as e:
        if e.code == 404:
            return None
        raise


def one(name):
    data = get("crates/" + name)
    if data is None:
        return {"name": name, "absent": True}
    crate = data["crate"]
    version = crate["max_stable_version"] or crate["max_version"]
    v = next(v for v in data["versions"] if v["num"] == version)
    deps = get(f"crates/{name}/{version}/dependencies")["dependencies"]
    return {"name": name, "version": version, "downloads": crate["downloads"],
            "recent_downloads": crate["recent_downloads"], "released": v["created_at"],
            "license": v["license"], "rust_version": v["rust_version"],
            "repository": crate["repository"],
            "normal_dependencies": [{k: d[k] for k in ("crate_id", "req", "optional")} for d in deps if d["kind"] == "normal"]}


with ThreadPoolExecutor(max_workers=3) as pool:
    results = list(pool.map(one, names + codex))
output = {"observed_at": datetime.now(timezone.utc).isoformat(),
          "source": "https://crates.io/api/v1/crates/{name} and /{version}/dependencies",
          "crates": results}
(root / "evidence" / "crates-survey.json").write_text(json.dumps(output, indent=2) + "\n")
for c in results:
    print(c["name"], "absent" if c.get("absent") else
          f'{c["version"]} | {c["downloads"]:,} | {c["released"][:10]} | {c["license"]} | rust={c["rust_version"]} | ' +
          ", ".join(d["crate_id"] + " " + d["req"] for d in c["normal_dependencies"] if "ratatui" in d["crate_id"] or "pulldown" in d["crate_id"]))
