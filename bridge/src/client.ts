import { createConnection, type Socket } from "node:net";
import {
  PROTOCOL_VERSION, method, notification,
  type CallParams, type Hello, type Method, type MethodParams, type MethodResult,
  type Notification, type WaitParams, type WaitResult,
} from "./protocol.ts";
import { decodePanelCall, validPanelLaunch } from "./panels.ts";
import { describe, isRecord } from "./util.ts";

const DEFAULT_RECONNECT_INITIAL_MS = 250;
const DEFAULT_RECONNECT_MAX_MS = 10_000;
type RpcRecord = Record<string, unknown>;
interface Reply {
  receive: (record: RpcRecord) => void;
  lost?: (reason?: string) => void;
}

export class LfJsonCodec {
  private input = "";

  push(chunk: string): { line: string; value?: unknown; error?: Error }[] {
    this.input += chunk;
    const records: { line: string; value?: unknown; error?: Error }[] = [];
    for (;;) {
      const newline = this.input.indexOf("\n");
      if (newline === -1) break;
      let line = this.input.slice(0, newline);
      this.input = this.input.slice(newline + 1);
      if (line.endsWith("\r")) line = line.slice(0, -1);
      if (!line) continue;
      try { records.push({ line, value: JSON.parse(line) as unknown }); }
      catch (error) { records.push({ line, error: error instanceof Error ? error : new Error(String(error)) }); }
    }
    return records;
  }
}

export function encodeCall<M extends Method>(id: number, rpcMethod: M, params: MethodParams<M>): string {
  return `${JSON.stringify({ jsonrpc: "2.0", id, method: rpcMethod, params })}\n`;
}

export type NotificationHandler = (notification: Notification, epoch: number) => void | Promise<void>;

export interface CallOptions {
  signal?: AbortSignal;
  /** Absolute Unix time in milliseconds. Unwritten calls are dropped at this boundary. */
  deadline?: number;
}

export interface BridgeClient {
  /** Start (or explicitly restart) the session connection. */
  start(): void;
  /** Stop reconnecting and close the session connection and its wait sockets. */
  stop(): void;
  /** Call a daemon method after the hello handshake. Does not start a stopped client. */
  call<M extends Method>(method: M, ...params: CallParams<M>): Promise<MethodResult<M>>;
  /** Call with cancellation/deadline; an unwritten request is removed from the queue. */
  callWith<M extends Method>(method: M, params: MethodParams<M>, options?: CallOptions): Promise<MethodResult<M>>;
  /** Immediate call on the notification's live connection; never queued across epochs. */
  callInEpoch<M extends Method>(epoch: number, method: M, ...params: CallParams<M>): Promise<MethodResult<M>>;
  /** True only while this notification's session connection is still live and handshaken. */
  isCurrentEpoch(epoch: number): boolean;
  /** Wait-only CLI operation on its own identity-bound connection. */
  wait(params: WaitParams, signal?: AbortSignal, deadline?: number): Promise<WaitResult>;
  /** Listen for daemon notifications; the returned function unsubscribes. */
  onNotification(handler: NotificationHandler): () => void;
}

export interface BridgeClientOptions {
  socketPath: string;
  agentId: string;
  /** Present only when the extension is running in the reserved headless RPC launch. */
  panelLaunch?: () => number | undefined;
  log?: (message: string) => void;
  reconnectInitialMs?: number;
  reconnectMaxMs?: number;
}

export class BridgeRpcError extends Error {
  readonly code: number;
  constructor(message: string, code: number) {
    super(message);
    this.name = "BridgeRpcError";
    this.code = code;
  }
}

/** The request was not written, or this operation tolerates a lost reply. */
export class BridgeDisconnectedError extends Error {
  constructor(message = "Demi daemon connection closed before the reply arrived") {
    super(message);
    this.name = "BridgeDisconnectedError";
  }
}

/** A mutating request was written but its outcome was not received. Never replay it. */
export class BridgeUncertainError extends Error {
  readonly method: Method;
  constructor(rpcMethod: Method, reason = "the connection closed before its reply arrived") {
    super(`Demi call ${rpcMethod} may have committed: ${reason}. The bridge did not replay it.`);
    this.name = "BridgeUncertainError";
    this.method = rpcMethod;
  }
}

export class BridgeStaleEpochError extends Error {
  constructor() {
    super("Demi bridge connection changed before the acknowledgement could be sent");
    this.name = "BridgeStaleEpochError";
  }
}

export class BridgeDeadlineError extends Error {
  constructor(message = "Demi bridge call deadline elapsed before the request was written") {
    super(message);
    this.name = "BridgeDeadlineError";
  }
}

interface PendingCall extends CallOptions {
  method: Method;
  params: object;
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  /** Only present once socket.write has accepted the request. */
  forgetReply?: () => void;
  onAbort?: () => void;
  deadlineTimer?: ReturnType<typeof setTimeout>;
}

interface RpcConnectionOptions {
  socketPath: string;
  hello: Hello;
  source: "daemon" | "wait";
  log: (message: string) => void;
  ready: () => void;
  refused: (error: Error) => void;
  notification?: (record: RpcRecord) => void;
  closed: () => void;
}

/** Per-socket hello, framing, ids, replies, and disconnect; it never reconnects or queues. */
class RpcConnection {
  private readonly socket: Socket;
  private readonly options: RpcConnectionOptions;
  private readonly codec = new LfJsonCodec();
  private readonly replies = new Map<number, Reply>();
  private nextId = 0;
  private handshaken = false;

  get ready(): boolean { return this.handshaken && this.socket.writable; }

  constructor(options: RpcConnectionOptions) {
    this.options = options;
    this.socket = createConnection({ path: options.socketPath });
    this.socket.setEncoding("utf8");
    this.socket.on("connect", () => {
      try { this.request(method.HELLO, options.hello, { receive: (reply) => this.handshake(reply) }); }
      catch { this.close(); }
    });
    this.socket.on("data", (chunk: string) => this.receive(chunk));
    this.socket.on("error", (error) => options.log(`${options.source} socket error: ${error.message}`));
    this.socket.on("close", () => {
      this.close();
      options.closed();
    });
  }

  request<M extends Method>(rpcMethod: M, params: MethodParams<M>, reply: Reply, beforeWrite?: () => Error | undefined): () => void {
    const id = ++this.nextId;
    const line = encodeCall(id, rpcMethod, params);
    const blocked = beforeWrite?.();
    if (blocked) throw blocked;
    const writeError = () => new BridgeDisconnectedError(`could not write ${this.options.source === "daemon" ? `daemon call ${rpcMethod}` : rpcMethod}`);
    if (!this.socket.writable) throw writeError();
    try {
      this.socket.write(line, (error) => {
        if (error) {
          this.close();
          this.options.log(`socket write failed: ${error.message}`);
        }
      });
    } catch (error) {
      this.close();
      this.options.log(`socket write failed: ${describe(error)}`);
      throw writeError();
    }
    // A normal return, even false (backpressure), has handed the frame to Node.
    this.replies.set(id, reply);
    return () => { this.replies.delete(id); };
  }

  close(reason?: string): void {
    this.socket.destroy();
    const replies = [...this.replies.values()];
    this.replies.clear();
    for (const reply of replies) reply.lost?.(reason);
  }

  private handshake(reply: RpcRecord): void {
    if (isRecord(reply.error)) {
      const error = createBridgeRpcError(reply.error);
      this.options.refused(error);
      this.close();
    } else if (!("result" in reply)) {
      this.options.log("hello returned no result");
      this.close();
    } else {
      this.handshaken = true;
      this.options.ready();
    }
  }

  private receive(chunk: string): void {
    for (const frame of this.codec.push(chunk)) {
      if (this.socket.destroyed) return;
      if (frame.error) {
        // A corrupt frame could be the only reply to a committed mutation.
        this.options.log(`closing connection after invalid ${this.options.source} JSON: ${describe(frame.error)}`);
        this.close();
        return;
      }
      if (!isRecord(frame.value)) continue;
      const record = frame.value;
      if (typeof record.id === "number") {
        const reply = this.replies.get(record.id);
        if (reply) {
          this.replies.delete(record.id);
          reply.receive(record);
        }
      } else if (this.ready && typeof record.method === "string" && !("id" in record)) {
        this.options.notification?.(record);
      }
    }
  }
}

/** JSON-RPC client for the long-lived bridge session and isolated wait sockets. */
class JsonRpcBridgeClient implements BridgeClient {
  private connection: RpcConnection | undefined;
  private active = false;
  private epoch = 0;
  private retryTimer: ReturnType<typeof setTimeout> | undefined;
  private retryMs: number;
  private readonly waiting = new Set<PendingCall>();
  private readonly listeners = new Set<NotificationHandler>();
  private readonly waitSockets = new Set<() => void>();
  private readonly options: BridgeClientOptions;

  private get initialRetryMs(): number { return this.options.reconnectInitialMs ?? DEFAULT_RECONNECT_INITIAL_MS; }
  constructor(options: BridgeClientOptions) { this.options = options; this.retryMs = this.initialRetryMs; }

  start(): void {
    if (this.active) return;
    this.active = true;
    this.retryMs = this.initialRetryMs;
    this.open();
  }

  stop(): void {
    this.active = false;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = undefined;
    for (const call of this.waiting) this.finish(call, new BridgeDisconnectedError("Demi bridge connection stopped before the request was written"));
    const connection = this.connection;
    this.connection = undefined;
    connection?.close("the bridge session shut down before its reply arrived");
    for (const close of this.waitSockets) close();
  }

  call<M extends Method>(rpcMethod: M, ...[params = {}]: CallParams<M>): Promise<MethodResult<M>> { return this.enqueue(rpcMethod, params as MethodParams<M>); }
  callWith<M extends Method>(rpcMethod: M, params: MethodParams<M>, options: CallOptions = {}): Promise<MethodResult<M>> { return this.enqueue(rpcMethod, params, options); }
  callInEpoch<M extends Method>(epoch: number, rpcMethod: M, ...[params = {}]: CallParams<M>): Promise<MethodResult<M>> {
    return this.enqueue(rpcMethod, params as MethodParams<M>, {}, epoch);
  }
  isCurrentEpoch(epoch: number): boolean { return this.connection?.ready === true && this.epoch === epoch; }

  wait(params: WaitParams, signal?: AbortSignal, deadline?: number): Promise<WaitResult> {
    if (!this.active) return Promise.reject(new Error("Demi bridge connection stopped"));
    if (signal?.aborted) return Promise.reject(abortError(signal));
    if (deadline !== undefined && deadline <= Date.now()) return Promise.reject(new BridgeDeadlineError("wait transport deadline elapsed before connecting"));

    return new Promise<WaitResult>((resolve, reject) => {
      let connection: RpcConnection | undefined;
      let requestWritten = false;
      let deadlineTimer: ReturnType<typeof setTimeout> | undefined;
      const finish = (error?: Error, value?: WaitResult) => {
        if (!this.waitSockets.delete(close)) return;
        signal?.removeEventListener("abort", onAbort);
        if (deadlineTimer) clearTimeout(deadlineTimer);
        connection?.close();
        if (error) reject(error); else resolve(value!);
      };
      const close = () => finish(new Error("Demi bridge connection stopped"));
      const onAbort = () => finish(abortError(signal!));
      const waitDeadlineError = () => new BridgeDeadlineError("wait transport deadline elapsed before agents.wait was written");
      const beforeWrite = () => signal?.aborted ? abortError(signal)
        : deadline !== undefined && deadline <= Date.now() ? waitDeadlineError() : undefined;
      const onDeadline = () => finish(requestWritten ? new BridgeUncertainError(method.AGENTS_WAIT, "the wait response deadline elapsed") : waitDeadlineError());
      const response = (record: RpcRecord) => isRecord(record.error) ? finish(createBridgeRpcError(record.error))
        : "result" in record ? finish(undefined, record.result as WaitResult)
        : finish(new BridgeUncertainError(method.AGENTS_WAIT, "the wait reply returned no result"));
      this.waitSockets.add(close);
      signal?.addEventListener("abort", onAbort, { once: true });
      if (deadline !== undefined) deadlineTimer = setTimeout(onDeadline, Math.max(0, deadline - Date.now()));
      try {
        connection = new RpcConnection({
          socketPath: this.options.socketPath,
          hello: { client: "cli", protocolVersion: PROTOCOL_VERSION, agentId: this.options.agentId },
          source: "wait",
          log: (message) => this.log(message),
          refused: finish,
          ready: () => {
            const blocked = beforeWrite();
            if (blocked) return finish(blocked);
            try {
              connection!.request(method.AGENTS_WAIT, params, { receive: response }, beforeWrite);
              requestWritten = true;
            } catch (error) { finish(asError(error)); }
          },
          closed: () => finish(requestWritten && params.timeoutMs === 0 ? new BridgeUncertainError(method.AGENTS_WAIT) : new BridgeDisconnectedError()),
        });
      } catch (error) { finish(asError(error)); }
    });
  }

  onNotification(handler: NotificationHandler): () => void {
    this.listeners.add(handler);
    return () => this.listeners.delete(handler);
  }

  private enqueue<M extends Method>(rpcMethod: M, params: MethodParams<M>, options: CallOptions = {}, epoch?: number): Promise<MethodResult<M>> {
    return new Promise((resolve, reject) => {
      if (epoch !== undefined && !this.isCurrentEpoch(epoch)) return reject(new BridgeStaleEpochError());
      if (!this.active) return reject(new Error("Demi bridge connection stopped"));
      const blocked = callBlocker(options);
      if (blocked) return reject(blocked);

      const call: PendingCall = { method: rpcMethod, params: params as object, resolve: (value) => resolve(value as MethodResult<M>), reject,
        signal: options.signal, deadline: options.deadline };
      if (options.signal) {
        call.onAbort = () => this.cancel(call, abortError(options.signal!));
        options.signal.addEventListener("abort", call.onAbort, { once: true });
      }
      if (options.deadline !== undefined) call.deadlineTimer = setTimeout(() => this.cancel(call, new BridgeDeadlineError()), Math.max(0, options.deadline - Date.now()));

      if (epoch !== undefined) this.writeCall(this.connection!, call, epoch);
      else {
        this.waiting.add(call);
        this.flush();
      }
    });
  }

  private cancel(call: PendingCall, reason: Error): void {
    this.finish(call, call.forgetReply ? this.writtenFailure(call.method, reason.message) : reason);
  }

  private finish(call: PendingCall, error?: Error, value?: unknown): void {
    this.waiting.delete(call);
    call.forgetReply?.();
    call.forgetReply = undefined;
    if (call.deadlineTimer) clearTimeout(call.deadlineTimer);
    if (call.signal && call.onAbort) call.signal.removeEventListener("abort", call.onAbort);
    if (error) call.reject(error); else call.resolve(value);
  }

  private open(): void {
    if (!this.active || this.connection) return;
    try {
      let connection!: RpcConnection;
      const panelLaunch = this.options.panelLaunch?.();
      if (!this.active || this.connection) return;
      const epoch = ++this.epoch;
      connection = new RpcConnection({
        socketPath: this.options.socketPath,
        hello: { client: "bridge", protocolVersion: PROTOCOL_VERSION, agentId: this.options.agentId,
          panelLaunch: validPanelLaunch(panelLaunch) ? panelLaunch : undefined, bridgeCoordination: true },
        source: "daemon",
        log: (message) => this.log(message),
        ready: () => {
          if (this.connection !== connection) return;
          this.retryMs = this.initialRetryMs;
          this.flush();
        },
        refused: (error) => {
          if (this.connection !== connection) return;
          for (const call of this.waiting) this.finish(call, error);
          this.log(`hello refused: ${error.message}`);
        },
        notification: (record) => this.notify(connection, epoch, record),
        closed: () => this.disconnected(connection),
      });
      this.connection = connection;
    } catch (error) {
      this.log(`connect failed: ${describe(error)}`);
      this.reconnect();
    }
  }

  private notify(connection: RpcConnection, epoch: number, record: RpcRecord): void {
    const push = decodeNotification(record);
    if (!push) return;
    for (const listener of [...this.listeners]) {
      if (this.connection !== connection || !connection.ready) return;
      try {
        const result = listener(push, epoch);
        if (result && typeof result.then === "function") void result.catch((error: unknown) => this.log(`notification handler failed: ${describe(error)}`));
      } catch (error) { this.log(`notification handler failed: ${describe(error)}`); }
    }
  }

  private flush(): void {
    const connection = this.connection;
    if (!connection) return;
    for (const call of this.waiting) {
      if (!connection.ready || this.connection !== connection) return;
      this.waiting.delete(call);
      this.writeCall(connection, call);
    }
  }

  private writeCall(connection: RpcConnection, call: PendingCall, epoch?: number): void {
    const blocked = callBlocker(call);
    if (blocked) return this.finish(call, blocked);
    try {
      call.forgetReply = connection.request(call.method, call.params as MethodParams<typeof call.method>, {
        receive: (record) => isRecord(record.error) ? this.finish(call, createBridgeRpcError(record.error))
          : "result" in record ? this.finish(call, undefined, record.result)
          : this.finish(call, this.writtenFailure(call.method, `Demi call ${call.method} returned no result`)),
        lost: (reason) => this.finish(call, this.writtenFailure(call.method, reason)),
      }, () => {
        if (epoch !== undefined && !this.isCurrentEpoch(epoch)) return new BridgeStaleEpochError();
        if (this.connection !== connection) return new BridgeDisconnectedError("the bridge session shut down before its reply arrived");
        return callBlocker(call);
      });
    } catch (error) { this.finish(call, asError(error)); }
  }

  private disconnected(connection: RpcConnection): void {
    if (this.connection !== connection) return;
    this.connection = undefined;
    this.reconnect();
  }

  private writtenFailure(rpcMethod: Method, reason?: string): Error {
    return READ_ONLY_METHODS.has(rpcMethod) ? new BridgeDisconnectedError(reason) : new BridgeUncertainError(rpcMethod, reason);
  }

  private reconnect(): void {
    if (!this.active || this.retryTimer) return;
    const delay = this.retryMs;
    this.retryMs = Math.min(this.options.reconnectMaxMs ?? DEFAULT_RECONNECT_MAX_MS, Math.max(delay, 1) * 2);
    this.retryTimer = setTimeout(() => { this.retryTimer = undefined; this.open(); }, delay);
    this.retryTimer.unref?.();
  }

  private log(message: string): void {
    try { this.options.log?.(`demi-bridge: ${message}`); }
    catch { /* Extension diagnostics must never interrupt Pi's lifecycle. */ }
  }
}

// Default to uncertainty after a write: a new method must not silently be
// treated as safe to retry. The separate wait transport has its own policy.
const READ_ONLY_METHODS = new Set<Method>([
  method.HELLO, method.AGENTS_LIST, method.AGENTS_GET, method.AGENTS_RESOLVE, method.AGENTS_RESULT, method.REQUESTS_LIST,
  method.AGENTS_SEND_READY, method.AGENTS_CLEANUP_PLAN,
  method.BOARDS_THREADS, method.BOARDS_THREAD, method.BOARDS_REPOS, method.BOARDS_REPO_THREADS, method.BOARDS_REPO_THREAD,
  method.ARTIFACTS_LIST, method.DIRECTOR_PRIOR_SESSIONS,
]);
function createBridgeRpcError(error: RpcRecord): BridgeRpcError { return new BridgeRpcError(String(error.message ?? "daemon RPC failed"), typeof error.code === "number" ? error.code : 0); }
export function createBridgeClient(options: BridgeClientOptions): BridgeClient { return new JsonRpcBridgeClient(options); }
function asError(error: unknown): Error { return error instanceof Error ? error : new Error(String(error)); }
function callBlocker({ signal, deadline }: CallOptions): Error | undefined {
  if (signal?.aborted) return abortError(signal);
  if (deadline !== undefined && deadline <= Date.now()) return new BridgeDeadlineError();
}
function abortError(signal: AbortSignal): Error {
  const reason: unknown = signal.reason;
  if (reason instanceof Error) return reason;
  const error = new Error(reason === undefined ? "aborted" : `aborted: ${String(reason)}`);
  error.name = "AbortError";
  return error;
}

/** Decode only the generated notification union; old claim formats are not accepted. */
function decodeNotification(record: RpcRecord): Notification | undefined {
  if (!Object.values(notification).some((name) => name === record.method)) return;
  if (record.method === notification.LAGGED) return { method: notification.LAGGED };
  if (record.method === notification.BRIDGE_PANEL) {
    const params = decodePanelCall(record.params);
    return params && { method: notification.BRIDGE_PANEL, params };
  }
  if (record.method === notification.BRIDGE_MODELSCOPE && isRecord(record.params) && typeof record.params.token === "string") {
    return { method: notification.BRIDGE_MODELSCOPE, params: { token: record.params.token } };
  }
  if (record.method === notification.BRIDGE_CLAIM && isRecord(record.params)) {
    const { kind, token, text } = record.params;
    if ((kind === "deliveries" || kind === "requests" || kind === "handback" || kind === "owner_decision") && typeof token === "string" && typeof text === "string") {
      return { method: notification.BRIDGE_CLAIM, params: { kind, token, text } };
    }
  }
  return undefined;
}
