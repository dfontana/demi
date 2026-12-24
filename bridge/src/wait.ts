import { createHash } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import {
  MAX_WAIT_MS,
  type AgentId,
  type ProjectResultProvenance,
  type WaitResult,
} from "./protocol.ts";
import {
  BridgeDeadlineError,
  BridgeDisconnectedError,
  type BridgeClient,
} from "./client.ts";

const WAIT_RETRY_INITIAL_MS = 250;
const WAIT_RETRY_MAX_MS = 2_000;
const WAIT_ZERO_POLL_TRANSPORT_MS = 2_000;
const WAIT_REPLY_GRACE_MS = 2_000;
const PROJECT_WAIT_STATUS = "demi.project_wait.v1";

/** Witness only this installation's wait result in Pi's direct tool-result
 * hook. Pi passes the original details reference to the hook; another tool's
 * structurally identical output is not evidence. The adapter checks the
 * final native output, since later hooks may rewrite the content. */
export function registerProjectWaitWitness(pi: ExtensionAPI, director: boolean) {
  const witnesses = new WeakMap<object, { toolCallId: string; projectResult: ProjectResultProvenance; text: string }>();
  pi.on("tool_result", (event, ctx) => {
    const details = event.details;
    if (typeof details !== "object" || details === null) return;
    const witness = witnesses.get(details);
    if (!witness) return;
    witnesses.delete(details);
    if (ctx.mode !== "rpc" || ctx.signal?.aborted || event.toolName !== "wait" || event.isError !== false
      || event.parentToolCallId !== undefined || event.toolCallId !== witness.toolCallId
      || event.content.length !== 1 || event.content[0]?.type !== "text" || event.content[0].text !== witness.text) return;
    const { toolCallId, projectResult, text } = witness;
    try {
      ctx.ui.setStatus(PROJECT_WAIT_STATUS, JSON.stringify({
        toolCallId, projectResult, sha256: createHash("sha256").update(text, "utf8").digest("hex"),
      }));
    } catch { /* Optional private journal annotation, not a delivery failure. */ }
  });
  return (toolCallId: string, result: WaitResult, details: object, text: string): void => {
    const projectResult = result.projectResult;
    if (!boundedId(toolCallId, 512) || !projectResult || result.ownerMessage || result.agentMessage
      || !result.renderedResults || !Array.isArray(result.deliveries) || !result.deliveries.length
      // Directories may report the established same-lead batch witness. A
      // worker can only witness one exact nested child settlement.
      || (!director && result.deliveries.length !== 1)) return;
    const { rootId, leadId } = projectResult;
    if (!boundedId(rootId, 64) || !boundedId(leadId, 64) || rootId === leadId
      || result.deliveries.some((row) => row?.parentId !== rootId || row.workerId !== leadId || row.status !== "done" || row.error != null)) return;
    witnesses.set(details, { toolCallId, projectResult: { rootId, leadId }, text });
  };
}

function boundedId(value: unknown, limit: number): value is string {
  return typeof value === "string" && value.length > 0 && Buffer.byteLength(value, "utf8") <= limit;
}

/**
 * `agents.wait` on its own identity-bound connection. A disconnect releases
 * coverage; start a new wait within the original budget. A daemon reply write
 * that consumed a result before disconnect will not be undone.
 */
export async function waitForResults(
  client: Pick<BridgeClient, "wait">,
  ids: AgentId[] | undefined,
  timeoutMs: number | undefined,
  signal: AbortSignal | undefined,
  wakeOnSteer = true,
): Promise<WaitResult> {
  const started = Date.now();
  const serverDeadline = started + (timeoutMs ?? MAX_WAIT_MS);
  // A zero-duration wait still needs a bounded socket/hello/one-poll budget.
  // Positive waits get only a short response grace beyond the server timeout.
  const transportDeadline = timeoutMs === 0
    ? started + WAIT_ZERO_POLL_TRANSPORT_MS
    : serverDeadline + WAIT_REPLY_GRACE_MS;
  let backoff = WAIT_RETRY_INITIAL_MS;
  let first = true;
  for (;;) {
    signal?.throwIfAborted();
    const now = Date.now();
    const remaining = Math.max(0, serverDeadline - now);
    if (!first && timeoutMs !== 0 && remaining === 0) {
      throw new Error("Demi daemon did not come back within the wait");
    }
    const wanted = first ? timeoutMs : remaining;
    first = false;
    try {
      return await client.wait({
        ...(ids === undefined ? {} : { ids }),
        ...(wanted === undefined ? {} : { timeoutMs: wanted }),
        wakeOnSteer,
      }, signal, transportDeadline);
    } catch (error) {
      if (error instanceof BridgeDeadlineError || error instanceof BridgeDisconnectedError) {
        const left = (timeoutMs === 0 ? transportDeadline : serverDeadline) - Date.now();
        if (left <= 0) {
          throw new Error(`${error.message}; the Demi daemon did not come back within the wait`);
        }
        await sleep(Math.min(backoff, left), undefined, { signal });
        backoff = Math.min(WAIT_RETRY_MAX_MS, backoff * 2);
        continue;
      }
      throw error;
    }
  }
}
