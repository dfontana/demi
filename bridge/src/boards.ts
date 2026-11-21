import { randomUUID } from "node:crypto";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BoardDraft, BoardTopic } from "./protocol.ts";
import { method } from "./protocol.ts";
import { BridgeDisconnectedError, type BridgeClient } from "./client.ts";
import type { SchemaBuilder } from "./tools.ts";

type ToolRegistrar = Pick<ExtensionAPI, "registerTool">;

/** Register the pull-only Agent tools for the project message board. */
export function registerBoardTools(
  pi: ToolRegistrar,
  client: BridgeClient,
  TypeBox: SchemaBuilder,
): void {
  pi.registerTool({
    name: "board_read",
    label: "Board read",
    description:
      "Read a parent-scoped board's thread list or one thread on demand. This is pull-only: it does not notify agents, send messages, or start turns. Use the parent AgentId from agents; a lead uses its own ID.",
    parameters: TypeBox.Object({
      action: TypeBox.Union([TypeBox.Literal("threads"), TypeBox.Literal("thread")]),
      parent_id: TypeBox.String({ description: "The current parent AgentId; a lead uses its own AgentId" }),
      thread_id: TypeBox.Optional(
        TypeBox.String({ description: "Canonical ThreadId returned by board_read" }),
      ),
      after: TypeBox.Optional(
        TypeBox.String({ description: "Opaque next-page cursor returned by the previous read" }),
      ),
      limit: TypeBox.Optional(
        TypeBox.Integer({ minimum: 1, maximum: 50, description: "Page size (1–50; default 20)" }),
      ),
    }),
    async execute(_toolCallId, params) {
      const page = {
        ...(params.after === undefined ? {} : { after: params.after }),
        ...(params.limit === undefined ? {} : { limit: params.limit }),
      };
      if (params.action === "threads") {
        const result = await client.call(method.BOARDS_THREADS, {
          parentId: params.parent_id,
          ...page,
        });
        return boardResult("threads", result);
      }

      const threadId = required(params.thread_id, "thread_id is required for the thread action");
      const result = await client.call(method.BOARDS_THREAD, {
        parentId: params.parent_id,
        threadId,
        ...page,
      });
      return boardResult("thread", result);
    },
  });

  pi.registerTool({
    name: "board_post",
    label: "Board post",
    description:
      "Start a flat Contract, Question, or Handoff thread, or add a flat reply. Posts are durable informational board data only: they do not message, notify, wake, or steer an agent. Use the parent AgentId and teammate AgentIds from agents; the daemon checks membership. If a post is uncertain, reuse the reported client_key with the exact same post.",
    parameters: TypeBox.Object({
      parent_id: TypeBox.String({ description: "The current parent AgentId; a lead uses its own AgentId" }),
      client_key: TypeBox.Optional(
        TypeBox.String({
          minLength: 1,
          maxLength: 80,
          pattern: "^[A-Za-z0-9_-]+$",
          description: "Optional idempotency key; reuse it only for an exact retry of this post",
        }),
      ),
      draft: TypeBox.Union([
        TypeBox.Object({
          kind: TypeBox.Literal("root"),
          topic: TypeBox.Union([
            TypeBox.Literal("contract"),
            TypeBox.Literal("question"),
            TypeBox.Literal("handoff"),
          ]),
          title: TypeBox.String({ minLength: 1, maxLength: 160 }),
          body: TypeBox.String({ minLength: 1, maxLength: 4096 }),
          mention_ids: TypeBox.Optional(TypeBox.Array(TypeBox.String(), { maxItems: 8 })),
        }),
        TypeBox.Object({
          kind: TypeBox.Literal("reply"),
          thread_id: TypeBox.String({ description: "Canonical ThreadId returned by board_read" }),
          body: TypeBox.String({ minLength: 1, maxLength: 4096 }),
          mention_ids: TypeBox.Optional(TypeBox.Array(TypeBox.String(), { maxItems: 8 })),
        }),
      ]),
    }),
    async execute(_toolCallId, params) {
      const clientKey = params.client_key ?? randomUUID().replaceAll("-", "");
      const draft: BoardDraft = params.draft.kind === "root"
        ? {
            kind: "root",
            topic: params.draft.topic as BoardTopic,
            title: params.draft.title,
            body: params.draft.body,
            mentionIds: params.draft.mention_ids ?? [],
          }
        : {
            kind: "reply",
            threadId: params.draft.thread_id,
            body: params.draft.body,
            mentionIds: params.draft.mention_ids ?? [],
          };
      try {
        const receipt = await client.call(method.BOARDS_POST, {
          parentId: params.parent_id,
          clientKey,
          draft,
        });
        return boardResult("post", { clientKey, receipt });
      } catch (error) {
        if (!(error instanceof BridgeDisconnectedError)) throw error;
        const message =
          `No reply was received; the post may or may not have committed. ` +
          `Retry the exact same post with client_key ${clientKey}. The bridge did not replay it.`;
        return {
          content: [{ type: "text", text: message }],
          details: { uncertain: true, clientKey },
        };
      }
    },
  });
}

function required(value: string | undefined, message: string): string {
  if (value === undefined || value.length === 0) throw new Error(message);
  return value;
}

/** JSON keeps board-authored content attributed as data, not as mail/envelopes. */
function boardResult(action: string, data: unknown) {
  const serialized = JSON.stringify({ kind: "demi_board_data", action, data }, null, 2) ?? "{}";
  const text = serialized.replace(/[<>&\u007f-\u009f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/g, (character) =>
    `\\u${character.codePointAt(0)!.toString(16).padStart(4, "0")}`,
  );
  return { content: [{ type: "text" as const, text }], details: data };
}
