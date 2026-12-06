import assert from "node:assert/strict";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerProjectOrigin } from "../src/project-origin.ts";

type Marker = { kind: string; epoch: string; attempt: number };
function fixture(agentSession = true, mode = "rpc") {
  const hooks = new Map<string, (event: unknown, ctx: unknown) => unknown>();
  const markers: Marker[] = [];
  const pi = { on: (name: string, handler: (event: unknown, ctx: unknown) => unknown) => hooks.set(name, handler) };
  registerProjectOrigin(pi as unknown as ExtensionAPI, agentSession);
  const ctx = { mode, isIdle: () => true, ui: { setStatus: (key: string, text: string) => {
    assert.equal(key, "demi.project_origin.v1");
    markers.push(JSON.parse(text) as Marker);
  } } };
  const emit = (kind: string, extra = {}) => {
    assert.equal(hooks.get(kind)?.({ type: kind, ...extra }, ctx), undefined);
  };
  const summary = () => markers.map(({ kind, attempt }) => [kind, attempt]);
  return { emit, markers, summary };
}

test("headless agent RPC marks startup and every outer preparation, not continuations", () => {
  const { emit, markers, summary } = fixture();
  emit("session_start", { reason: "startup" });
  emit("before_agent_start", { messageType: "user" });
  emit("agent_start");
  emit("agent_start"); // continuation of the same outer run
  emit("agent_settled");
  emit("before_agent_start", { messageType: "custom" });
  emit("agent_start");
  emit("agent_settled");
  assert.deepEqual(summary(), [
    ["ready", 0], ["prepared", 1], ["running", 1], ["settled", 1],
    ["prepared", 2], ["running", 2], ["settled", 2],
  ]);
  assert.equal(new Set(markers.map(({ epoch }) => epoch)).size, 1);
  assert.ok(markers[0]?.epoch);
});

test("a second preparation during preflight or the live loop fences the epoch", () => {
  for (const running of [false, true]) {
    const { emit, summary } = fixture();
    emit("session_start", { reason: "startup" });
    emit("before_agent_start");
    if (running) emit("agent_start");
    emit("before_agent_start");
    emit("agent_start");
    emit("agent_settled");
    emit("before_agent_start");
    emit("agent_start");
    emit("agent_settled");
    assert.deepEqual(summary(), [
      ["ready", 0], ["prepared", 1], ...(running ? [["running", 1]] : []), ["fenced", 1],
    ]);
  }
});

test("reload, teardown, and pre-start activity cannot establish a fresh epoch", () => {
  const fresh = fixture();
  fresh.emit("session_start", { reason: "reload" });
  fresh.emit("session_start", { reason: "startup" });
  assert.deepEqual(fresh.summary(), [["fenced", 0]]);
  const shutdown = fixture();
  shutdown.emit("session_start", { reason: "startup" });
  shutdown.emit("session_shutdown", { reason: "reload" });
  shutdown.emit("before_agent_start");
  assert.deepEqual(shutdown.summary(), [["ready", 0], ["fenced", 0]]);
  const early = fixture();
  early.emit("before_agent_start");
  early.emit("session_start", { reason: "startup" });
  assert.deepEqual(early.summary(), [["fenced", 0]]);
});

test("worker RPC sessions witness runs while interactive or unsupported sessions do not", () => {
  const worker = fixture(true);
  worker.emit("session_start", { reason: "startup" });
  worker.emit("before_agent_start");
  worker.emit("agent_start");
  worker.emit("agent_settled");
  worker.emit("session_shutdown");
  assert.deepEqual(worker.summary(), [
    ["ready", 0], ["prepared", 1], ["running", 1], ["settled", 1], ["fenced", 1],
  ]);

  for (const { emit, markers } of [fixture(false), fixture(true, "tui")]) {
    emit("session_start", { reason: "startup" });
    emit("before_agent_start");
    emit("agent_start");
    emit("agent_settled");
    emit("session_shutdown");
    assert.deepEqual(markers, []);
  }
});
