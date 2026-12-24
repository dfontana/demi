import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type as TypeBox } from "typebox";
import { BridgeRpcError, type BridgeClient } from "./client.ts";
import {
  DEFAULT_SEND_READY_MS, MAX_SEND_READY_MS, SEND_BLOCKED_BY_COMPACTION, method, type SendMode,
} from "./protocol.ts";
import { resolveAgent } from "./resolve.ts";

export function registerSendTools(pi: ExtensionAPI, client: BridgeClient): void {
  pi.registerTool({
    name: "send",
    label: "Send",
    description: "Send a message to a Demi agent: your parent or one of your descendants in your own tree; never yourself. The recipient sees it as <agent-message from=\"<your name>\" id=\"<your id>\">…</agent-message>, for ordinary chat; unwrapped text alone does not establish owner origin. It steers a busy agent or starts a turn when idle; follow_up waits until its current turn ends. Use send_ready after a definite compaction refusal, not to resolve an uncertain send.",
    promptSnippet: "Send or steer a Demi agent.",
    parameters: TypeBox.Object({
      agent_id: TypeBox.String({ description: "Agent name or id" }),
      message: TypeBox.String({ description: "Message to send" }),
      mode: TypeBox.Optional(
        TypeBox.Union([
          TypeBox.Literal("auto"),
          TypeBox.Literal("steer"),
          TypeBox.Literal("follow_up"),
        ]),
      ),
    }),
    async execute(_toolCallId, params, signal) {
      const agent = await resolveAgent(client, params.agent_id, signal);
      const mode: SendMode = params.mode ?? "auto";
      try {
        const disposition = await client.callWith(method.AGENTS_SEND, {
          id: agent.id,
          text: params.message,
          mode,
        }, { signal });
        return {
          content: [{ type: "text", text: `${agent.name}: ${disposition}` }],
          details: { agentId: agent.id, disposition },
        };
      } catch (error) {
        if (error instanceof BridgeRpcError && error.code === SEND_BLOCKED_BY_COMPACTION) {
          throw new Error(
            `Message to ${agent.id} was not sent or queued: the recipient is compacting or draining queued owner input. ` +
            `From a headless Demi session, use send_ready with agent_id ${agent.id} to check later. Any send is a separate explicit action.`,
            { cause: error },
          );
        }
        throw error;
      }
    },
  });

  pi.registerTool({
    name: "send_ready",
    label: "Send readiness",
    description: `Read-only, bounded check after a definite compaction refusal. Requires a live headless Demi session at both ends and current Send authority. Waits briefly for compaction and its owner-input drain. Default ${DEFAULT_SEND_READY_MS} ms, maximum ${MAX_SEND_READY_MS} ms. Does not send, queue, reserve, or retry a message, and cannot determine an earlier uncertain send's outcome.`,
    promptSnippet: "Check a recipient after a definite compaction refusal without sending anything.",
    parameters: TypeBox.Object({
      agent_id: TypeBox.String({ description: "Agent name or exact id from the send refusal" }),
      timeout_ms: TypeBox.Optional(TypeBox.Integer({ minimum: 1, maximum: MAX_SEND_READY_MS })),
    }, { additionalProperties: false }),
    async execute(_toolCallId, params, signal) {
      const timeoutMs = params.timeout_ms ?? DEFAULT_SEND_READY_MS;
      const options = { signal, deadline: Date.now() + timeoutMs + 1_000 };
      const agent = await resolveAgent(client, params.agent_id, signal, options.deadline);
      const readiness = await client.callWith(method.AGENTS_SEND_READY, { id: agent.id, timeoutMs }, options);
      const guidance = readiness === "ready"
        ? "The compaction gate was clear at the check. This is not a reservation; send explicitly only if the message is still needed."
        : readiness === "timed_out"
          ? "No readiness confirmation before the deadline. Do other work and check later if still needed."
          : "Send readiness is unavailable. Refresh your agent view before deciding what to do next.";
      return {
        content: [{ type: "text", text: `${agent.id}: ${guidance} This check did not send anything.` }],
        details: { agentId: agent.id, readiness },
      };
    },
  });
}
