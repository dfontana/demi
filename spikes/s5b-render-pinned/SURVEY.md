# S5b crates.io survey

Fresh public-registry queries: **2026-10-24 UTC**, `scripts/survey.py --network` (research only).
`evidence/crates-survey.json` preserves version, total/recent downloads, release timestamp,
license, declared MSRV, repository and normal dependency requirements. Downloads are adoption
signals, not quality evidence. Only the selected stack was compiled/rendered; alternatives
below were assessed from metadata/API/dependency descriptions, not comparably benchmarked.
Sources: `https://crates.io/api/v1/crates/{name}` and `/{version}/dependencies`.
`A` = MIT OR Apache-2.0; `M` = MIT; `P` = Apache-2.0. Release = selected version's creation date.

| Crate | Version | Total downloads | Release | License | Compatibility / assessment |
|---|---|---:|---|---|---|
| tui-markdown | 0.3.12 | 571,398 | 2026-10-19 | A | core ^0.1, matches ratatui 0.30.2; Text + width-fitted tables; chosen |
| pulldown-cmark | 0.13.5 | 184,672,993 | 2026-10-21 | M | same ^0.13 parser as tui-markdown; offsets for fences/holdback |
| syntect | 5.3.0 | 34,995,186 | 2025-09-27 | M | emits style runs, independent of ratatui; onig or fancy |
| two-face | 0.5.2+bat-0.26.1 | 12,825,594 | 2026-08-07 | A | syntect ^5.3; matched backend-specific bundled grammars |
| fancy-regex | 0.19.2 | 271,877,671 | 2026-09-13 | M | latest surveyed; syntect actually locks **0.16.2**, not 0.19.2 |
| similar | 3.2.0 | 228,552,633 | 2026-08-17 | P | no ratatui coupling; std/text need no normal deps; chosen |
| diffy | 0.5.2 | 18,436,202 | 2026-08-31 | A | patch/apply/merge extra surface we do not need |
| imara-diff | 0.2.0 | 35,421,249 | 2025-06-14 | P | histogram/Myers alternative, no widget; similar's indices suffice |
| merman | 0.9.2 | 161,974 | 2026-10-21 | A | no ratatui coupling; MSRV 1.95; ascii + flowchart/sequence only |
| ratatui | 0.30.2 | 63,379,553 | 2026-06-19 | M | core 0.1.2, MSRV 1.88; backend only needed by demo |
| crossterm | 0.29.0 | 217,389,987 | 2025-04-05 | M | matches ratatui demo backend; not eventual library |
| ratatui-markdown | 0.3.6 | 8,741 | 2026-05-21 | A | ratatui ^0.29, incompatible Text types; tree-sitter feature surface |
| mdstream | 0.3.0 | 104,944 | 2026-07-07 | A | streaming committed/pending blocks, optional pulldown ^0.13.4; no Text renderer |
| markdown-ratatui | 0.1.0 | 124 | 2026-09-12 | A | core ^0.1.2 compatible; extremely little adoption |
| typesetter | 0.1.0 | 44 | 2026-07-16 | P | streaming Text, but ratatui ^0.29 + pulldown ^0.12 |
| codewandler-markdown-ratatui | 0.2.1 | 256 | 2026-07-09 | A | ^0.30 compatible; separate incremental parser ecosystem, low adoption |
| rutui-markdown | 0.1.0 | 4,973 | 2026-09-22 | P | streaming, but ^0.29 and two-face ^0.4; duplicate types/assets |
| hjkl-markdown-tui | 0.43.4 | 4,243 | 2026-10-21 | M | ^0.30 compatible, MSRV 1.95; larger hjkl ecosystem |
| the-other-tui-markdown | 0.2.0 | 4,121 | 2026-09-25 | GPL-3.0-or-later | core ^0.1 compatible; different licensing footprint |
| clankerdiff-ratatui | 0.3.3 | 1,704 | 2026-09-30 | M | ^0.30 compatible, **MSRV 1.98** exceeds installed 1.96.1; many review-UI crates |
| ratatui-diff | 0.0.0 | 150 | 2026-06-12 | M | reserved name, not an available diff widget |
| termimad | 0.35.5 | 8,741,556 | 2026-09-23 | M | terminal-specific renderer, not ratatui Text; conversion layer needed |

Unicode helpers are independent of ratatui: exact pins `unicode-width` 0.2.2 (900,670,892
 downloads; 2025-10-06; A; MSRV 1.66) and `unicode-segmentation` 1.13.3 (630,099,562;
2026-06-01; A; MSRV 1.85). Details also in `evidence/survey-table.txt` / JSON.

**Published Codex dependencies:** fresh 404s for `codex-tui`, `codex-ansi-escape`, `codex-common`,
`codex-mermaid`, `codex-markdown`, `codex-diff`, `codex-render`. No usable published OpenAI TUI
renderer found under these names (not a claim that every possible crate name was searched).
`codex-protocol` 0.63.0 exists (2,089 downloads, 2025-12-11, Apache-2.0), but repository is
`namastexlabs/codex`, not OpenAI, and it is protocol code, not the renderer. Earlier recovered
searches also found no `codex-core`, `codex-utils-string` or `codex-rs` publication.

**Feature policy / caveats:** disable tui-markdown's default `highlight-code`: it brings its
own syntect syntax set and ANSI-to-Text roundtrip. Our direct syntect + two-face emits spans
without ANSI; top-level fenced code only. two-face's README documents fancy exclusions
(e.g. PowerShell, Sass, ARM Assembly, Babel JavaScript); common Rust/TS/Python/shell tested.
Its bundled grammars/themes have separate acknowledgements: inventory those in M1.
tui-markdown explicitly calls itself an **experimental Proof of Concept** in its cached README;
newer compatible renderers have much lower adoption. merman is pre-1.0 and recently released,
so pin it and retain source fallback; its native Node interface (not used) is experimental.
Do not mistake registry availability or permissive package licenses for maintenance guarantees.
