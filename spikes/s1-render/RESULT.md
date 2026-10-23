# S1 spike: render transcripts offscreen with Pi's exported components

**Verdict: works, with caveats.** Pi's `AssistantMessageComponent`, `ToolExecutionComponent`, and
`UserMessageComponent` render a transcript from replayed JSON, with no `AgentSession`, no `TUI`
instance, and no `~/.pi` access. They render offscreen through `Container.render(100) → string[]`.
Streaming (text deltas, tool-arg deltas, partial tool output, then final) works through the public
methods. A Claude Code stream-json transcript converts to pi-ai shapes in about 90 lines and renders
with Pi's edit, read, and bash renderers. Unknown or MCP tools fall back to Pi's generic renderer.

## Versions and environment
- `@earendil-works/pi-tui@1.4.0` and `@earendil-works/pi-coding-agent@1.4.0` (latest on npm, pinned
  exactly). This pulls pi-ai, pi-agent-core, pi-codemode, and pi-mcp 1.4.0: 78 top-level packages
  and 151 MB in `node_modules`.
- Node v26.11.1 runs the `.ts` files directly through native type stripping. No tsx is needed.
  `package.json` needs `"type": "module"`.
- Run with `npm run render`. This runs `node --import ./src/fswatch.mjs src/render.ts`.

## Files and code size
| file | lines | purpose |
|---|---|---|
| `src/claude-to-pi.ts` | 93 | Claude stream-json → pi-ai `user`/`assistant`/`toolResult` messages |
| `src/render.ts` | 141 | harness: builds the transcript the same way as `interactive-mode.renderSessionContext`, plus the streaming simulation |
| `src/fswatch.mjs` | 13 | preload that logs fs reads and writes outside `node_modules` |
| `src/bench-import.mjs`, `src/bench-deep.mjs` | 17 | import-cost benchmarks |
| `fixtures/pi-transcript.json`, `fixtures/claude-stream.jsonl` | 38 | hand-written synthetic fixtures |
| `out/*.ansi.txt`, `out/*.txt` | n/a | rendered output with ANSI kept, and a stripped version (collapsed, expanded, thinking-hidden, Claude, streaming, width 40) |

The real transcript seam (replay, plus the tool-call→result pairing) is about 25 lines of `render.ts`.

## What it takes to construct the components
- `initTheme("dark")` must run once. Renderers read a module-global `theme`, and it loads the
  bundled `dark.json` from the package.
- `new UserMessageComponent(text, getMarkdownTheme())`
- `new AssistantMessageComponent(msg | undefined, hideThinking, getMarkdownTheme())`, then
  `updateContent(msg, isStreaming)` and `setHideThinkingBlock(bool)`.
- `new ToolExecutionComponent(name, toolCallId, args, {showImages:false}, toolDef, ui, cwd)`, then
  `updateArgs`, `setArgsComplete`, `markExecutionStarted`, `updateResult(result, isPartial)`, and
  `setExpanded`.
  - `ui` can be a stub `{ requestRender(){} }`. That is the only `TUI` method it calls without
    images. Production code would pass the real `TUI`.
  - `toolDef`: the root does **not** export the renderer-only `createAllToolRenderers` or
    `withBuiltInRenderers`. I used `create{Read,Edit,Bash,Write}ToolDefinition(cwd)`. These carry
    `execute`, but nothing calls it. Passing `undefined` gives the generic fallback (tool name, JSON
    args, text output).
  - `cwd` is used to display paths and to compute the edit preview (see side effects).
- Key hints show as "( to expand)" until you register the app keybinding in pi-tui's global
  manager: `setKeybindings(new KeybindingsManager({...TUI_KEYBINDINGS, "app.tools.expand": {defaultKeys:"ctrl+o"}}))`.
- Replayed `toolResult` messages pass straight into `updateResult(msg)`, the same way Pi's own
  replay does it.

## Side effects observed (fs preload log, plus `find ~/.pi -newer marker`)
- **No writes** anywhere by Pi code, and nothing read from or written to `~/.pi`.
  `PI_CODING_AGENT_DIR` pointed at a temp dir that stayed empty. Nothing under `$HOME` was touched.
- **One read:** with an `edit` tool call, `setArgsComplete()` before a result exists makes
  `editRenderers.renderCall` run `computeEditsDiff(path, edits, cwd)`. That does `access` and
  `readFile` on the real file to show a live diff preview. With a missing cwd it renders
  `Could not edit file: … ENOENT` until the result's `details.diff` replaces it. Replay never calls
  `setArgsComplete`, so a replay does no fs access. Live, this reads the agent's worktree, which is
  harmless and read-only, but it gives a misleading preview once the edit has already been applied
  (oldText no longer matches).
- **Timer:** a partial result with `markExecutionStarted()` starts a `setInterval(invalidate, 1000)`
  for "Elapsed Ns". The final, non-partial result clears it. Components dropped mid-stream leak the
  interval, which keeps the process alive.
- Output is 24-bit color SGR only, with no OSC 8 hyperlinks in this environment. Every line at
  widths 100 and 40 is at or under the requested width, checked with `visibleWidth`.

## Timings and RSS (Node 26.11.1, cold process, 5 runs)
| import | time | RSS |
|---|---|---|
| baseline (`node:fs`) | 4 ms | 47 MB |
| (a) `@earendil-works/pi-tui` | 124–125 ms | 62 MB |
| (b) `@earendil-works/pi-coding-agent` root | 926–1322 ms (about 1.0 s typical) | 128–131 MB |
| (c) deep file-path import of only the render modules (assistant-message, tool-execution, user-message, renderers/index, theme) | 200 ms | 70 MB |

(c) bypasses the `exports` map through absolute `file://` URLs. It works, but it is unsupported.
Rendering is cheap: each full transcript re-render took 0.07–0.3 ms after the first render.

## Problems and caveats
1. **Edit diffs for Claude:** Claude's Edit result has no diff. The converter synthesizes
   `details.diff` with `generateDiffString(old_string, new_string)`, so line numbers count from the
   start of the snippet (`-1`/`+1`), not from the start of the file. To get real line numbers, use
   the post-edit file plus `structuredPatch` from Claude's `tool_use_result` when it is present, or
   accept snippet-relative numbers.
2. **Absolute paths:** `shortenPath` only collapses `~`. Claude's absolute `file_path` shows in full,
   so the converter should make paths relative to the session cwd.
3. **Read gutter:** Claude's Read output has `cat -n` gutters (`     1\t`). The converter strips them.
4. **Partial markdown:** during streaming, tables and fences render raw until they close (see
   `out/streaming.txt`). Pi's live TUI behaves the same way.
5. **API surface:** these are interactive-mode internals that happen to be exported. Constructor
   signatures are positional and long, and the renderer-only registry is not exported. Pin exact
   versions and keep one Demi module that owns every call site.
6. Thinking-hidden mode shows a fixed `Thinking...` label, which `setHiddenThinkingLabel` can change.
   Redacted thinking was not exercised visually.

## Recommendation for Demi's transcript view seam
- Adopt B1. Keep one module, `tui/transcript/pi-render.ts`, that maps Demi `TranscriptItem` to
  pi-ai messages and owns every Pi component constructor. Treat it as the single place that breaks
  when Pi changes.
- Map Claude to pi-ai inside that module, using the tool-name table and argument renames shown in
  `claude-to-pi.ts`. Make paths relative and synthesize `details.diff`.
- During live streaming, do **not** call `setArgsComplete()` for `edit` unless the cwd is the real
  worktree and the edit has not been applied yet. Otherwise skip it and wait for the result diff.
- Always deliver a final result, or dispose tool components, so the elapsed timer gets cleared.
- Startup: lazy-load `pi-coding-agent` after the first frame, or ask upstream to export a
  `./render` subpath (renderers plus components plus theme). Measured here: about 1.0 s and
  130 MB for the full root import, versus 0.2 s and 70 MB for the render subset alone.

## Excerpt (out/pi-collapsed.txt, stripped, trailing spaces trimmed)
```
 Let me look at the file first.

 read src/range.ts

 The loop uses <=, so range(3) yields four items. Fixing:

 edit src/range.ts

   1 export function range(n: number): number[] {
   2   const out: number[] = [];
 - 3   for (let i = 0; i <= n; i++) {
 + 3   for (let i = 0; i < n; i++) {
   4     out.push(i);

 $ npm test -- range

 ... (10 earlier lines, ctrl+o to expand)
   ✔ no duplicates (0.1ms)
 ℹ pass 7
 ┌─────────────────┬────────┬───────┐
 │ Check           │ Before │ After │
 ├─────────────────┼────────┼───────┤
 │ range(3).length │ 4      │ 3     │
```
Claude Edit through the converter (out/claude-expanded.txt):
```
 edit /tmp/demi-s1-cwd/greet.py
 -1 def greet(name):
 -2     return f"Hello {name}"
 +1 def greet(name: str) -> str:
 +2     return f"Hi, {name}!"
```
