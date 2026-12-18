import assert from "node:assert/strict";
import { test } from "node:test";
import { roleSection } from "../src/director-prompt.ts";

const offline = () => { throw new Error("daemon unavailable"); };

test("director uses the latest valid name, falling back before hello and after disconnect", async () => {
  let row: { id: string; name: string; role: "director" | "worker" } | undefined;
  const section = roleSection({ DEMI_ROLE: "director" }, "d1", async () => row ?? offline());
  assert.equal(section.key, "demi_director");
  const generic = await section.resolve();
  assert.doesNotMatch(generic, /^Your name is/);
  row = { id: "d1", name: "wrong role", role: "worker" };
  assert.equal(await section.resolve(), generic);
  row = { id: "d1", name: "first", role: "director" };
  assert.match(await section.resolve(), /^Your name is "first" \(agent id d1\)/);
  row.name = "renamed";
  const updated = await section.resolve();
  assert.match(updated, /^Your name is "renamed"/);
  row = undefined;
  assert.equal(await section.resolve(), updated);
});

test("director and worker share scoped owner authority without sharing roles", async () => {
  const director = roleSection({ DEMI_ROLE: "director" }, "d1", async () => offline());
  const worker = roleSection({ DEMI_ROLE: "worker", DEMI_PARENT_ID: "d1" }, "w1", async () => offline());
  assert.equal(worker.key, "demi_worker");

  const [directorRole, directorCoordination, projectNaming, triage, projectHold, authority] = (await director.resolve()).split("\n\n");
  const [workerRole, handoff, workerCoordination, workerAuthority] = (await worker.resolve()).split("\n\n");
  assert.match(directorRole!, /director of this Demi conversation/);
  assert.match(workerRole!, /Demi worker.*Your parent is id d1/);
  assert.match(handoff!, /full pinned base.*full snapshotted tip/);
  assert.equal(workerCoordination, directorCoordination);
  assert.match(directorCoordination!, /worker ID and turn/);
  assert.match(projectNaming!, /short, human-readable name for the owner's intended outcome/);
  assert.match(projectNaming!, /does not identify or relink a discussion/);
  assert.match(projectNaming!, /one top-level lead per intended project.*each worker you dispatch directly is a separate top-level project/);
  assert.match(projectNaming!, /existing lead's verified ID.*dispatch its own specialists and reviewers beneath it.*owner explicitly asks/);
  assert.match(triage!, /canonical Inbox.*Answer Once.*not a new request or a transfer/);
  assert.match(projectHold!, /Continue the other projects.*explicit daemon-confirmed handback/);
  assert.match(projectHold!, /changes the handler only: it does not wake you, start a turn, or disclose the owner's transcript, decisions, or a next instruction/);
  assert.match(projectHold!, /Do not replay or resume work.*only when the owner gives it separately/);
  assert.doesNotMatch(projectHold!, /decision reference data|owner's next instruction/);
  assert.equal(workerAuthority, authority);
  assert.match(authority!, /direct instruction or explicit standing delegation.*within its scope.*remote changes/);
  assert.match(authority!, /Don't ask for approval again/);
});

test("lightweight coordinator's prompt uses its own identity and the workspace request workflow", async () => {
  const lookups: string[] = [];
  const section = roleSection({ DEMI_ROLE: "worker", DEMI_PARENT_ID: "director", DEMI_LIGHTWEIGHT_LEAD: "1" }, "lead", async (id) => {
    lookups.push(id);
    return { id, name: "Project", role: "worker", parentId: "director" };
  });
  assert.equal(section.key, "demi_lightweight_lead");
  const prompt = await section.resolve();
  assert.match(prompt, /^Your name is "Project"/);
  assert.match(prompt, /use `request_workspace` yourself/);
  assert.match(prompt, /reconcile via `agents`; do not repeat the request/);
  assert.match(prompt, /Prefer `send` to an existing managed implementer/);
  assert.doesNotMatch(prompt, /use `dispatch`|Retain your agent and workspace/);
  assert.deepEqual(lookups, ["lead"]);
});

test("bound lightweight leads use only the exact repository for explicitly authorized implementation", async () => {
  const lookup = async (id: string) => ({ id, name: "Project", role: "worker" as const });
  const unbound = roleSection({ DEMI_LIGHTWEIGHT_LEAD: "1" }, "lead", lookup);
  const repo = '/repo with spaces/`dir"\nsecond line';
  const bound = roleSection({ DEMI_LIGHTWEIGHT_LEAD: "1", DEMI_PROJECT_REPOSITORY: repo }, "lead", lookup);
  const prompt = await bound.resolve();
  const literal = '`"/repo with spaces/\\u0060dir\\"\\nsecond line"`';

  assert.equal(bound.key, "demi_lightweight_lead");
  assert.ok(prompt.includes(literal));
  assert.equal(prompt.includes(repo), false);
  const unboundPrompt = await unbound.resolve();
  assert.ok(prompt.endsWith(unboundPrompt.slice(unboundPrompt.indexOf("\n\n") + 2)), "the existing unbound guidance remains unchanged");
  assert.match(prompt, /only when the owner explicitly authorizes implementation/);
  assert.match(prompt, /The binding identifies the intended source; it is not authorization/);
  assert.match(prompt, /Do not start or request implementation automatically/);
  assert.match(prompt, /rewrite the owner's prompt to add or replace repository details/);
  assert.match(prompt, /If `request_workspace` refuses, tell the owner and stop; do not fall back or switch repositories based on task wording/);
});

test("project repository environment is ignored outside the exact lightweight-lead lane", async () => {
  const env = { DEMI_ROLE: "worker", DEMI_PROJECT_REPOSITORY: "/bound repo", DEMI_LIGHTWEIGHT_LEAD: "true" };
  const ordinary = roleSection(env, "worker", async () => offline());
  const baseline = roleSection({ DEMI_ROLE: "worker" }, "worker", async () => offline());
  assert.equal(ordinary.key, "demi_worker");
  assert.equal(await ordinary.resolve(), await baseline.resolve());
});

test("worker retries incomplete identity, then caches the current row and parent with one deadline", async () => {
  const lookups: [string, number][] = [];
  let available = false;
  const section = roleSection({ DEMI_PARENT_ID: "old" }, "w1", async (id, deadline) => {
    lookups.push([id, deadline]);
    if (!available) return offline();
    return id === "w1" ? { id, name: "Scout", role: "worker", parentId: "new" }
      : { id, name: "Demi", role: "director" };
  });
  assert.equal(section.key, "demi_worker");
  assert.match(await section.resolve(), /Your parent is id old/);
  available = true;
  const updated = await section.resolve();
  assert.match(updated, /Scout \(id w1\).*Your parent is the director, Demi \(id new\)/);
  assert.deepEqual(lookups.map(([id]) => id), ["w1", "old", "w1", "new"]);
  assert.equal(lookups[2]![1], lookups[3]![1]);
  assert.equal(await section.resolve(), updated);
  assert.equal(lookups.length, 4);

  const root = roleSection({ DEMI_PARENT_ID: "old" }, "w2", async () => ({ id: "w2", name: "Scout", role: "worker" }));
  assert.match(await root.resolve(), /owner dispatched you directly/);
});
