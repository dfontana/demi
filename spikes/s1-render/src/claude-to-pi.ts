// Converts Claude Code stream-json records (Anthropic content blocks) into pi-ai message shapes.
// Throwaway spike code: only the subset needed by the fixture plus the common built-in tools.
import { generateDiffString } from "@earendil-works/pi-coding-agent";

type Block = { type: string; [k: string]: any };
type PiMsg = Record<string, any>;

const ZERO_USAGE = {
  input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
};

/** Claude tool name + input -> Pi tool name + arguments understood by Pi's built-in renderers. */
export function mapToolCall(name: string, input: any): { name: string; arguments: any } {
  switch (name) {
    case "Edit":
      return { name: "edit", arguments: { path: input.file_path, edits: [{ oldText: input.old_string, newText: input.new_string }] } };
    case "MultiEdit":
      return {
        name: "edit",
        arguments: { path: input.file_path, edits: (input.edits ?? []).map((e: any) => ({ oldText: e.old_string, newText: e.new_string })) },
      };
    case "Write":
      return { name: "write", arguments: { path: input.file_path, content: input.content } };
    case "Read":
      return { name: "read", arguments: { path: input.file_path, offset: input.offset, limit: input.limit } };
    case "Bash":
      return { name: "bash", arguments: { command: input.command, timeout: input.timeout ? input.timeout / 1000 : undefined } };
    case "Grep":
      return { name: "grep", arguments: { pattern: input.pattern, path: input.path, glob: input.glob } };
    case "Glob":
      return { name: "find", arguments: { pattern: input.pattern, path: input.path } };
    default:
      return { name, arguments: input ?? {} }; // unknown/MCP: generic fallback renderer
  }
}

function resultText(content: any): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) return content.filter((c) => c.type === "text").map((c) => c.text).join("\n");
  return "";
}

/** Tool-specific result post-processing so Pi's renderers get what they expect. */
function mapToolResult(piName: string, args: any, block: Block): { content: any[]; details?: any } {
  let text = resultText(block.content);
  if (piName === "read") text = text.replace(/^ *\d+\t/gm, ""); // strip Claude's cat -n gutter
  if (piName === "edit" && !block.is_error) {
    // Claude results carry no diff; synthesize one from the edit snippets (line numbers are snippet-relative).
    const diffs = args.edits.map((e: any) => generateDiffString(e.oldText, e.newText));
    return { content: [{ type: "text", text }], details: { diff: diffs.map((d: any) => d.diff).join("\n…\n"), firstChangedLine: diffs[0]?.firstChangedLine } };
  }
  return { content: [{ type: "text", text }] };
}

export function claudeToPi(records: any[]): PiMsg[] {
  const out: PiMsg[] = [];
  const calls = new Map<string, { name: string; arguments: any }>();
  let ts = 1_760_000_000_000;
  for (const rec of records) {
    ts += 1000;
    if (rec.type === "assistant") {
      const content = (rec.message.content as Block[]).flatMap((b): any[] => {
        if (b.type === "text") return [{ type: "text", text: b.text }];
        if (b.type === "thinking") return [{ type: "thinking", thinking: b.thinking, thinkingSignature: b.signature }];
        if (b.type === "redacted_thinking") return [{ type: "thinking", thinking: "", redacted: true, thinkingSignature: b.data }];
        if (b.type === "tool_use") {
          const mapped = mapToolCall(b.name, b.input);
          calls.set(b.id, mapped);
          return [{ type: "toolCall", id: b.id, name: mapped.name, arguments: mapped.arguments }];
        }
        return [];
      });
      const sr = rec.message.stop_reason;
      out.push({
        role: "assistant", content, api: "anthropic-messages", provider: "claude-code", model: rec.message.model ?? "claude",
        usage: ZERO_USAGE, stopReason: sr === "tool_use" ? "toolUse" : sr === "max_tokens" ? "length" : "stop", timestamp: ts,
      });
    } else if (rec.type === "user") {
      const c = rec.message.content;
      if (typeof c === "string") { out.push({ role: "user", content: [{ type: "text", text: c }], timestamp: ts }); continue; }
      const texts = (c as Block[]).filter((b) => b.type === "text");
      if (texts.length) out.push({ role: "user", content: texts.map((b) => ({ type: "text", text: b.text })), timestamp: ts });
      for (const b of (c as Block[]).filter((b) => b.type === "tool_result")) {
        const call = calls.get(b.tool_use_id) ?? { name: "unknown", arguments: {} };
        const r = mapToolResult(call.name, call.arguments, b);
        out.push({ role: "toolResult", toolCallId: b.tool_use_id, toolName: call.name, isError: !!b.is_error, timestamp: ts, ...r });
      }
    }
    // system/result/stream_event records are not transcript content.
  }
  return out;
}
