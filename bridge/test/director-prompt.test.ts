import assert from "node:assert/strict";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { DIRECTOR_PROMPT, registerDirectorPrompt, registerWorkerPrompt, workerPrompt } from "../src/director-prompt.ts";
import type { AgentDetail } from "../src/protocol.ts";

function mockPi() {
  const handlers = new Map<string, (event: unknown) => void>();
  const api = {
    on(event: string, handler: (event: unknown) => void) {
      handlers.set(event, handler);
      return () => handlers.delete(event);
    },
  } as unknown as Pick<ExtensionAPI, "on">;
  return { api, handlers };
}

test("director prompt is appended as a structured system-prompt section only for directors", async () => {
  const unused = async () => { throw new Error("unused"); };
  const worker = mockPi();
  registerDirectorPrompt(worker.api, { DEMI_ROLE: "worker" }, unused);
  assert.equal(worker.handlers.size, 0);

  const director = mockPi();
  registerDirectorPrompt(director.api, { DEMI_ROLE: "director" }, unused);
  const update = director.handlers.get("before_agent_start");
  assert.ok(update);
  const event = { systemPromptOptions: { sections: { existing: "preserved" } } };
  await update(event);
  assert.deepEqual(event.systemPromptOptions.sections, {
    existing: "preserved",
    demi_director: DIRECTOR_PROMPT,
  });
  assert.match(DIRECTOR_PROMPT, /explicit absolute cwd/);
  assert.match(DIRECTOR_PROMPT, /ignore a repeated pair/);
  assert.match(DIRECTOR_PROMPT, /Never merge, land/);
});

test("director prompt dispatches promptly, removes agents and never takes agent messages as the owner's", () => {
  assert.match(DIRECTOR_PROMPT, /Dispatch promptly and let the worker investigate/);
  assert.match(DIRECTOR_PROMPT, /`remove` takes a stopped agent out of the tree/);
  assert.match(DIRECTOR_PROMPT, /<agent-message from=…> blocks\. They are never the owner's words/);
  assert.match(DIRECTOR_PROMPT, /that request is the permission/);
  assert.match(DIRECTOR_PROMPT, /prompted_by="owner" answers the owner's message/);
  assert.match(DIRECTOR_PROMPT, /reach you together in one turn/);
});

function agentDetail(id: string, name: string, role: "director" | "worker", parentId?: string) {
  return { row: { id, name, role, ...(parentId ? { parentId } : {}) }, requests: [] } as unknown as AgentDetail;
}

test("director name follows the persisted row across restart, retries lookup and never names workers", async () => {
  const director = mockPi();
  let name = "director";
  let available = false;
  let hung = false;
  registerDirectorPrompt(director.api, { DEMI_ROLE: "director", DEMI_AGENT_ID: "D1" }, async (id) => {
    assert.equal(id, "D1");
    if (hung) return new Promise(() => {});
    if (!available) throw new Error("daemon restarting");
    return agentDetail(id, name, "director");
  }, 20);
  const update = director.handlers.get("before_agent_start") as (event: unknown) => Promise<void>;
  const turn = async () => {
    const event = { systemPromptOptions: { sections: {} as Record<string, string> } };
    await update(event);
    return event.systemPromptOptions.sections;
  };
  assert.equal((await turn()).demi_director, DIRECTOR_PROMPT, "generic while unreachable");
  available = true;
  assert.match((await turn()).demi_director!, /^Your name is "director" \(agent id D1\)\./);
  name = "Demi";
  const sections = await turn();
  assert.match(sections.demi_director!, /^Your name is "Demi" \(agent id D1\)\./);
  assert.equal(sections.demi_worker, undefined);
  hung = true;
  assert.deepEqual(await turn(), sections, "bounded lookup keeps last good identity");

  const worker = mockPi();
  registerDirectorPrompt(worker.api, { DEMI_ROLE: "worker", DEMI_AGENT_ID: "W1" }, async () => {
    throw new Error("workers never look up director identity here");
  });
  assert.equal(worker.handlers.size, 0);
  registerWorkerPrompt(worker.api, { DEMI_ROLE: "worker", DEMI_AGENT_ID: "W1" }, async (id) =>
    id === "W1" ? agentDetail(id, "scout", "worker", "D1") : agentDetail(id, "Demi", "director"));
  const event = { systemPromptOptions: { sections: {} as Record<string, string> } };
  await worker.handlers.get("before_agent_start")!(event);
  assert.equal(event.systemPromptOptions.sections.demi_director, undefined);
  assert.match(event.systemPromptOptions.sections.demi_worker!, /You are a Demi worker: scout/);
  assert.match(event.systemPromptOptions.sections.demi_worker!, /Your parent is the director, Demi/);
  assert.doesNotMatch(event.systemPromptOptions.sections.demi_worker!, /Your name is/);
});

test("worker prompt names the worker and its parent from the daemon and stays stable", async () => {
  const director = mockPi();
  registerWorkerPrompt(director.api, { DEMI_AGENT_ID: "D1", DEMI_ROLE: "director" }, async () => {
    throw new Error("unused");
  });
  assert.equal(director.handlers.size, 0, "the director gets no worker section");

  const rows = new Map([
    ["W1", agentDetail("W1", "spinner-impl", "worker", "P1")],
    ["P1", agentDetail("P1", "dispatch-render", "worker", "D1")],
  ]);
  const lookups: string[] = [];
  const worker = mockPi();
  registerWorkerPrompt(
    worker.api,
    { DEMI_AGENT_ID: "W1", DEMI_ROLE: "worker", DEMI_PARENT_ID: "STALE" },
    async (id) => {
      lookups.push(id);
      const detail = rows.get(id);
      if (!detail) throw new Error(`unknown ${id}`);
      return detail;
    },
  );
  const update = worker.handlers.get("before_agent_start") as (event: unknown) => Promise<void>;
  assert.ok(update);
  const event = { systemPromptOptions: { sections: { existing: "preserved" } as Record<string, string> } };
  await update(event);
  const section = event.systemPromptOptions.sections.demi_worker!;
  assert.equal(event.systemPromptOptions.sections.existing, "preserved");
  assert.equal(section, workerPrompt({
    id: "W1", name: "spinner-impl",
    parent: { id: "P1", name: "dispatch-render", director: false },
  }));
  assert.deepEqual(lookups, ["W1", "P1"], "the row's parent wins over a stale launch env");
  assert.match(section, /You are a Demi worker: spinner-impl \(id W1\)\. Your parent is dispatch-render \(id P1\)\./);
  assert.match(section, /Never send to, wait on or stop yourself, and never stop or interrupt your parent/);
  assert.match(section, /Do the task yourself/);
  assert.match(section, /in-process `subagent` tool/);
  assert.match(section, /never send status updates/);
  assert.match(section, /final answer is the result Demi delivers to your parent/);
  assert.match(section, /Demi marks that result to your parent as prompted by the owner/);
  assert.match(section, /\$DEMI_CACHE_DIR/);

  rows.get("W1")!.row.name = "renamed";
  const next = { systemPromptOptions: { sections: {} as Record<string, string> } };
  await update(next);
  assert.equal(next.systemPromptOptions.sections.demi_worker, section, "cached for prompt caching");
  assert.equal(lookups.length, 2);
});

for (const role of ["director", "worker"] as const) {
  for (const timeoutMs of [undefined, 0, 17]) {
    test(`${role} lookup uses ${timeoutMs ?? "default"} timeout and retries fallback`, async (context) => {
      context.mock.timers.enable({ apis: ["setTimeout"] });
      const timer = context.mock.method(globalThis, "setTimeout");
      const pi = mockPi();
      let available = false;
      let calls = 0;
      const lookup = async (id: string) => {
        calls += 1;
        return available ? agentDetail(id, "resolved", role) : new Promise<AgentDetail>(() => {});
      };
      const register = role === "director" ? registerDirectorPrompt : registerWorkerPrompt;
      register(pi.api, { DEMI_ROLE: role, DEMI_AGENT_ID: "A1" }, lookup, timeoutMs);
      const update = pi.handlers.get("before_agent_start") as (event: unknown) => Promise<void>;
      const event = { systemPromptOptions: { sections: {} as Record<string, string> } };
      const pending = update(event);
      const delay = timeoutMs ?? 2000;
      assert.equal(timer.mock.calls[0]!.arguments[1], delay);
      if (delay > 0) {
        context.mock.timers.tick(delay - 1);
        await new Promise<void>((resolve) => setImmediate(resolve));
        assert.deepEqual(event.systemPromptOptions.sections, {}, "lookup remains pending before its deadline");
        context.mock.timers.tick(1);
      } else {
        context.mock.timers.tick(0);
      }
      await pending;
      const key = `demi_${role}`;
      if (role === "director") assert.equal(event.systemPromptOptions.sections[key], DIRECTOR_PROMPT);
      else assert.match(event.systemPromptOptions.sections[key]!, /You are a Demi worker: id A1/);
      available = true;
      await update(event);
      assert.match(event.systemPromptOptions.sections[key]!, /resolved/);
      await update(event);
      assert.equal(calls, role === "worker" ? 2 : 3, "workers cache success; directors refresh each turn");
    });
  }
}

test("worker prompt covers owner dispatches, director parents and unreachable daemons", async () => {
  const run = async (environment: Record<string, string>, lookup: (id: string) => Promise<AgentDetail>) => {
    const pi = mockPi();
    registerWorkerPrompt(pi.api, environment, lookup, 20);
    const update = pi.handlers.get("before_agent_start") as (event: unknown) => Promise<void>;
    const event = { systemPromptOptions: { sections: {} as Record<string, string> } };
    await update(event);
    return { update, section: event.systemPromptOptions.sections.demi_worker! };
  };
  const owned = await run({ DEMI_AGENT_ID: "W2", DEMI_PARENT_ID: "" }, async () => agentDetail("W2", "solo", "worker"));
  assert.match(owned.section, /You are a Demi worker: solo \(id W2\)\. The owner dispatched you directly: you have no parent agent to message/);
  assert.doesNotMatch(owned.section, /Your parent|Message your parent|delivers to your parent/);

  const directed = await run({ DEMI_AGENT_ID: "W3" }, async (id) =>
    id === "W3" ? agentDetail("W3", "scout", "worker", "D1") : agentDetail("D1", "director", "director"));
  assert.match(directed.section, /Your parent is the director, director \(id D1\)\./);

  let calls = 0;
  const hung = await run({ DEMI_AGENT_ID: "W4", DEMI_PARENT_ID: "P4" }, (id) => {
    calls += 1;
    return calls > 2 ? Promise.resolve(agentDetail(id, id === "W4" ? "late" : "boss", "worker", id === "W4" ? "P4" : undefined)) : new Promise(() => {});
  });
  assert.match(hung.section, /You are a Demi worker: id W4\. Your parent is id P4\./, "ids from the launch env");
  const retry = { systemPromptOptions: { sections: {} as Record<string, string> } };
  await hung.update(retry);
  assert.match(retry.systemPromptOptions.sections.demi_worker!, /late \(id W4\)\. Your parent is boss \(id P4\)/, "retried next turn");
});
