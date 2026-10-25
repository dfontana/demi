import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { SessionTraceRecord } from "./generated.ts";
import { appendFile } from "node:fs/promises";

/** M1 only: no tools, sockets, prompts, or harness behavior. */
export default function demiBridge(pi: ExtensionAPI) {
  const path = process.env.DEMI_SESSION_TRACE;
  if (!path) return;
  // A Pi-spawned child may inherit the parent's environment. Only the first
  // Pi process may write this trace; child sessions must not become outer drift.
  const owner = process.env.DEMI_SESSION_TRACE_OWNER;
  if (owner && owner !== String(process.pid)) return;
  process.env.DEMI_SESSION_TRACE_OWNER = String(process.pid);
  const append = async (record: SessionTraceRecord) => {
    // Await the append so session switches are recorded in Pi's event order.
    // JSON.stringify escapes embedded LF, leaving strict JSONL framing.
    await appendFile(path, `${JSON.stringify(record)}\n`, { mode: 0o600 });
  };
  pi.on("session_start", async (event, ctx) => {
    await append({
      event: "session_start", at: Date.now(), reason: event.reason,
      sessionFile: ctx.sessionManager.getSessionFile() ?? null,
      previousSessionFile: event.previousSessionFile ?? null,
    });
  });
  pi.on("session_shutdown", async (event, ctx) => {
    await append({
      event: "session_shutdown", at: Date.now(), reason: event.reason,
      sessionFile: ctx.sessionManager.getSessionFile() ?? null,
      previousSessionFile: null,
    });
  });
}
