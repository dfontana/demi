import assert from "node:assert/strict";
import { test } from "node:test";
import { answerResponse } from "../src/requests.ts";
import type { InteractionRequest } from "../src/protocol.ts";

const request: InteractionRequest = {
  id: "request-1",
  agentId: "agent-1",
  createdAt: 1,
  nativeId: "ui-1",
  body: {
    kind: "elicitation",
    request: {
      mode: "form",
      sessionId: "session-1",
      message: "Which <colour>?",
      requestedSchema: {
        type: "object",
        properties: { answer: { type: "string", enum: ["red", "blue"] } },
        required: ["answer"],
      },
    },
  },
};

test("simple answer forms preserve coercion, enum validation, permissions, and full envelopes", () => {
  assert.deepEqual(answerResponse(request, { answer: "red" }), {
    kind: "elicitation",
    response: { action: "accept", content: { answer: "red" } },
  });
  assert.throws(() => answerResponse(request, { answer: "green" }), /choose one of: red, blue/);
  assert.deepEqual(answerResponse(request, { action: "decline" }), {
    kind: "elicitation", response: { action: "decline" },
  });
  const booleanRequest: InteractionRequest = {
    ...request,
    body: {
      kind: "elicitation",
      request: {
        mode: "form",
        sessionId: "session-2",
        message: "Confirm?",
        requestedSchema: { type: "object", properties: { answer: { type: "boolean" } } },
      },
    },
  };
  assert.deepEqual(answerResponse(booleanRequest, { content: { answer: "yes" } }), {
    kind: "elicitation",
    response: { action: "accept", content: { answer: true } },
  });

  const permission: InteractionRequest = {
    ...request,
    body: {
      kind: "permission",
      request: {
        sessionId: "session-3",
        toolCall: { title: "Run command", toolCallId: "tool-1", kind: "execute" },
        options: [
          { optionId: "allow", name: "Allow once", kind: "allow_once" },
          { optionId: "deny", name: "Deny", kind: "reject_once" },
        ],
      },
    },
  };
  assert.deepEqual(answerResponse(permission, { option_id: "Allow once" }), {
    kind: "permission",
    response: { outcome: { outcome: "selected", optionId: "allow" } },
  });
  assert.deepEqual(answerResponse(permission, { action: "cancel" }), {
    kind: "permission",
    response: { outcome: { outcome: "cancelled" } },
  });
  const full = { kind: "elicitation", response: { action: "accept", content: { answer: "blue" } } } as const;
  assert.strictEqual(answerResponse(request, { response: full }), full);
});
