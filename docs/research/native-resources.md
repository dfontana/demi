# DMI-013 native skill and prompt resources

## Accepted target supersedes explicit-only consumption

[ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) replaces explicit-only source configuration/selection and the owner `resources` CLI as the normal workflow. Automatically discover **text-only** user/project skills and prompt templates, without a project trust prompt; advertise skill name/description, load full instructions lazily when relevant or explicitly selected, resolve companion files from the skill, and expand templates into user input. Conventional locations, overrides, collisions and reload belong to the replacement ticket, not invented behavior here. Preserve provenance and context distinctions. Skills/prompts remain potentially hostile instructions, not executable plugins, grants or authority to install packages, enable MCP or expand guest imports.

The existing `SourceConfig`/`DiscoveryPolicy` filtering, explicit API calls and CLI consumer below remain **shipped legacy behavior**, not target prerequisites. Their historical acceptance/parser/confinement evidence is unchanged, and macOS gaps remain explicit. DMI-031–042 and rebaselined DMI-015 track replacement; no runtime, live-provider or credential authorization follows from this document.

## Legacy accepted scope

**Accepted scope:** native, explicitly configured resource discovery and lazy loading only. The implementation is integrated with DMI-012/014 and Done within this bounded API contract. Fresh independent Sol xhigh review of the merged integration (`uqtozrup`, against `ff0eefbe`) returned exact CLEAN in round 1 with zero integration fixes. It is not provider-context wiring, a tool registry, component loader, or full MVP; no source is found automatically from `~/.config`, `.pi`, the current directory, or a real user workspace.

## Implemented API and layout

The new `demi-resources` crate keeps resource lifecycles separate from `demi-core` tools and executable extensions. A trusted caller supplies `SourceConfig` values containing an absolute root, a `ResourceKind` (`Skill` or `PromptTemplate`), a `ResourceScope` (`Global` or `Project`), owner-declared `SourceTrust`, and enablement. Disabled roots are not opened. Untrusted roots are excluded by `DiscoveryPolicy::default()`; explicitly including them does not remove the untrusted marker from any content. The trust label is caller configuration, not authenticated identity or proof about the Markdown.

```rust,ignore
let catalog = ResourceCatalog::load(
    vec![
        SourceConfig::new(
            "global-skills",
            ResourceKind::Skill,
            ResourceScope::Global,
            SourceTrust::Trusted,
            configured_global_skills_root,
        ),
        SourceConfig::new(
            "project-skills",
            ResourceKind::Skill,
            ResourceScope::Project,
            SourceTrust::Untrusted,
            configured_project_skills_root,
        ),
    ],
    DiscoveryPolicy::exclude_untrusted(),
)?;
let descriptions = catalog.resources(); // bounded name/description/provenance only
let selected = catalog.select_skill("review")?; // explicit instruction load
let instructions = selected.instructions();
let companion = selected.read_reference("references/checklist.md")?; // separate explicit read
```

Global and project resources with the same kind/name resolve deterministically: Project wins; within a scope, lexically smaller source ID wins, then source-relative path. The losing candidates remain visible as content-free `ShadowedDuplicate` diagnostics. Skills are directories containing `SKILL.md`; prompt templates are top-level `.md` files. Both require a YAML frontmatter block with bounded `name` and single-line `description` strings. Other frontmatter keys are ignored only after full-document YAML validation, including nested duplicate mapping keys. Metadata has a maximum zero-based value depth of 32, 1,024 expanded nodes (keys and values included), and 32 KiB of expanded string/tag bytes. Aliases consume the same shared budgets as literal values; excessive nesting, width, recursive aliases, or alias expansion produce a fixed malformed-frontmatter diagnostic. Invalid files are skipped independently with a typed diagnostic containing a safe source ID/path and fixed message, never the parser's source excerpt, file contents, absolute root, or OS error.

Discovery safely enumerates at most 512 entries per root and reads at most 8 KiB from each of at most 256 metadata files across the catalog. It parses only the frontmatter and stores no instructions or prompt body. The confined prefix API may read bytes after a short header within that fixed 8 KiB prefix, but these bytes are neither parsed, returned, nor retained as resource content; selected body bytes are fetched only by the explicit selection method. Selected skill/template files are UTF-8 and bounded (128 KiB total for a skill, 8 KiB header plus 64 KiB template body). Skill companion files are not scanned or automatically opened: the caller names one relative path through `SelectedSkill::read_reference`.

The public `ResourceMetadata` and `UntrustedContent` serialize provenance and `untrusted: true` alongside text. Provenance identifies source ID/scope/trust, resource kind/name, source-relative path, and a process-local catalog generation; no absolute source root is exposed. Source descriptions, selected skill instructions, referenced content, prompt templates, and rendered prompt text are all marked untrusted, even when the configured source trust is `Trusted`. No grant, tool execution, provider context injection, or name-triggered load is added. Protected path names are denied as described below; this is not a general secret-detection boundary. A consumer of this legacy API must call its selection method and carry provenance/untrusted markers into context; ADR-0005's future automatic discovery/lazy consumption is not restricted to the old owner-selection workflow.

Prompt interpolation is a separate typed operation on `SelectedPromptTemplate`: only `{{ascii_identifier}}` placeholders are recognized, `BTreeMap<String, String>` values are inserted literally once, and nested placeholder-looking input is not re-expanded. Malformed placeholders, missing/unused variables, excess variable count/size, and output overflow are typed errors. There is no shell, code, expression, or Markdown evaluation.

## Confinement and snapshot semantics

All source roots are passed explicitly and must be absolute. `demi-resources` uses the existing `demi_workspace::Workspace` pinned-root and relative-path APIs. Discovery uses its bounded regular-file prefix read; selected documents and references use its bounded reads. The workspace gate rejects traversal/ambiguous paths, symlink escape, special files and multi-link regular files; references are joined beneath their selected skill directory and resolved from the pinned source root at each use. Confinement alone is not protected-path policy: discovery, selected reads and references additionally reuse `demi_workspace::readonly::permits_unprotected_path`, extracted unchanged from `ReadOnly::allowed`. Every relative component is checked against that shared hidden/generated/dependency/secret-like-name filter. Ordinary references remain readable. This narrow helper does not authorize access, redact content, apply caller-specific ignores or `.gitignore`, or detect secrets under arbitrary ordinary names; those existing `ReadOnly` behaviors are not silently claimed for resources. This does not turn a source root into an ACL against another same-user process or make file contents an atomic snapshot.

`ResourceCatalog` is an immutable discovery manifest. `reload()` reopens the configured roots and creates a new manifest generation; `reconfigure()` replaces explicit source enablement/trust policy. The previous catalog retains its discovery list and pinned root handles, and already returned selected text is an owned immutable value. The process-local monotonically increasing generation identifies a manifest, not a durable source identity, content hash, or filesystem snapshot. Selection rereads the live file and checks that discovered name/description still match; changed metadata fails with `StaleDiscovery` and asks the caller to reload. A body-only edit with unchanged metadata can be observed by a later selection on an old catalog, because discovery intentionally does not hash/read full bodies. A reference is a distinct later filesystem read and can observe later file content. Consumers that need content pinning must retain selected bytes; full source-version/content-digest pinning is deferred.

`Workspace` filesystem operations currently work on Linux and fail closed on macOS. No macOS parity is claimed; no Windows implementation is added. Calls are synchronous and callers must offload source enumeration and reads from async/UI hot paths. This native API is trusted host code only, not a guest ABI, authenticated ACL, source installer, permission grant, or provider context integration.

## Parsing dependency

The crate uses exact `serde_yaml_ng = 0.10.0` rather than a handwritten partial YAML parser. The cached package declares MIT licensing and Rust 1.64 MSRV; the application remains on Rust 1.96.1 and `demi-core` remains at 1.89. The YAML parser uses Serde plus `indexmap`, `itoa`, `ryu`, and `unsafe-libyaml`; this lock update adds `serde_yaml_ng` and `unsafe-libyaml`, while the other graph packages were already locked. A parser is justified because frontmatter supports YAML quoting, escaping, duplicate/invalid syntax diagnostics, and typed scalar validation without ad hoc line parsing. The review fix also directly pins the already-locked `unsafe-libyaml = 0.2.11` backend (MIT, Rust 1.56) for a streaming event-depth/node guard: `serde_yaml_ng` buffers a whole document before invoking a Serde visitor, so a visitor alone does not stop deep-input parser work early. This adds no new package/version to the graph. The small private guard owns a heap-stable initialized parser, borrows only the bounded UTF-8 header, deletes each successful event and cleans up the parser on every exit; it never exposes parser pointers or diagnostics. A custom Serde seed then traverses all values with shared depth/node/string budgets and the YAML library's mapping-key identity, detecting duplicates even in ignored fields and complex keys. Only after validation does the original typed metadata extraction run, retaining its scalar semantics. This is a dependency selection rationale, not a complete release advisory/license audit or claim that parser code has received an independent security review.

## Fixture coverage and observed validation

Linux temporary fixtures cover global/project precedence and deterministic duplicate reporting; trusted/untrusted/disabled-source filtering; discovery versus selection; lazy relative reference loads; traversal, symlink and hardlink denials; immutable old discovery plus explicit generation-changing reload; malformed YAML without raw-content diagnostics while healthy resources continue; prompt/skill type separation; missing/malformed interpolation; untrusted injection-shaped text; and interpolation bounds. No test accesses real user config/workspaces or requires credentials/network.

Historical initial-worker evidence: on Linux x86_64, the candidate passed `cargo +1.96.1 fmt --all -- --check`, strict workspace Clippy (`--workspace --all-targets --locked -D warnings`), locked workspace tests, locked workspace build, `python3 scripts/smoke_tui.py`, focused `demi-resources` tests (13 passed), and Rust 1.89.0 `demi-core` tests. Both the 13-test `demi-resources` suite and `demi-workspace --lib` suite passed 20 repeated default-parallel runs. Validation used the existing local Cargo cache/offline mode; no live provider or external network was used. macOS was not executed. These are candidate-local historical totals.

<a id="round-1-review-fixes--worker-evidence-pending-fresh-review"></a>

### Round-1 review fixes — historical worker evidence

This heading and evidence preserve the status at the end of review round 1; the candidate later returned CLEAN, and the merged integration subsequently received exact CLEAN in round 1 with zero integration fixes. All four supplied findings were independently reproduced before production edits: eight new regression tests failed (one healthy YAML control passed). Protected `.env` references were accepted; protected skill directories appeared in discovery; duplicate and 3,500-level unknown YAML were accepted; a 65,537-byte body with a short header selected successfully; and an 8,192-byte prefix ending in `---` advertised a file whose actual line continued with `NOT_A_CLOSING_FENCE`.

Fixes reuse the shared protected-path filter above, validate the complete bounded YAML before extraction, explicitly enforce the 64 KiB body bound before template validation/copy, and accept an unterminated closing fence only at known actual EOF. The existing `ReadPrefix::truncated` API was sufficient; bounded/lazy reads are unchanged. A seed-only intermediate still took about 0.28 seconds for the deep ignored input because the upstream parser eagerly buffered events. The streaming guard rejects it early; the focused whole resource suite then completed in 0.03–0.06 seconds locally. These timings are diagnostic observations, not a stable performance guarantee.

Regressions cover shared-policy parity with existing ReadOnly reads, owner-ignore/secret narrowing remaining intact, protected names at multiple path depths plus ordinary references, protected skill/prompt discovery, duplicate unknown/nested/quoted/complex/alias keys, deep/wide fields, expanded-node/string budgets and recursive aliases, healthy nested/tagged/alias YAML, sanitized diagnostics with healthy-source continuation, exact/one-over template bodies with short/full-8-KiB headers, continued boundary lines, truncated CRLF, complete boundary LF/CRLF, and actual EOF.

Worker validation on Linux x86_64 (local cache, offline):

| Check | Observed result |
|---|---|
| Unmodified candidate `cargo +1.96.1 test --workspace --locked` | **376 passed** |
| Pre-fix `cargo +1.96.1 test -p demi-resources --locked review_` | **8 failed, 1 passed**, reproducing R1–R4 |
| Final `cargo +1.96.1 fmt --all -- --check` | Pass |
| Final `cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings` | Pass |
| Final `cargo +1.96.1 test --workspace --locked` | **389 passed** (13 additional tests) |
| Final `cargo +1.96.1 build --workspace --locked` | Pass |
| Final `cargo +1.89.0 test -p demi-core --locked` | **162 passed** |
| Final `python3 scripts/smoke_tui.py` | Pass |
| 20 default-parallel repetitions each | **25 resource**, **25 workspace-library**, **6 ReadOnly** tests per run, all pass |

Local transcripts are under `/tmp/dmi013-round1/` (baseline/final workspace, pre-fix regressions, repeated suites, fmt/Clippy/build/core-MSRV/PTY). Initial strict Clippy caught the new backend alias dropping `unsafe` from its name and a redundant fixture `vec!`; both were corrected before the final passing checks. No provider-loopback failures were observed in either full run; historical intermittency is not diagnosed or claimed fixed. No real credentials, live provider, external network, actual user workspace/configuration, macOS or unchanged spike execution. Shared `STATUS.md`/roadmap and jj history were not changed by this original candidate worker. The parent-observed combined Linux integration passes Rust 1.96.1 fmt, strict workspace Clippy, **425 locked workspace tests**, build and Unix PTY, plus Rust 1.89.0 `demi-core` **189 tests**; no integration failures were observed. Parent also passed 20 default-parallel repetitions each of five focused binaries (100 suite runs / 1,280 checks). Worker-reported repetitions across 12 focused suites (**2,660 checks**) are distinct evidence, not parent repeats. Fresh independent Sol xhigh review of the merged integration (`uqtozrup`, against `ff0eefbe`) returned exact CLEAN in round 1 with zero integration fixes. The accepted API remains native-only with no automatic provider-context consumer; the current consumer uses explicit provenance-preserving selection, while ADR-0005 replaces explicit-only product consumption.
