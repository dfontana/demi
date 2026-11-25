import { randomUUID } from "node:crypto";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import type { BoardDraft, BoardTopic } from "./protocol.ts";
import { method } from "./protocol.ts";
import { BridgeUncertainError, type BridgeClient } from "./client.ts";

/** Register the pull-only Agent tools for the project message board. */
export function registerBoardTools(pi: ExtensionAPI, client: BridgeClient): void {
  pi.registerTool({
    name: "board_read",
    label: "Board read",
    description:
      "Read a board on demand. Use parent_id for the parent and its children. Directors: action repos lists your repository boards earned by verified dispatch; use a returned repo_id instead of parent_id for threads or thread. Pull only: no notifications, messages, or turns.",
    parameters: Type.Object({
      action: Type.Union([Type.Literal("threads"), Type.Literal("thread"), Type.Literal("repos")]),
      parent_id: Type.Optional(Type.String({ description: "Parent AgentId; a lead uses its own AgentId" })),
      repo_id: Type.Optional(Type.String({ description: "Repository board ID from the repos action" })),
      thread_id: Type.Optional(
        Type.String({ description: "Canonical ThreadId returned by board_read" }),
      ),
      after: Type.Optional(
        Type.String({ description: "Opaque next-page cursor returned by the previous read" }),
      ),
      limit: Type.Optional(
        Type.Integer({ minimum: 1, maximum: 50, description: "Page size (1–50; default 20)" }),
      ),
    }),
    async execute(_toolCallId, params, signal) {
      if (params.action === "repos") {
        if (params.parent_id !== undefined || params.repo_id !== undefined) throw new Error("repos takes no board selector");
        return boardResult("repos", await client.callWith(method.BOARDS_REPOS, {}, { signal }));
      }
      const target = boardTarget(params);
      const page = {
        ...(params.after === undefined ? {} : { after: params.after }),
        ...(params.limit === undefined ? {} : { limit: params.limit }),
      };
      if (params.action === "threads") {
        const result = "repoId" in target
          ? await client.callWith(method.BOARDS_REPO_THREADS, { repoId: target.repoId, ...page }, { signal })
          : await client.callWith(method.BOARDS_THREADS, { parentId: target.parentId, ...page }, { signal });
        return boardResult("threads", result);
      }

      const threadId = required(params.thread_id, "thread_id is required for the thread action");
      const result = "repoId" in target
        ? await client.callWith(method.BOARDS_REPO_THREAD, { repoId: target.repoId, threadId, ...page }, { signal })
        : await client.callWith(method.BOARDS_THREAD, { parentId: target.parentId, threadId, ...page }, { signal });
      return boardResult("thread", result);
    },
  });

  pi.registerTool({
    name: "board_post",
    label: "Board post",
    description:
      "Start a flat Contract, Question, or Handoff thread, or add a flat reply. Posts are durable informational data only: they do not message, notify, wake, or steer agents. Supply either the parent AgentId or a repo_id from board_read(action: repos); the daemon checks membership. If a post is uncertain, reuse the reported client_key with the exact same post.",
    parameters: Type.Object({
      parent_id: Type.Optional(Type.String({ description: "Parent AgentId; a lead uses its own AgentId" })),
      repo_id: Type.Optional(Type.String({ description: "Repository board ID from the repos action" })),
      client_key: Type.Optional(
        Type.String({
          minLength: 1,
          maxLength: 80,
          pattern: "^[A-Za-z0-9_-]+$",
          description: "Optional idempotency key; reuse it only for an exact retry of this post",
        }),
      ),
      draft: Type.Union([
        Type.Object({
          kind: Type.Literal("root"),
          topic: Type.Union([
            Type.Literal("contract"),
            Type.Literal("question"),
            Type.Literal("handoff"),
          ]),
          title: Type.String({ minLength: 1, maxLength: 160 }),
          body: Type.String({ minLength: 1, maxLength: 4096 }),
          mention_ids: Type.Optional(Type.Array(Type.String(), { maxItems: 8 })),
        }),
        Type.Object({
          kind: Type.Literal("reply"),
          thread_id: Type.String({ description: "Canonical ThreadId returned by board_read" }),
          body: Type.String({ minLength: 1, maxLength: 4096 }),
          mention_ids: Type.Optional(Type.Array(Type.String(), { maxItems: 8 })),
        }),
      ]),
    }),
    async execute(_toolCallId, params, signal) {
      const target = boardTarget(params);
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
        const receipt = "repoId" in target
          ? await client.callWith(method.BOARDS_REPO_POST, { repoId: target.repoId, clientKey, draft }, { signal })
          : await client.callWith(method.BOARDS_POST, { parentId: target.parentId, clientKey, draft }, { signal });
        return boardResult("post", { clientKey, receipt });
      } catch (error) {
        if (!(error instanceof BridgeUncertainError)) throw error;
        const message =
          `No reply was received after the post was written; it may or may not have committed. ` +
          `Retry the exact same post with client_key ${clientKey}. The bridge did not replay it.`;
        return {
          content: [{ type: "text", text: message }],
          details: { uncertain: true, clientKey },
        };
      }
    },
  });
}

function boardTarget(params: { parent_id?: string; repo_id?: string }): { parentId: string } | { repoId: string } {
  if (params.repo_id !== undefined && params.parent_id === undefined) return { repoId: params.repo_id };
  if (params.parent_id !== undefined && params.repo_id === undefined) return { parentId: params.parent_id };
  throw new Error("supply exactly one of parent_id or repo_id");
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
