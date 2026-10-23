// S1 spike harness: render replayed transcripts with Pi's exported components, offscreen, no AgentSession.
import { mkdtempSync, readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
const outDir = join(root, "out");
mkdirSync(outDir, { recursive: true });

// Isolate Pi's agent dir BEFORE importing the package (it resolves config paths lazily, but be safe).
const agentDir = mkdtempSync(join(tmpdir(), "demi-s1-agentdir-"));
process.env.PI_CODING_AGENT_DIR = agentDir;
const cwd = "/tmp/demi-s1-cwd"; // does not exist on purpose: renderers must not need real files
const WIDTH = 100;

const t0 = performance.now();
const tui = await import("@earendil-works/pi-tui");
const pi = await import("@earendil-works/pi-coding-agent");
const importMs = performance.now() - t0;
const { Container, Spacer, visibleWidth } = tui as any;
const { AssistantMessageComponent, ToolExecutionComponent, UserMessageComponent, initTheme, getMarkdownTheme,
  createReadToolDefinition, createEditToolDefinition, createBashToolDefinition, createWriteToolDefinition } = pi as any;
const { claudeToPi } = await import("./claude-to-pi.ts");

initTheme("dark"); // required: renderers use a module-global theme
// Key hints ("ctrl+o to expand") resolve app.* ids through pi-tui's global keybindings; register the one renderers use.
(tui as any).setKeybindings(new (tui as any).KeybindingsManager({ ...(tui as any).TUI_KEYBINDINGS,
  "app.tools.expand": { defaultKeys: "ctrl+o", description: "Expand tool output" } }));
let renderRequests = 0;
const ui = { requestRender() { renderRequests++; } }; // only method ToolExecutionComponent calls on TUI
const defs: Record<string, any> = {
  read: createReadToolDefinition(cwd), edit: createEditToolDefinition(cwd),
  bash: createBashToolDefinition(cwd), write: createWriteToolDefinition(cwd),
};
const md = getMarkdownTheme();
const tick = () => new Promise((r) => setTimeout(r, 20));
const strip = (s: string) => s.replace(/\x1b\[[0-9;:?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b_[^\x1b]*\x1b\\/g, "");

interface Opts { expanded: boolean; hideThinking: boolean }
/** Rebuild a transcript Container from pi-ai messages, mirroring interactive-mode's renderSessionContext. */
function buildTranscript(messages: any[], o: Opts) {
  const chat = new Container();
  const pending = new Map<string, any>();
  for (const m of messages) {
    if (m.role === "user") {
      const text = typeof m.content === "string" ? m.content : m.content.filter((c: any) => c.type === "text").map((c: any) => c.text).join("\n");
      chat.addChild(new Spacer(1));
      chat.addChild(new UserMessageComponent(text, md));
    } else if (m.role === "assistant") {
      chat.addChild(new AssistantMessageComponent(m, o.hideThinking, md));
      for (const c of m.content) if (c.type === "toolCall") {
        const comp = new ToolExecutionComponent(c.name, c.id, c.arguments, { showImages: false }, defs[c.name], ui, cwd);
        comp.setExpanded(o.expanded);
        chat.addChild(comp);
        pending.set(c.id, comp);
      }
    } else if (m.role === "toolResult") {
      pending.get(m.toolCallId)?.updateResult(m);
      pending.delete(m.toolCallId);
    }
  }
  return chat;
}

const results: Record<string, any> = {};
function emit(name: string, lines: string[]) {
  const over = lines.filter((l) => visibleWidth(l) > WIDTH).length;
  writeFileSync(join(outDir, `${name}.ansi.txt`), lines.join("\n") + "\n");
  writeFileSync(join(outDir, `${name}.txt`), lines.map(strip).join("\n") + "\n");
  results[name] = { lines: lines.length, overWidth: over };
}

async function renderCase(name: string, messages: any[], o: Opts) {
  const c = buildTranscript(messages, o);
  c.render(WIDTH); await tick(); // let async renderer work (e.g. previews) settle
  const t = performance.now();
  const lines = c.render(WIDTH);
  results[name + ":renderMs"] = +(performance.now() - t).toFixed(2);
  emit(name, lines);
}

const piMsgs = JSON.parse(readFileSync(join(root, "fixtures/pi-transcript.json"), "utf8"));
const claudeRecs = readFileSync(join(root, "fixtures/claude-stream.jsonl"), "utf8").trim().split("\n").map((l) => JSON.parse(l));
const claudeMsgs = claudeToPi(claudeRecs);
writeFileSync(join(outDir, "claude-converted.json"), JSON.stringify(claudeMsgs, null, 2));

await renderCase("pi-collapsed", piMsgs, { expanded: false, hideThinking: false });
await renderCase("pi-expanded", piMsgs, { expanded: true, hideThinking: false });
await renderCase("pi-thinking-hidden", piMsgs, { expanded: false, hideThinking: true });
await renderCase("claude-collapsed", claudeMsgs, { expanded: false, hideThinking: false });
await renderCase("claude-expanded", claudeMsgs, { expanded: true, hideThinking: false });

// --- Streaming simulation: assistant text deltas, tool-arg streaming, partial tool output, then final.
{
  const final = piMsgs[piMsgs.length - 1];
  const fullText: string = final.content[1].text;
  const chat = new Container();
  const am = new AssistantMessageComponent(undefined, false, md);
  chat.addChild(am);
  const frames: string[] = [];
  for (const cut of [0, 12, 60, 140, fullText.length]) {
    const partial = { ...final, stopReason: "pending", content: [final.content[0], { type: "text", text: fullText.slice(0, cut) }] };
    am.updateContent(partial, true);
    frames.push(`--- text frame cut=${cut} ---`, ...chat.render(WIDTH));
  }
  am.updateContent(final, false);
  frames.push("--- final ---", ...chat.render(WIDTH));

  // Tool call whose args stream in, then partial output, then final result.
  const bash = new ToolExecutionComponent("bash", "s1", { command: "npm te" }, { showImages: false }, defs.bash, ui, cwd);
  chat.addChild(bash);
  frames.push("--- bash partial args ---", ...bash.render(WIDTH));
  bash.updateArgs({ command: "npm test -- range" }); bash.setArgsComplete(); bash.markExecutionStarted();
  bash.updateResult({ content: [{ type: "text", text: "▶ range\n  ✔ returns n items" }], isError: false }, true);
  frames.push("--- bash partial output ---", ...bash.render(WIDTH));
  bash.updateResult({ content: [{ type: "text", text: "▶ range\n  ✔ returns n items\nℹ pass 7" }], isError: false, durationMs: 1234 }, false);
  frames.push("--- bash final ---", ...bash.render(WIDTH));

  // Edit with complete args and NO result yet: the renderer computes a preview by reading the file from cwd.
  const ed = new ToolExecutionComponent("edit", "s2", { path: "src/range.ts" }, { showImages: false }, defs.edit, ui, cwd);
  ed.updateArgs(piMsgs[3].content[1].arguments); ed.setArgsComplete();
  await tick();
  frames.push("--- edit argsComplete, before result (preview reads file in cwd) ---", ...ed.render(WIDTH));
  ed.updateResult(piMsgs[4]);
  frames.push("--- edit final ---", ...ed.render(WIDTH));
  emit("streaming", frames);
}

// Width sanity at 40 cols too.
emit("pi-collapsed-w40", buildTranscript(piMsgs, { expanded: false, hideThinking: false }).render(40));

const fsLog: string[] = (globalThis as any).__fsLog ?? [];
const summary = {
  importMs: +importMs.toFixed(1), rssMB: +(process.memoryUsage().rss / 1048576).toFixed(1), renderRequests,
  agentDir, results, fsWrites: fsLog.filter((l) => l.startsWith("WRITE")), fsReadsOutsideNodeModules: [...new Set(fsLog.filter((l) => l.startsWith("read")))],
};
writeFileSync(join(outDir, "summary.json"), JSON.stringify(summary, null, 2));
console.log(JSON.stringify(summary, null, 2));
process.exit(0); // bash timer interval may be pending
