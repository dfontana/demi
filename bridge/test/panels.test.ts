import assert from "node:assert/strict";
import { EventEmitter, once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { join } from "node:path";
import { test } from "node:test";
import { createBridgeClient, LfJsonCodec, type NotificationHandler } from "../src/client.ts";
import { decodePanelCall, PANEL_PROBE, registerNativePanels, type LocalPanelPlan, type PanelController,
  type PanelProbe, type PanelProjection, type PanelTerminal } from "../src/panels.ts";
import { method, notification, type BridgePanelCall, type BridgePanelReply, type BridgePanelSettle,
  type CallParams, type Method, type MethodResult, type PanelOp } from "../src/protocol.ts";

const NO_WIRE = "test-only-private-material-never-wire";
const PATH = "/example/reviewed/dist/index.ts";
const LAUNCH = 17;
const INVOCATION = "inventory:1";
const snapshot = (revision = "1"): PanelProjection => ({ revision, title: "Inventory", summary: "Available choices",
  actions: [{ actionRef: "change", label: "Enable" }],
  rows: [{ id: "status", label: "Local", group: "Session", state: "Ready", details: [{ label: "Description", value: "Offline" }],
    actions: [{ actionRef: "disabled", label: "Disable", disabledReason: "Unavailable" }] }] });
const review = { change: "Enable item", location: "Current session" } satisfies LocalPanelPlan["review"];

class FakePi {
  readonly hooks = new EventEmitter();
  readonly events = new EventEmitter();
  session = "initial-session";
  leaf: string | null = "initial-leaf";
  idle = true;
  pending = false;
  commands = [{ name: INVOCATION, source: "extension", sourceInfo: { path: PATH } }];
  readonly api = {
    on: (name: string, handler: (...args: unknown[]) => unknown) => this.hooks.on(name, handler),
    events: this.events,
    getCommands: () => this.commands,
  } as unknown as Parameters<typeof registerNativePanels>[0];
  start(mode = "rpc") {
    this.hooks.emit("session_start", {}, { mode, isIdle: () => this.idle, hasPendingMessages: () => this.pending,
      sessionManager: { getSessionId: () => this.session, getLeafId: () => this.leaf } });
  }
}
class Fixture {
  readonly pi = new FakePi();
  readonly emitted: { epoch: number; name: string; params: unknown }[] = [];
  readonly handlers: NotificationHandler[] = [];
  epoch = 1;
  prepared = 0;
  applied = 0;
  projection = snapshot();
  controller: PanelController = {
    v: 1, invocation: INVOCATION, sourcePath: PATH, canCancel: true,
    snapshot: () => this.projection,
    prepare: () => { this.prepared++; return { review, material: { value: NO_WIRE } }; },
    validate: () => true,
    apply: async () => { this.applied++; return "succeeded"; },
  };
  constructor() {
    registerNativePanels(this.pi.api, {
      onNotification: (handler) => { this.handlers.push(handler); return () => {}; },
      isCurrentEpoch: (epoch) => epoch === this.epoch,
      callInEpoch: async <M extends Method>(epoch: number, name: M, ...params: CallParams<M>): Promise<MethodResult<M>> => {
        assert.equal(epoch, this.epoch);
        this.emitted.push({ epoch, name, params: params[0] });
        return {} as MethodResult<M>;
      },
    }, LAUNCH);
    this.pi.start();
    this.pi.events.on(PANEL_PROBE, ({ offer }: PanelProbe) => offer(this.controller));
  }
  send(op: PanelOp, extras: Partial<BridgePanelCall> = {}) {
    const call: BridgePanelCall = { op, token: `token-${this.emitted.length}`, launch: LAUNCH, ...extras };
    const before = this.emitted.length;
    for (const handler of this.handlers) handler({ method: notification.BRIDGE_PANEL, params: call }, this.epoch);
    const sent = this.emitted[before];
    assert.equal(sent?.name, method.BRIDGE_PANEL_REPLY);
    const { token, reply } = sent.params as BridgePanelReply;
    assert.equal(token, call.token);
    return reply;
  }
  get settled() { return this.emitted.filter((m) => m.name === method.BRIDGE_PANEL_SETTLE).map((m) => m.params as BridgePanelSettle); }
  route() {
    const reply = this.send({ kind: "catalog" });
    assert.equal(reply.kind, "catalog");
    return reply.routes[0]?.route ?? null;
  }
  open() {
    const route = this.route();
    assert.ok(route);
    const reply = this.send({ kind: "open", route });
    assert.equal(reply.kind, "view");
    return reply.view;
  }
  plan(view: { instance: string; rev: number }) {
    const reply = this.send({ kind: "prepare", instance: view.instance, rev: view.rev, actionRef: "change" });
    assert.equal(reply.kind, "prepared");
    return reply.prepared;
  }
  noLeak() {
    const wire = JSON.stringify(this.emitted);
    assert.ok(!wire.includes(NO_WIRE));
    assert.ok(!wire.includes(PATH));
    assert.ok(!wire.includes("initial-session"));
    assert.ok(!wire.includes("initial-leaf"));
    assert.ok(this.emitted.every((m) => m.name === method.BRIDGE_PANEL_REPLY || m.name === method.BRIDGE_PANEL_SETTLE));
  }
}
const refused = (reason: string) => ({ kind: "refused", reason });

function defer<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

test("catalogue requires exact live command attribution, exact source, and one synchronous stable claimant", async () => {
  const f = new Fixture();
  f.pi.commands[0].sourceInfo.path = "/elsewhere/index.ts";
  assert.equal(f.route(), null);
  f.pi.commands[0].sourceInfo.path = PATH;
  f.pi.commands[0].name = "inventory";
  assert.equal(f.route(), null, "no guessing at a suffixed invocation");
  f.pi.commands[0].name = INVOCATION;
  f.pi.commands[0].source = "prompt";
  assert.equal(f.route(), null);
  f.pi.commands[0].source = "extension";
  f.pi.commands.push({ ...f.pi.commands[0] });
  assert.equal(f.route(), null);
  f.pi.commands.pop();
  const duplicate = ({ offer }: PanelProbe) => offer({ ...f.controller });
  f.pi.events.on(PANEL_PROBE, duplicate);
  assert.equal(f.route(), null);
  f.pi.events.off(PANEL_PROBE, duplicate);
  const overflow = ({ offer }: PanelProbe) => { for (let i = 0; i < 17; i++) offer({ ...f.controller, invocation: `other:${i}` }); };
  f.pi.events.on(PANEL_PROBE, overflow);
  assert.equal(f.route(), null);
  f.pi.events.off(PANEL_PROBE, overflow);
  const route = f.route();
  assert.ok(route);
  f.controller = { ...f.controller };
  assert.deepEqual(f.send({ kind: "open", route }), refused("stale"));
  f.pi.events.removeAllListeners(PANEL_PROBE);
  const deferred: Promise<void>[] = [];
  f.pi.events.on(PANEL_PROBE, ({ offer }: PanelProbe) => deferred.push(Promise.resolve().then(() => offer(f.controller))));
  assert.equal(f.route(), null);
  await Promise.all(deferred);
  assert.equal(f.route(), null);
  await Promise.all(deferred);
  assert.equal(f.prepared, 0);
  assert.equal(f.applied, 0);
  f.noLeak();
});

test("plain projection bounds reject private, ambiguous, and terminal-looking records; prepare needs a current enabled action and bounded review", () => {
  const f = new Fixture();
  let view = f.open();
  assert.deepEqual(f.send({ kind: "prepare", instance: view.instance, rev: view.rev, actionRef: "disabled" }), refused("stale"));
  assert.equal(f.prepared, 0);
  const original = f.controller.prepare;
  for (const invalid of [{ ...review, change: "" }, { ...review, location: "x".repeat(2049) }]) {
    f.controller = { ...f.controller, prepare: () => ({ review: invalid, material: null }) };
    view = f.open();
    assert.deepEqual(f.send({ kind: "prepare", instance: view.instance, rev: view.rev, actionRef: "change" }), refused("invalid"));
  }
  f.controller = { ...f.controller, prepare: original };
  const bad: unknown[] = [
    { ...snapshot(), actions: [{actionRef:"one",label:"One",key:"D"},{actionRef:"two",label:"Two",key:"D"}] },
    { ...snapshot(), actions: [{actionRef:"global",label:"Global",key:"R"}], rows:[
      {...snapshot().rows[0], actions:[{actionRef:"row",label:"Row",key:"R",disabledReason:"Unavailable"}]}
    ] },
    { ...snapshot(), rows: [{ ...snapshot().rows[0], actions: [{actionRef:"bad",label:"Unknown",key:"x"}] }] },
    { ...snapshot(), rows: [{ ...snapshot().rows[0], actions: [
      {actionRef:"one",label:"One",key:"A"}, {actionRef:"two",label:"Two",key:"A"},
    ] }] },
    { ...snapshot(), actions: [{ actionRef: "panel", label:"No panel-wide shortcut", direct: true }] },
    { ...snapshot(), rows: [{ ...snapshot().rows[0], actions: [
      { actionRef:"first", label:"One", direct:true }, { actionRef:"second", label:"Two", direct:true },
    ] }] },
    { ...snapshot(), rows: [{ ...snapshot().rows[0], actions: [{actionRef:"bad",label:"Bad",direct:"yes"}] }] },
    { ...snapshot(), sourcePath: PATH, secret: NO_WIRE },
    { ...snapshot(), title: `Unsafe\u202e${NO_WIRE}` },
    { ...snapshot(), title: "é".repeat(129) },
    { ...snapshot(), get title(): never { throw new Error("projection getter was executed"); } },
    { ...snapshot(), rows: Array.from({ length: 101 }, (_, i) => ({ ...snapshot().rows[0], id: String(i) })) },
    { ...snapshot(), rows: Array.from({ length: 40 }, (_, i) => ({ id: String(i), label: "row", actions: [],
      details: [{ label: "detail", value: "x".repeat(2048) }] })) },
    { ...snapshot(), actions: [{ actionRef: "disabled", label: "Duplicate across groups" }] },
  ];
  view = f.open();
  f.projection = { ...snapshot(), actions:[{actionRef:"global",label:"Clear",key:"C"}], rows:["one","two"].map(id=>({...snapshot().rows[0],id,actions:[{actionRef:id,label:"Refresh",key:"R"}]})) };
  const valid = f.send({kind:"read",instance:view.instance});
  assert.equal(valid.kind,"view"); assert.equal(valid.view.actions[0].key,"C");
  for (const value of bad) {
    f.projection = value as PanelProjection;
    assert.deepEqual(f.send({ kind: "read", instance: view.instance }), refused("invalid"));
  }
  assert.equal(f.applied, 0);
  f.noLeak();
});

test("normal append refreshes the same instance; branch, session and bridge epoch prevent stale effects", () => {
  const f = new Fixture();
  let view = f.open();
  let plan = f.plan(view);
  f.pi.leaf = "normal-append";
  const read = f.send({ kind: "read", instance: view.instance });
  assert.equal(read.kind, "view");
  assert.equal(read.view.instance, view.instance);
  assert.ok(read.view.rev > view.rev);
  assert.deepEqual(f.send({ kind: "apply", instance: view.instance, plan: plan.plan }, { job: "append-job" }), refused("stale"));
  view = read.view;
  plan = f.plan(view);
  f.projection = snapshot("different-private-revision");
  assert.deepEqual(f.send({ kind: "apply", instance: view.instance, plan: plan.plan }, { job: "revision-job" }), refused("stale"));
  view = f.open();
  plan = f.plan(view);
  f.pi.hooks.emit("session_tree", {});
  f.pi.hooks.emit("session_tree", {}); // Away and back, even if the leaf ID is unchanged.
  assert.deepEqual(f.send({ kind: "read", instance: view.instance }), refused("stale"));
  assert.deepEqual(f.send({ kind: "apply", instance: view.instance, plan: plan.plan }, { job: "branch-job" }), refused("stale"));
  view = f.open();
  plan = f.plan(view);
  f.pi.session = "other-session";
  assert.deepEqual(f.send({ kind: "apply", instance: view.instance, plan: plan.plan }, { job: "session-job" }), refused("stale"));
  view = f.open();
  plan = f.plan(view);
  f.epoch++;
  assert.deepEqual(f.send({ kind: "apply", instance: view.instance, plan: plan.plan }, { job: "epoch-job" }), refused("stale"));
  const route = f.route();
  assert.ok(route);
  f.pi.hooks.emit("session_shutdown", {});
  assert.deepEqual(f.send({ kind: "open", route }), refused("unavailable"));
  f.pi.start("tui");
  assert.deepEqual(f.send({ kind: "catalog" }), refused("unavailable"));
  assert.equal(f.applied, 0);
  assert.deepEqual(f.settled.map((j) => j.phase), Array(5).fill("noChange"));
  f.noLeak();
});

test("an active turn and queued input do not delay a panel action or release its own job guard", async () => {
  const f = new Fixture();
  const done = defer<PanelTerminal>();
  f.controller = { ...f.controller, apply: () => { f.applied++; return done.promise; } };
  f.pi.idle = false;
  f.pi.pending = true;
  const view = f.open();
  const plan = f.plan(view);
  const op = { kind: "apply", instance: view.instance, plan: plan.plan } as const;
  assert.equal(f.send(op,{ job:"busy-chat" }).kind, "job");
  assert.equal(f.applied, 1, "dispatched before either chat condition cleared");
  assert.deepEqual(f.send(op,{ job:"busy-chat" }), refused("busy"));
  done.resolve("succeeded");
  await done.promise;
  assert.deepEqual(f.settled, [{job:"busy-chat",phase:"succeeded"}]);
  assert.deepEqual(f.send(op,{ job:"consumed" }), refused("stale"));
  assert.equal(f.applied, 1);
  assert.equal(f.pi.idle,false);
  assert.equal(f.pi.pending,true);
  f.noLeak();
});

test("apply consumes the frozen reviewed material and synchronously validates before starting; cancellation is advisory and close is independent", async () => {
  const f = new Fixture();
  const done = defer<PanelTerminal>();
  const material = { values: [NO_WIRE] };
  let validate = false;
  let validated: LocalPanelPlan | undefined;
  let signal: AbortSignal | undefined;
  f.controller = { ...f.controller,
    prepare: () => ({ review, material }),
    validate(plan) { validated = plan; return validate; },
    apply(plan, abort, progress) {
      assert.equal(plan, validated);
      assert.ok(Object.isFrozen(plan));
      assert.ok(Object.isFrozen(plan.review));
      const privateMaterial = plan.material as { readonly values: readonly string[] };
      assert.ok(Object.isFrozen(privateMaterial.values));
      assert.equal(privateMaterial.values[0], NO_WIRE);
      f.applied++;
      signal = abort;
      progress("waitingForBrowser");
      return done.promise;
    },
  };
  const view = f.open();
  let plan = f.plan(view);
  const apply = (job: string) => f.send({ kind: "apply", instance: view.instance, plan: plan.plan }, { job });
  assert.deepEqual(apply("changed-material"), refused("stale"));
  assert.equal(f.applied, 0);
  assert.deepEqual(f.settled, [{ job: "changed-material", phase: "noChange" }]);
  validate = true;
  plan = f.plan(view);
  material.values[0] = "new-input-after-review";
  assert.deepEqual(apply("active-job"), { kind: "job", job: { job: "active-job", phase: "waitingForBrowser", canCancel: true } });
  assert.equal(f.applied, 1);
  assert.deepEqual(apply("active-job"), refused("busy")); // Never falsely settle the same pending job.
  assert.deepEqual(f.send({ kind: "cancelJob", instance: view.instance, job: "wrong" }), refused("stale"));
  const cancel = f.send({ kind: "cancelJob", instance: view.instance, job: "active-job" });
  assert.deepEqual(cancel, { kind: "job", job: { job: "active-job", phase: "waitingForBrowser", canCancel: false } });
  assert.equal(signal?.aborted, true);
  assert.deepEqual(f.send({ kind: "close", instance: view.instance }), { kind: "closed" });
  assert.equal(f.settled.length, 1, "neither cancellation nor close settles an ongoing job");
  done.resolve("partial");
  await done.promise;
  assert.deepEqual(f.settled, [{ job: "changed-material", phase: "noChange" }, { job: "active-job", phase: "partial" }]);
  f.noLeak();
});

test("a second owner's catalogue, open, or close does not strand the first owner's plan or job", async () => {
  const f = new Fixture();
  const done = defer<PanelTerminal>();
  let signal: AbortSignal | undefined;
  f.controller = { ...f.controller, apply(_plan, abort, progress) { signal = abort; progress("working"); return done.promise; } };
  const route = f.route();
  assert.ok(route);
  const first = f.send({ kind: "open", route });
  assert.equal(first.kind, "view");
  const firstId = first.view.instance;
  const plan = f.plan(first.view);

  assert.equal(f.route(), route);
  assert.deepEqual(f.send({ kind: "open", route: "failed-second-owner-open" }), refused("stale"));
  const commands = f.pi.commands;
  f.pi.commands = [];
  assert.equal(f.route(), null, "a temporarily absent command is not advertised");
  assert.deepEqual(f.send({ kind: "open", route }), refused("stale"));
  f.pi.commands = commands;
  assert.equal(f.route(), route, "a still-bound controller keeps the same route");
  const second = f.send({ kind: "open", route });
  assert.equal(second.kind, "view");
  const secondId = second.view.instance;
  assert.notEqual(secondId, firstId);

  assert.equal(f.send({ kind: "apply", instance: firstId, plan: plan.plan }, { job: "first-job" }).kind, "job");
  assert.equal(f.route(), route);
  const secondRead = f.send({ kind: "read", instance: secondId });
  assert.equal(secondRead.kind, "view");
  assert.equal(secondRead.view.job, null, "a different owner view has no job progress");
  assert.deepEqual(f.send({ kind: "cancelJob", instance: secondId, job: "first-job" }), refused("stale"));
  assert.deepEqual(f.send({ kind: "close", instance: secondId }), { kind: "closed" });
  assert.deepEqual(f.send({ kind: "read", instance: secondId }), refused("stale"));
  const firstRead = f.send({ kind: "read", instance: firstId });
  assert.equal(firstRead.kind, "view");
  assert.deepEqual(firstRead.view.job, { job: "first-job", phase: "working", canCancel: true });
  assert.equal(signal?.aborted, false);
  assert.equal(f.send({ kind: "cancelJob", instance: firstId, job: "first-job" }).kind, "job");
  assert.equal(signal?.aborted, true);
  assert.deepEqual(f.send({ kind: "close", instance: firstId }), { kind: "closed" });
  assert.deepEqual(f.settled, []);
  done.resolve("cancelled");
  await done.promise;
  assert.deepEqual(f.settled, [{ job: "first-job", phase: "cancelled" }]);
  f.noLeak();
});

test("bridge views are bounded and idle instances expire without cancelling or settling a job", async (t) => {
  const f = new Fixture();
  let now = 0;
  t.mock.method(performance, "now", () => now);
  const done = defer<PanelTerminal>();
  let signal: AbortSignal | undefined;
  f.controller = { ...f.controller, apply(_plan, abort) { signal = abort; return done.promise; } };
  const views = Array.from({ length: 16 }, () => f.open());
  const plan = f.plan(views[0]);
  assert.equal(f.send({ kind: "apply", instance: views[0].instance, plan: plan.plan }, { job: "expired-view-job" }).kind, "job");
  const route = f.route();
  assert.ok(route);
  assert.deepEqual(f.send({ kind: "open", route }), refused("busy"));
  now = 299_999;
  assert.equal(f.send({ kind: "read", instance: views[1].instance }).kind, "view");
  now = 300_001;
  assert.equal(f.send({ kind: "open", route }).kind, "view");
  assert.deepEqual(f.send({ kind: "read", instance: views[0].instance }), refused("stale"));
  assert.equal(f.send({ kind: "read", instance: views[1].instance }).kind, "view");
  assert.equal(signal?.aborted, false);
  assert.deepEqual(f.settled, []);
  done.resolve("succeeded");
  await done.promise;
  assert.deepEqual(f.settled, [{ job: "expired-view-job", phase: "succeeded" }]);
});

test("rejected effects and replaced bridge connections cannot release the old effect guard", async () => {
  for (const [outcome, sameEpoch] of [["error", true], ["unknown", true], ["succeeded", false]] as const) {
    const f = new Fixture();
    const done = defer<PanelTerminal>();
    let signal: AbortSignal | undefined;
    f.controller = { ...f.controller, apply(_plan, abort, progress) { signal = abort; progress("working"); return done.promise; } };
    const view = f.open();
    const plan = f.plan(view);
    assert.equal(f.send({ kind: "apply", instance: view.instance, plan: plan.plan }, { job: "guarded-job" }).kind, "job");
    if (!sameEpoch) {
      f.send({ kind: "close", instance: view.instance });
      assert.equal(signal?.aborted, false, "Close must not implicitly cancel");
      f.epoch++;
    }
    if (outcome === "error") done.reject(new Error(NO_WIRE));
    else done.resolve(outcome);
    await done.promise.catch(() => {});
    assert.deepEqual(f.settled, []);
    const current = f.open();
    if (sameEpoch) assert.deepEqual(f.send({ kind: "prepare", instance: current.instance, rev: current.rev, actionRef: "change" }), refused("busy"));
    f.noLeak();
  }
});

test("push decoding rejects argument injection, malformed job and extra fields", () => {
  const call = { launch: LAUNCH, token: "apply-token", job: "real-job", 
    op: { kind: "apply", instance: "instance", plan: "plan" } };
  assert.deepEqual(decodePanelCall(call), call);
  assert.equal(decodePanelCall({ ...call, launch: 0 }), undefined);
  assert.equal(decodePanelCall({ ...call, policy: [] }), undefined);
  assert.equal(decodePanelCall({ ...call, job: null }), undefined);
  assert.equal(decodePanelCall({ ...call, op: { ...call.op, command: NO_WIRE } }), undefined);
  assert.equal(decodePanelCall({ ...call, op: { ...call.op, plan: "plan\n" } }), undefined);
  assert.equal(decodePanelCall({ ...call, op: { kind: "open", route: "route" } }), undefined);
  assert.equal(decodePanelCall({ ...call, op: { kind: "catalog" }, job: null, scope: "session" }), undefined);
});

test("long-lived Unix bridge hello opts in and carries only typed panel replies, never stock Pi prompts", { timeout: 3000 }, async () => {
  const dir = await mkdtemp("/tmp/dp-");
  const socketPath = join(dir, "bridge.sock");
  const expectHello = defer<unknown>();
  const expectCatalog = defer<BridgePanelReply>();
  const unexpected: string[] = [];
  const logs: string[] = [];
  const server = createServer((socket) => {
    socket.on("error", () => {}); // The bridge can close with our last response still buffered.
    const codec = new LfJsonCodec();
    socket.setEncoding("utf8").on("data", (chunk: string) => {
      for (const frame of codec.push(chunk)) {
        const value = frame.value as { id: number; method: string; params: unknown };
        const send = (data: object) => socket.write(`${JSON.stringify({ jsonrpc: "2.0", ...data })}\n`);
        if (value.method === method.HELLO) {
          expectHello.resolve(value.params);
          send({ id: value.id, result: {} });
          send({ method: notification.BRIDGE_PANEL, params: { token: "wrong-shape", launch: LAUNCH, op: { kind: "catalog", script: NO_WIRE } } });
          send({ method: notification.BRIDGE_PANEL, params: { token: "catalog", launch: LAUNCH, op: { kind: "catalog" } } });
        } else if (value.method === method.BRIDGE_PANEL_REPLY && (value.params as BridgePanelReply).token === "catalog") {
          expectCatalog.resolve(value.params as BridgePanelReply);
          send({ id: value.id, result: {} });
        } else unexpected.push(frame.line);
      }
    });
  });
  const client = createBridgeClient({ socketPath, agentId: "fake-agent", panelLaunch: () => LAUNCH, log: (line) => logs.push(line) });
  const f = new Fixture();
  registerNativePanels(f.pi.api, client, LAUNCH);
  try {
    server.listen(socketPath);
    await once(server, "listening");
    f.pi.start();
    client.start();
    assert.equal((await expectHello.promise as { panelLaunch?: number }).panelLaunch, LAUNCH);
    const { reply } = await expectCatalog.promise;
    assert.equal(reply.kind, "catalog");
    assert.ok(reply.routes[0].route);
    assert.deepEqual(unexpected, []);
    assert.deepEqual(logs, []);
    assert.ok(!JSON.stringify(reply).includes(PATH));
    assert.ok(!JSON.stringify(reply).includes(NO_WIRE));
  } finally {
    client.stop();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    await rm(dir, { recursive: true, force: true });
  }
});
