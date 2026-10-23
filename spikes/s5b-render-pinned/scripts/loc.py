#!/usr/bin/env python3
"""Count owned Rust source: nonblank and not lstrip().startswith('//').
Library excludes src/bin; demo is src/bin; tests include unit files.
As in the prior count, the standalone example and scripts are excluded.
Run via isolated.sh from the spike; regenerates evidence/loc.json.
"""
import json
from pathlib import Path

root = Path(__file__).resolve().parent.parent
src = set((root / "src").rglob("*.rs"))
demo = set((root / "src/bin").rglob("*.rs"))
groups = {
    "library": src - demo,
    "demo_and_fixture": demo,
    "tests": set((root / "tests").rglob("*.rs")),
}
result = {}
for name, paths in groups.items():
    lines = [line for path in sorted(paths) for line in path.read_text().splitlines()]
    result[name] = {
        "physical": len(lines),
        "nonblank_non_line_comment": sum(
            bool(line.strip()) and not line.lstrip().startswith("//") for line in lines
        ),
    }
text = json.dumps(result, indent=2) + "\n"
(root / "evidence/loc.json").write_text(text)
print(text, end="")
