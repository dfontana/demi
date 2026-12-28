import { createHash } from "node:crypto";
import type { AgentEndEvent, ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import type { ProjectOriginObserver } from "./project-origin.ts";
import type { ProjectAuthority, ReportCheck } from "./protocol.ts";
import { isRecord } from "./util.ts";

const STATUS_KEY = "demi.project_report.v1";
const CORRECTION_TYPE = "demi-project-report-correction";
const CHECK_TIMEOUT_MS = 1_000;
const OUTCOME_INSTRUCTIONS = "Begin with exactly one first line: Outcome: complete, Outcome: chat, or Outcome: blocked. Use complete for a finished work report, chat for an ordinary reply, or blocked when work cannot finish. Follow that line with a nonempty answer. Do not claim unfinished work is complete.";
// Keep ask-first guidance out of CORRECTION: the adapter witnesses the exact formatting reminder.
const REPORT_PROMPT = `You are the direct project lead. If you cannot continue without a specific decision or input, prefer one concise \`ask_user_question\` when available instead of ending the turn to ask in prose. Let Demi route it. Do not reconfirm clear instructions or repeat an open or declined question.
If you still have to stop, including when asking is unavailable or inappropriate, use Outcome: blocked. State the blocker and exactly what would let work resume. This is a handoff, not a live question.
Use this format for your final answer to this Demi project turn. ${OUTCOME_INSTRUCTIONS} Your final answer is the report; do not send a second copy.`;
const CORRECTION = `Restate your final answer now, without doing more work. ${OUTCOME_INSTRUCTIONS}`;

type AgentMessage = AgentEndEvent["messages"][number];
type Final = { id: string; text: string };
interface Run {
  prompt: string;
  authority?: ProjectAuthority;
  started?: boolean;
  opened?: boolean;
  steers: string[];
  consumedSteers: number;
  needsAssistant?: boolean;
  final?: Final;
  ended?: boolean;
  corrected?: boolean;
  correctionParent?: string;
  digest?: string;
}

/** Match the Rust reader: LF or CRLF, exact first line, nonblank body. */
function validOutcome(text: string): boolean {
  const newline = text.indexOf("\n");
  if (newline < 0) return false;
  const header = text.slice(0, newline).replace(/\r$/, "");
  return ["Outcome: complete", "Outcome: chat", "Outcome: blocked"].includes(header)
    && /\P{White_Space}/u.test(text.slice(newline + 1));
}

function userText(message?: AgentMessage): string | undefined {
  if (message?.role !== "user") return;
  const content = message.content;
  return typeof content === "string" ? content
    : Array.isArray(content) && content.length === 1 && content[0]?.type === "text" && typeof content[0].text === "string"
    ? content[0].text : undefined;
}

function matchesSteeredManifest(run: Run, messages: AgentMessage[]): boolean {
  if (run.consumedSteers !== run.steers.length) return false;
  let found = 0;
  for (const message of messages) {
    if (message?.role === "user") {
      if (found === run.steers.length || userText(message) !== run.steers[found++]) return false;
    } else if (message?.role !== "assistant" && message?.role !== "toolResult") return false;
  }
  return found === run.steers.length;
}

function terminalText(message?: AgentMessage): string | undefined {
  if (message?.role !== "assistant" || message.stopReason !== "stop"
      || !message.content.every((block) => block.type === "text" || block.type === "thinking")) return;
  // Same separator as Pi codec's text_of(); do not normalize text for hashing.
  return message.content.flatMap((block) => block.type === "text" ? [block.text] : []).join("\n");
}

function extensionData(entry: { type: string; customType?: string }): boolean {
  return entry.type === "custom" && typeof entry.customType === "string"
    && !!entry.customType.trim() && !/^demi/i.test(entry.customType.trim());
}

// Pi appends bookkeeping on the active branch even after the assistant.
// Follow only that exact parent chain; never search history for matching text
// or step over a message (including hidden custom_message), edit or compaction.
function contentLeaf(ctx: ExtensionContext, from?: string | null) {
  const session = ctx.sessionManager;
  let entry = from === undefined ? session.getLeafEntry() : from && session.getEntry?.(from);
  const seen = new Set<string>();
  while (entry && (extensionData(entry) || entry.type === "usage" || entry.type === "label" || entry.type === "session_info")) {
    if (!entry.parentId || seen.has(entry.id)) return;
    seen.add(entry.id);
    entry = session.getEntry?.(entry.parentId);
  }
  return entry || undefined;
}

function ownsLeaf(ctx: ExtensionContext, final?: Final): final is Final {
  const leaf = contentLeaf(ctx);
  return final !== undefined && leaf?.id === final.id && leaf.type === "message"
    && terminalText(leaf.message) === final.text;
}

function matchesAuthority(a: ProjectAuthority, b: ProjectAuthority): boolean {
  return a.leadId === b.leadId && a.directorId === b.directorId && a.revision === b.revision && a.handler === b.handler;
}

/** Registered only for headless worker launches. The daemon, not a role or
 * guessed ancestry, identifies direct leads and checks the live branch. */
export function registerProjectReport(
  pi: ExtensionAPI, agentId: string, lookup: (signal: AbortSignal) => Promise<ReportCheck | null>,
): ProjectOriginObserver {
  let rpcInput: string | null | undefined;
  let run: Run | undefined;

  async function check(ctx: ExtensionContext): Promise<ReportCheck | undefined> {
    const deadline = AbortSignal.timeout(CHECK_TIMEOUT_MS);
    const signal = ctx.signal ? AbortSignal.any([deadline, ctx.signal]) : deadline;
    try {
      const value: unknown = await lookup(signal);
      if (signal.aborted || !isRecord(value) || !isRecord(value.authority) || typeof value.eligible !== "boolean") return;
      const { leadId, directorId, revision, handler } = value.authority;
      if (leadId !== agentId || typeof directorId !== "string" || !directorId || directorId === leadId
          || typeof revision !== "number" || !Number.isSafeInteger(revision) || revision < 0
          || (handler !== "owner" && handler !== "director")) return;
      return { authority: { leadId, directorId, revision, handler }, eligible: value.eligible };
    } catch { /* Older/unavailable daemon: leave the ordinary run alone. */ }
  }

  pi.on("input", (event, ctx) => {
    if (ctx.mode !== "rpc") return;
    if (!ctx.isIdle()) {
      rpcInput = undefined;
      // Observe only ordinary RPC steers in the original, already-open segment.
      // The adapter separately proves exact Demi queue receipt IDs and origins.
      if (run?.opened && !run.ended && !run.corrected && !run.final
          && event.source === "rpc" && event.streamingBehavior === "steer"
          && (event.images === undefined || (Array.isArray(event.images) && event.images.length === 0))
          && typeof event.text === "string" && event.text.trim() && !event.text.trimStart().startsWith("/")
          && !run.steers.includes(event.text, run.consumedSteers)) {
        run.steers.push(event.text);
        return;
      }
      run = undefined;
    } else {
      run = undefined;
      // Two overlapping idle input preflights may carry identical text. Do not
      // pick either one; the next preparation must consume the ambiguity.
      rpcInput = rpcInput === undefined && event.source === "rpc" && event.streamingBehavior === undefined
        && !event.images?.length ? event.text : null;
    }
  });
  pi.on("agent_start", (_event, ctx) => {
    if (ctx.mode !== "rpc" || !run) return;
    if (run.started) {
      // Only the exact continuation we requested can reuse the outer attempt.
      const leaf = contentLeaf(ctx);
      if (!run.correctionParent || leaf?.type !== "custom_message"
          || (leaf.parentId !== run.correctionParent && contentLeaf(ctx, leaf.parentId)?.id !== run.correctionParent)
          || leaf.customType !== CORRECTION_TYPE || leaf.content !== CORRECTION || leaf.display !== false) {
        run = undefined;
        return;
      }
      run.correctionParent = undefined;
      run.final = undefined;
      run.ended = false;
    }
    run.started = true;
  });
  pi.on("message_start", ({ message }, ctx) => {
    if (ctx.mode !== "rpc" || !run?.started) return;
    switch (message.role) {
      case "system": if (!run.opened) return; break;
      case "user": {
        const text = userText(message);
        if (!run.opened && text === run.prompt) {
          run.opened = true;
          return;
        }
        if (run.opened && !run.ended && !run.corrected && run.consumedSteers < run.steers.length
            && text === run.steers[run.consumedSteers]) {
          ++run.consumedSteers;
          // A steer queued during generation can be consumed after a prior
          // tool-free stop. Only a new assistant after this user can qualify.
          run.final = undefined;
          run.needsAssistant = true;
          return;
        }
        break;
      }
      case "assistant":
        if (run.opened && !run.ended) {
          if (run.consumedSteers > 0) run.final = undefined;
          run.needsAssistant = false;
          return;
        }
        break;
      case "toolResult": if (run.opened && !run.ended) return; break;
    }
    run = undefined;
  });
  pi.on("turn_end", (event, ctx) => {
    if (ctx.mode !== "rpc" || !run?.opened || run.ended || run.needsAssistant) return;
    const text = event.outcome === "completed" && event.toolResults.length === 0 ? terminalText(event.message) : undefined;
    run.final = text !== undefined && event.messageEntryId ? { id: event.messageEntryId, text } : undefined;
  });
  pi.on("agent_end", ({ messages }, ctx) => {
    if (ctx.mode !== "rpc" || !run?.opened) return;
    const first = messages[0]?.role === "system" ? 1 : 0;
    // message_end handlers can replace what message_start showed. Verify the
    // finalized opening and every consumed steer in the original manifest.
    if ((!run.corrected && userText(messages[first]) !== run.prompt) || run.ended
        || (run.steers.length > 0 && !matchesSteeredManifest(run, messages.slice(first + 1)))
        || !ownsLeaf(ctx, run.final) || terminalText(messages.at(-1)) !== run.final.text) run = undefined;
    else run.ended = true;
  });
  pi.on("agent_before_settle", async (event, ctx) => {
    const active = run;
    if (ctx.mode !== "rpc" || !active?.authority || !active.ended || active.correctionParent || !ownsLeaf(ctx, active.final)
        || event.outcome !== "completed" || !event.entries?.every(extensionData) || event.continue !== false
        || event.context?.pendingMessages?.length !== 0
        || ctx.hasPendingMessages() || ctx.signal?.aborted) return;
    const current = await check(ctx);
    if (run !== active || !current?.eligible || !matchesAuthority(current.authority, active.authority)
        || !ownsLeaf(ctx, active.final) || ctx.hasPendingMessages() || ctx.signal?.aborted) return;
    if (!active.corrected && active.steers.length === 0 && !validOutcome(active.final.text)) {
      active.corrected = true;
      active.correctionParent = active.final.id;
      // Pi replaces the whole draft list with this return value.
      return { entries: [...event.entries, { type: "custom_message", customType: CORRECTION_TYPE, content: CORRECTION, display: false }], continue: true };
    }
    active.digest = createHash("sha256").update(active.final.text, "utf8").digest("hex");
  });
  return {
    async prepare(event, ctx) {
      const opening = rpcInput;
      rpcInput = undefined;
      // Reject changed/expanded openings, non-RPC input and old contexts lacking
      // persisted leaf support rather than inferring an opening from history.
      if (event.messageType !== "user" || typeof opening !== "string" || opening !== event.prompt || event.images?.length
          || !event.systemPromptOptions?.sections || typeof ctx.sessionManager.getLeafEntry !== "function") return;
      const active: Run = { prompt: opening, steers: [], consumedSteers: 0 };
      run = active;
      const current = await check(ctx);
      if (run !== active || !current) return;
      active.authority = current.authority;
      event.systemPromptOptions.sections.demi_project_report = REPORT_PROMPT;
    },
    settled(event, ctx, identity) {
      const active = run;
      run = undefined;
      if (event.aborted === false && active?.authority && active.digest && !ctx.hasPendingMessages() && ownsLeaf(ctx, active.final)) {
        ctx.ui.setStatus(STATUS_KEY, JSON.stringify({ ...identity, authority: active.authority, digest: active.digest }));
      }
    },
    fence() { rpcInput = undefined; run = undefined; },
  };
}
