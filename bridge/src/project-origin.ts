import { randomUUID } from "node:crypto";
import type { AgentSettledEvent, BeforeAgentStartEvent, ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

// Private Pi stdout/journal marker; the adapter consumes it, not a client UI.
const STATUS_KEY = "demi.project_origin.v1";

export interface ProjectOriginAttempt { epoch: string; attempt: number }

export interface ProjectOriginObserver {
  prepare(event: BeforeAgentStartEvent, ctx: ExtensionContext): void | Promise<void>;
  settled(event: AgentSettledEvent, ctx: ExtensionContext, identity: ProjectOriginAttempt): void;
  fence(): void;
}

/** Witness all outer run attempts in headless Demi agent sessions, including
 * those started by other extensions. The RPC prompt receipt alone can precede a
 * failure to acquire the actual agent loop if two prompt preflights overlapped. */
export function registerProjectOrigin(pi: ExtensionAPI, agentSession: boolean, observer?: ProjectOriginObserver): void {
  if (!agentSession) return;
  const epoch = randomUUID();
  let attempt = 0;
  let phase: "startup" | "idle" | "prepared" | "running" | "disabled" = "startup";
  const mark = (ctx: ExtensionContext, kind: "ready" | "prepared" | "running" | "settled" | "fenced") => {
    ctx.ui.setStatus(STATUS_KEY, JSON.stringify({ kind, epoch, attempt }));
  };
  const fence = (ctx: ExtensionContext) => {
    if (phase === "disabled") return;
    phase = "disabled";
    observer?.fence();
    mark(ctx, "fenced");
  };

  pi.on("session_start", (event, ctx) => {
    if (ctx.mode !== "rpc") return;
    if (phase !== "startup" || event.reason !== "startup" || !ctx.isIdle()) return fence(ctx);
    phase = "idle";
    mark(ctx, "ready");
  });
  pi.on("before_agent_start", (event, ctx) => {
    if (ctx.mode !== "rpc") return;
    // If preparation never starts its loop (or a different preparation
    // overlaps), there is no identity-bearing cancellation notification.
    // Never reuse this epoch rather than guessing which attempt survived.
    if (phase !== "idle" || attempt === 0xffff_ffff) return fence(ctx);
    attempt += 1;
    phase = "prepared";
    mark(ctx, "prepared");
    return observer?.prepare(event, ctx);
  });
  pi.on("agent_start", (_event, ctx) => {
    if (ctx.mode !== "rpc" || phase === "running") return;
    if (phase !== "prepared") return fence(ctx);
    phase = "running";
    mark(ctx, "running");
  });
  pi.on("agent_settled", (event, ctx) => {
    if (ctx.mode !== "rpc") return;
    if (phase !== "running") return fence(ctx);
    phase = "idle";
    try { observer?.settled(event, ctx, { epoch, attempt }); }
    finally { mark(ctx, "settled"); }
  });
  pi.on("session_shutdown", (_event, ctx) => {
    if (ctx.mode === "rpc") fence(ctx);
  });
}
