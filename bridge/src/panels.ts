import { randomUUID } from "node:crypto";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import {
  method, notification, type BridgePanelCall, type PanelAction, type PanelJob,
  type PanelPhase, type PanelRefusal, type PanelReply, type PanelReview, type PanelView,
} from "./protocol.ts";

export const PANEL_PROBE = "demi:panel:probe:v1";
const MAX_BYTES = 64 * 1024;
const MAX_ROUTES = 16;
const MAX_VIEWS = 16;
const MAX_LABEL = 256;
const MAX_DETAIL = 2048;
const VIEW_TTL_MS = 300_000;
const PLAN_TTL_MS = 30_000;
export type PanelProgress = Extract<PanelPhase, "working" | "waitingForBrowser">;
export type PanelTerminal = Exclude<PanelPhase, "pending" | PanelProgress>;
const terminal = new Set<PanelTerminal>(["succeeded", "noChange", "partial", "failed", "unknown", "cancelled"]);

export interface PanelProjection extends Pick<PanelView, "title" | "summary" | "rows" | "actions"> {
  /** Private material revision. Change it whenever action preconditions change. */
  revision: string;
}
export type PanelMaterial = null | boolean | number | string | readonly PanelMaterial[] | { readonly [key: string]: PanelMaterial };
export interface LocalPanelPlan {
  readonly review: Readonly<PanelReview>;
  /** Finite, plain data. The bridge copies and freezes it; it never leaves Pi. */
  readonly material: PanelMaterial;
}
export interface PanelController {
  readonly v: 1;
  readonly invocation: string;
  readonly sourcePath: string;
  readonly canCancel?: boolean;
  snapshot(): PanelProjection;
  prepare(request: { rev: number; actionRef: string }): LocalPanelPlan;
  /** Pure, synchronous comparison of this exact plan against current material state. */
  validate(plan: LocalPanelPlan): boolean;
  /** Recheck material before any irreversible step after yielding. Settle only after all work completes. */
  apply(plan: LocalPanelPlan, signal: AbortSignal, progress: (phase: PanelProgress) => void): Promise<PanelTerminal>;
}
export interface PanelProbe { offer(controller: PanelController): void }

type Data = Record<string, unknown>;
const own = (object: object, key: string): unknown => Object.getOwnPropertyDescriptor(object, key)?.value;
class InvalidPanel extends Error {}
function check(ok: unknown): asserts ok { if (!ok) throw new InvalidPanel(); }
function plainRecord(value: unknown): value is Data {
  return value !== null && typeof value === "object" &&
    (Object.getPrototypeOf(value) === Object.prototype || Object.getPrototypeOf(value) === null);
}
function record(value: unknown, keys: readonly string[]): Data {
  check(plainRecord(value));
  for (const key of Reflect.ownKeys(value)) {
    check(typeof key === "string" && keys.includes(key) && "value" in Object.getOwnPropertyDescriptor(value, key)!);
  }
  return value;
}
function list<T>(value: unknown, max: number, map: (item: unknown) => T): T[] {
  check(Array.isArray(value) && value.length <= max && Reflect.ownKeys(value).length === value.length + 1);
  return Array.from({ length: value.length }, (_, i) => {
    const slot = Object.getOwnPropertyDescriptor(value, String(i));
    check(slot && "value" in slot);
    return map(slot.value);
  });
}
function id(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 64 && !/[^a-zA-Z0-9_.:-]/.test(value);
}
function identifier(value: unknown): string { check(id(value)); return value; }
export function validPanelLaunch(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value > 0 && value <= 0xffffffff;
}
function u32(value: unknown): value is number { return value === 0 || validPanelLaunch(value); }
function visible(value: unknown, max = MAX_LABEL): string {
  check(typeof value === "string" && value.length <= max && value.trim().length > 0 && Buffer.byteLength(value) <= max &&
    !/[\p{Cc}\p{Cs}\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069\ufeff]/u.test(value));
  return value;
}
function optionalText(value: unknown, max = MAX_LABEL): string | null {
  return value == null ? null : visible(value, max);
}
function refuse(reason: PanelRefusal): PanelReply { return { kind: "refused", reason }; }
function acceptSync<T>(value: T): T {
  if (value instanceof Promise) {
    // Wrong producer ABI. Do not let its rejection reach stderr as an unhandled exception.
    void value.catch(() => {});
    throw new InvalidPanel();
  }
  return value;
}

/** Decode the closed generated shape. This transport never carries paths, callbacks or action arguments. */
export function decodePanelCall(value: unknown): BridgePanelCall | undefined {
  try {
    const raw = record(value, ["token", "launch", "op", "job"]);
    const token = identifier(raw.token);
    check(validPanelLaunch(raw.launch));
    const launch = raw.launch;
    check(plainRecord(raw.op));
    const kind = own(raw.op, "kind");
    if (kind === "apply") {
      const { instance, plan } = record(raw.op, ["kind", "instance", "plan"]);
      return { token, launch, job: identifier(raw.job),
        op: { kind, instance: identifier(instance), plan: identifier(plan) } };
    }
    check(raw.job == null);
    switch (kind) {
      case "catalog":
        record(raw.op, ["kind"]);
        return { token, launch, op: { kind } };
      case "open":
        return { token, launch, op: { kind, route: identifier(record(raw.op, ["kind", "route"]).route) } };
      case "read": case "close":
        return { token, launch, op: { kind, instance: identifier(record(raw.op, ["kind", "instance"]).instance) } };
      case "prepare": {
        const { instance, rev, actionRef } = record(raw.op, ["kind", "instance", "rev", "actionRef"]);
        check(u32(rev));
        return { token, launch, op: { kind, instance: identifier(instance), rev, actionRef: identifier(actionRef) } };
      }
      case "cancelJob": {
        const { instance, job } = record(raw.op, ["kind", "instance", "job"]);
        return { token, launch, op: { kind, instance: identifier(instance), job: identifier(job) } };
      }
    }
  } catch { /* Malformed requests are never executed. */ }
  return undefined;
}

type Projection = Omit<PanelView, "instance" | "rev" | "job">;
function project(value: unknown): { projection: Projection; fingerprint: string } {
  const raw = record(acceptSync(value), ["revision", "title", "summary", "rows", "actions"]);
  const revision = visible(raw.revision);
  const offered = new Set<string>();
  const rows = new Set<string>();
  const unique = (seen: Set<string>, value: unknown) => {
    const ref = identifier(value);
    check(!seen.has(ref));
    seen.add(ref);
    return ref;
  };
  const panelKeys = new Set<string>();
  const actions = (data: unknown, row = false) => {
    let marked = false;
    const keys = row ? new Set(panelKeys) : panelKeys;
    return list(data, 16, (item): PanelAction => {
      const a = record(item, ["actionRef", "label", "disabledReason", "direct", "key"]);
      check(a.direct === undefined || typeof a.direct === "boolean");
      if (a.direct) { check(row && !marked); marked = true; }
      const key = a.key;
      if (key !== undefined) { check((typeof key === "string" && key.length === 1 && /^[A-Z]$/.test(key)) && !keys.has(key)); keys.add(key); }
      return { ...(key !== undefined ? { key } : {}), ...(a.direct ? { direct: true } : {}), actionRef: unique(offered, a.actionRef), label: visible(a.label), disabledReason: optionalText(a.disabledReason) };
    });
  };
  const panelActions = actions(raw.actions);
  const projection: Projection = {
    title: visible(raw.title), summary: optionalText(raw.summary, MAX_DETAIL), actions: panelActions,
    rows: list(raw.rows, 100, (item) => {
      const r = record(item, ["id", "label", "group", "state", "details", "actions"]);
      return { id: unique(rows, r.id), label: visible(r.label), group: optionalText(r.group), state: optionalText(r.state),
        details: list(r.details, 16, (item) => {
          const d = record(item, ["label", "value"]);
          return { label: visible(d.label), value: visible(d.value, MAX_DETAIL) };
        }), actions: actions(r.actions, true) };
    }),
  };
  return { projection, fingerprint: JSON.stringify([revision, projection]) };
}
function prepared(value: unknown): { review: PanelReview; plan: LocalPanelPlan } {
  const raw = record(acceptSync(value), ["review", "material"]);
  const r = record(raw.review, ["change", "location"]);
  const review: PanelReview = { change: visible(r.change, MAX_DETAIL), location: visible(r.location, MAX_DETAIL) };
  const plan = Object.freeze({ review: Object.freeze(review), material: freezeMaterial(raw.material) });
  return { review, plan };
}
function freezeMaterial(value: unknown): PanelMaterial {
  let budget = MAX_BYTES;
  let nodes = 2048;
  const copy = (item: unknown, depth: number): PanelMaterial => {
    check(depth <= 16 && --nodes >= 0);
    if (item === null || typeof item === "boolean" || (typeof item === "number" && Number.isFinite(item))) return item;
    if (typeof item === "string") {
      budget -= Buffer.byteLength(item);
      check(budget >= 0);
      return item;
    }
    if (Array.isArray(item)) return Object.freeze(list(item, 2048, (part) => copy(part, depth + 1)));
    check(plainRecord(item));
    const keys = Reflect.ownKeys(item);
    check(keys.length <= nodes);
    const result: Record<string, PanelMaterial> = Object.create(null);
    for (const key of keys) {
      check(typeof key === "string");
      const slot = Object.getOwnPropertyDescriptor(item, key)!;
      check("value" in slot);
      budget -= Buffer.byteLength(key);
      check(budget >= 0);
      result[key] = copy(slot.value, depth + 1);
    }
    return Object.freeze(result);
  };
  return copy(value, 0);
}

interface Offer {
  controller: PanelController;
  snapshot: PanelController["snapshot"];
  prepare: PanelController["prepare"];
  validate: PanelController["validate"];
  apply: PanelController["apply"];
  sourcePath: string;
  canCancel: boolean;
}
interface Route { id: string; invocation: string; offer: Offer; session: string }
function sameOffer(a: Offer, b: Offer): boolean {
  return a.controller === b.controller && a.sourcePath === b.sourcePath && a.snapshot === b.snapshot &&
    a.prepare === b.prepare && a.validate === b.validate && a.apply === b.apply && a.canCancel === b.canCancel;
}
interface Plan { id: string; born: number; plan: LocalPanelPlan }
interface View {
  id: string;
  route: Route;
  rev: number;
  leaf: string | null;
  fingerprint: string;
  touched: number;
  plan?: Plan;
  job?: Job;
}
interface Job { id: string; phase: PanelPhase; canCancel: boolean; abort: AbortController }
type PanelPi = Pick<ExtensionAPI, "on" | "events" | "getCommands">;
type PanelClient = Pick<BridgeClient, "onNotification" | "isCurrentEpoch" | "callInEpoch">;

export function registerNativePanels(pi: PanelPi, client: PanelClient, launch: number): void {
  const service = new NativePanels(pi, client, launch);
  pi.on("session_start", (_, ctx) => service.start(ctx));
  pi.on("session_tree", () => service.invalidate());
  pi.on("session_shutdown", () => service.start(undefined));
  client.onNotification((push, epoch) => {
    if (push.method === notification.BRIDGE_PANEL) service.receive(push.params, epoch);
  });
}

class NativePanels {
  private ctx?: ExtensionContext;
  private epoch?: number;
  private generation = 0;
  private routes = new Map<string, Route>();
  private readonly views = new Map<string, View>();
  private active?: Job;

  private readonly pi: PanelPi;
  private readonly client: PanelClient;
  private readonly launch: number;

  constructor(pi: PanelPi, client: PanelClient, launch: number) {
    this.pi = pi;
    this.client = client;
    this.launch = launch;
  }

  start(ctx?: ExtensionContext): void {
    this.invalidate();
    this.ctx = ctx?.mode === "rpc" ? ctx : undefined;
  }
  invalidate(): void {
    this.generation++;
    this.routes.clear();
    this.views.clear();
  }
  receive(call: BridgePanelCall, epoch: number): void {
    if (!this.client.isCurrentEpoch(epoch)) return;
    if (this.epoch !== epoch) {
      this.epoch = epoch;
      this.invalidate();
    }
    let reply: PanelReply;
    try { reply = this.execute(call, epoch); }
    catch (error) { reply = refuse(error instanceof InvalidPanel ? "invalid" : "unavailable"); }
    // Neither ACK failure nor a closed view is evidence about the effect.
    void this.client.callInEpoch(epoch, method.BRIDGE_PANEL_REPLY, { token: call.token, reply }).catch(() => {});
    if (call.op.kind === "apply" && call.job && reply.kind === "refused" && this.active?.id !== call.job) {
      this.settle(epoch, call.job, "noChange");
    }
  }

  private settle(epoch: number, job: string, phase: PanelTerminal): void {
    if (phase !== "unknown" && this.client.isCurrentEpoch(epoch)) {
      void this.client.callInEpoch(epoch, method.BRIDGE_PANEL_SETTLE, { job, phase }).catch(() => {});
    }
  }

  private discover(): Map<string, Offer> {
    const found = new Map<string, Offer>();
    if (typeof this.pi.events?.emit !== "function" || typeof this.pi.getCommands !== "function") return found;
    const candidates: PanelController[] = [];
    let accepting = true;
    let overflow = false;
    try {
      this.pi.events.emit(PANEL_PROBE, Object.freeze<PanelProbe>({ offer(controller) {
        if (!accepting) return;
        if (candidates.length === MAX_ROUTES) { overflow = true; return; }
        candidates.push(controller);
      } }));
    } finally { accepting = false; }
    if (overflow) return found;
    const commands = this.pi.getCommands();
    for (const controller of candidates) {
      if (!plainRecord(controller)) continue;
      const invocation = own(controller, "invocation");
      if (!id(invocation)) continue;
      if (candidates.filter((c) => plainRecord(c) && own(c, "invocation") === invocation).length !== 1) continue;
      const matches = commands.filter((c) => c.name === invocation);
      if (matches.length !== 1 || matches[0].source !== "extension") continue;
      const path = matches[0].sourceInfo?.path;
      const { v, sourcePath, snapshot, prepare, validate, apply, canCancel } = Object.fromEntries(
        ["v", "sourcePath", "snapshot", "prepare", "validate", "apply", "canCancel"].map((k) => [k, own(controller, k)]),
      );
      if (v !== 1 || typeof path !== "string" || !path || sourcePath !== path ||
          typeof snapshot !== "function" || typeof prepare !== "function" || typeof validate !== "function" ||
          typeof apply !== "function" || (canCancel !== undefined && typeof canCancel !== "boolean")) continue;
      found.set(invocation, { controller, sourcePath: path, canCancel: canCancel === true,
        snapshot: snapshot as PanelController["snapshot"], prepare: prepare as PanelController["prepare"],
        validate: validate as PanelController["validate"], apply: apply as PanelController["apply"] });
    }
    return found;
  }
  private bound(route: Route): boolean {
    if (this.routes.get(route.invocation) !== route) return false;
    try {
      const now = this.discover().get(route.invocation);
      return !!now && sameOffer(now, route.offer);
    } catch { return false; }
  }
  private snapshot(view: View, leaf: string | null): PanelView {
    const { controller, snapshot } = view.route.offer;
    const { projection, fingerprint } = project(snapshot.call(controller));
    const changed = fingerprint !== view.fingerprint || leaf !== view.leaf;
    const rev = view.rev + Number(changed);
    check(u32(rev));
    const publicView: PanelView = {
      ...projection, instance: view.id, rev, job: view.job ? publicJob(view.job) : null,
    };
    check(Buffer.byteLength(JSON.stringify({ kind: "view", view: publicView })) <= MAX_BYTES);
    if (changed) {
      view.fingerprint = fingerprint;
      view.leaf = leaf;
      view.rev = rev;
      view.plan = undefined;
    }
    return publicView;
  }
  private execute(call: BridgePanelCall, epoch: number): PanelReply {
    const ctx = this.ctx;
    if (!ctx || call.launch !== this.launch) return refuse("unavailable");
    const manager = ctx.sessionManager;
    const session = manager.getSessionId();
    const generation = this.generation;
    const live = () => this.ctx === ctx && generation === this.generation && this.client.isCurrentEpoch(epoch) && manager.getSessionId() === session;
    const { op } = call;
    const now = performance.now();
    // A Close can be lost. Reclaim only that instance, never settle or cancel its job.
    for (const [id, view] of this.views) {
      if (view.route.session !== session || now - view.touched > VIEW_TTL_MS) this.views.delete(id);
    }
    if (op.kind === "catalog") {
      const found = this.discover();
      if (!live()) return refuse("stale");
      const next = new Map<string, Route>();
      const routes = Array.from(found, ([invocation, offer]) => {
        const old = this.routes.get(invocation);
        const route = old && old.session === session && sameOffer(old.offer, offer)
          ? old : { id: randomUUID(), invocation, offer, session };
        next.set(invocation, route);
        return { invocation, route: route.id };
      });
      // A transient non-offer during another owner's probe must not rotate
      // an existing view's identity. Keep at most MAX_VIEWS such old routes;
      // none are advertised or usable without a fresh, exact live match.
      for (const { route } of this.views.values()) {
        if (!next.has(route.invocation) && this.routes.get(route.invocation) === route) next.set(route.invocation, route);
      }
      this.routes = next;
      return { kind: "catalog", routes };
    }
    if (op.kind === "open") {
      if (this.views.size >= MAX_VIEWS) return refuse("busy");
      const route = [...this.routes.values()].find((route) => route.id === op.route);
      if (!route || route.session !== session || !this.bound(route) || !live()) return refuse("stale");
      const leaf = manager.getLeafId();
      const view: View = { id: randomUUID(), route, rev: 0, leaf, fingerprint: "", touched: now };
      const projection = this.snapshot(view, leaf);
      if (!live() || manager.getLeafId() !== leaf) return refuse("stale");
      this.views.set(view.id, view);
      return { kind: "view", view: projection };
    }
    const view = this.views.get(op.instance);
    if (!view) return refuse("stale");
    if (op.kind === "close") { this.views.delete(view.id); return { kind: "closed" }; }
    const plan = view.plan;
    if (op.kind === "apply" || op.kind === "prepare") view.plan = undefined;
    if (!this.bound(view.route) || !live()) {
      this.views.delete(view.id);
      return refuse("stale");
    }
    view.touched = now;
    if (op.kind === "cancelJob") {
      const job = view.job;
      if (!job || job.id !== op.job || job !== this.active || !job.canCancel || terminal.has(job.phase as PanelTerminal)) return refuse("stale");
      job.canCancel = false;
      job.abort.abort();
      return { kind: "job", job: publicJob(job) };
    }
    if ((op.kind === "prepare" || op.kind === "apply") && this.active) return refuse("busy");
    const leaf = manager.getLeafId();
    const unchanged = () => live() && this.views.get(view.id) === view && manager.getLeafId() === leaf;
    const oldRev = view.rev;
    let projection: PanelView;
    try { projection = this.snapshot(view, leaf); }
    catch (error) { view.plan = undefined; throw error; }
    if (!unchanged()) return refuse("stale");
    if (op.kind === "read") return { kind: "view", view: projection };
    const { offer } = view.route;
    const { controller } = offer;
    if (op.kind === "prepare") {
      if (projection.rev !== op.rev || ![...projection.actions, ...projection.rows.flatMap((r) => r.actions)]
        .some((a) => a.actionRef === op.actionRef && a.disabledReason == null)) return refuse("stale");
      const { review, plan } = prepared(offer.prepare.call(controller, { rev: op.rev, actionRef: op.actionRef }));
      if (!unchanged()) return refuse("stale");
      const id = randomUUID();
      view.plan = { id, born: performance.now(), plan };
      return { kind: "prepared", prepared: { instance: view.id, rev: view.rev, plan: id, review } };
    }
    const jobId = call.job;
    if (!jobId) return refuse("invalid");
    if (!plan || plan.id !== op.plan || performance.now() - plan.born > PLAN_TTL_MS || oldRev !== view.rev) return refuse("stale");
    if (acceptSync(offer.validate.call(controller, plan.plan)) !== true || !unchanged()) return refuse("stale");
    const job: Job = { id: jobId, phase: "pending", canCancel: offer.canCancel, abort: new AbortController() };
    view.job = this.active = job;
    const finish = (result: unknown) => {
      const phase = terminal.has(result as PanelTerminal) ? result as PanelTerminal : "unknown";
      job.phase = phase;
      job.canCancel = false;
      // Unknown (including a thrown/rejected effect) is not positive settlement.
      if (phase !== "unknown") this.active = undefined;
      this.settle(epoch, job.id, phase);
    };
    try {
      const result = offer.apply.call(controller, plan.plan, job.abort.signal, (phase) => {
        if (this.active === job && !terminal.has(job.phase as PanelTerminal) && (phase === "working" || phase === "waitingForBrowser")) job.phase = phase;
      });
      if (result instanceof Promise) void result.then(finish, () => finish("unknown"));
      else finish("unknown");
    } catch { finish("unknown"); }
    return { kind: "job", job: publicJob(job) };
  }
}
function publicJob(job: Job): PanelJob { return { job: job.id, phase: job.phase, canCancel: job.canCancel }; }
