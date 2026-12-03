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
type Reply = (record: RpcRecord) => void;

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

/** The connection failed before a request was written; it is safe to retry. */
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

interface PendingCall {
  method: Method;
  params: object;
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  written: boolean;
  id?: number; connection?: RpcConnection;
  signal?: AbortSignal;
  deadline?: number;
  onAbort?: () => void;
  deadlineTimer?: ReturnType<typeof setTimeout>;
}

interface RpcConnectionOptions {
  socketPath: string;
  hello: Hello;
  source: "daemon" | "wait";
  log: (message: string) => void;
  connected?: () => void;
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
  private ready = false;

  constructor(options: RpcConnectionOptions) {
    this.options = options;
    this.socket = createConnection({ path: options.socketPath });
    this.socket.setEncoding("utf8");
    this.socket.on("connect", () => {
      options.connected?.();
      if (this.request(method.HELLO, options.hello, (reply) => this.handshake(reply)) === undefined) this.socket.destroy();
    });
    this.socket.on("data", (chunk: string) => this.receive(chunk));
    this.socket.on("error", (error) => options.log(`${options.source} socket error: ${error.message}`));
    this.socket.on("close", () => {
      this.ready = false;
      this.replies.clear();
      options.closed();
    });
  }

  request<M extends Method>(rpcMethod: M, params: MethodParams<M>, reply: Reply, written?: () => void,
    failed?: (error: Error) => void, beforeWrite?: () => Error | undefined): number | undefined {
    const id = ++this.nextId;
    let line: string;
    try { line = encodeCall(id, rpcMethod, params); }
    catch (error) {
      failed?.(asError(error));
      return undefined;
    }
    const blocked = beforeWrite?.();
    if (blocked) { failed?.(blocked); return undefined; }
    this.replies.set(id, reply);
    try {
      this.socket.write(line, (error) => {
        if (error) {
          this.options.log(`socket write failed: ${error.message}`);
          this.socket.destroy();
        }
      });
      written?.();
      return id;
    } catch (error) {
      this.replies.delete(id);
      this.options.log(`socket write failed: ${describe(error)}`);
      return undefined;
    }
  }

  forget(id: number): void { this.replies.delete(id); }
  close(): void { this.socket.destroy(); }

  private handshake(reply: RpcRecord): void {
    if (isRecord(reply.error)) {
      const error = createBridgeRpcError(reply.error);
      this.options.refused(error);
      this.socket.destroy();
    } else if (!("result" in reply)) {
      this.options.log("hello returned no result");
      this.socket.destroy();
    } else {
      this.ready = true;
      this.options.ready();
    }
  }

  private receive(chunk: string): void {
    for (const frame of this.codec.push(chunk)) {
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
          reply(record);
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
  private ready = false;
  private nextEpoch = 0;
  private socketEpoch = 0;
  private retryTimer: ReturnType<typeof setTimeout> | undefined;
  private retryMs: number;
  private readonly waiting: PendingCall[] = [];
  private readonly inFlight = new Set<PendingCall>();
  private readonly listeners = new Set<NotificationHandler>();
  private readonly waitSockets = new Set<(reason?: Error) => void>();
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
    this.ready = false;
    this.socketEpoch = 0;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = undefined;
    for (const call of [...this.waiting]) this.finish(call, new BridgeDisconnectedError("Demi bridge connection stopped before the request was written"));
    for (const call of [...this.inFlight]) this.finish(call, this.failure(call, "the bridge session shut down before its reply arrived"));
    const connection = this.connection;
    this.connection = undefined;
    connection?.close();
    for (const close of [...this.waitSockets]) close(new Error("Demi bridge connection stopped"));
  }

  call<M extends Method>(rpcMethod: M, ...[params = {}]: CallParams<M>): Promise<MethodResult<M>> { return this.enqueue(rpcMethod, params as MethodParams<M>); }
  callWith<M extends Method>(rpcMethod: M, params: MethodParams<M>, options: CallOptions = {}): Promise<MethodResult<M>> { return this.enqueue(rpcMethod, params, options); }
  callInEpoch<M extends Method>(epoch: number, rpcMethod: M, ...[params = {}]: CallParams<M>): Promise<MethodResult<M>> {
    return this.isCurrentEpoch(epoch) ? this.enqueue(rpcMethod, params as MethodParams<M>, {}, epoch) : Promise.reject(new BridgeStaleEpochError());
  }
  isCurrentEpoch(epoch: number): boolean { return this.active && this.ready && this.connection !== undefined && this.socketEpoch === epoch; }

  wait(params: WaitParams, signal?: AbortSignal, deadline?: number): Promise<WaitResult> {
    if (!this.active) return Promise.reject(new Error("Demi bridge connection stopped"));
    if (signal?.aborted) return Promise.reject(abortError(signal));
    if (deadline !== undefined && deadline <= Date.now()) return Promise.reject(new BridgeDeadlineError("wait transport deadline elapsed before connecting"));

    return new Promise<WaitResult>((resolve, reject) => {
      let connection: RpcConnection | undefined;
      let requestWritten = false;
      let settled = false;
      let deadlineTimer: ReturnType<typeof setTimeout> | undefined;
      const finish = (error?: Error, value?: WaitResult) => {
        if (settled) return;
        settled = true;
        signal?.removeEventListener("abort", onAbort);
        if (deadlineTimer) clearTimeout(deadlineTimer);
        this.waitSockets.delete(close);
        connection?.close();
        if (error) reject(error); else resolve(value!);
      };
      const close = (reason?: Error) => finish(reason ?? new Error("Demi bridge connection stopped"));
      const onAbort = () => finish(abortError(signal!));
      const onDeadline = () => finish(requestWritten ? new BridgeUncertainError(method.AGENTS_WAIT, "the wait response deadline elapsed")
        : new BridgeDeadlineError("wait transport deadline elapsed before agents.wait was written"));
      const response = (record: RpcRecord) => isRecord(record.error) ? finish(createBridgeRpcError(record.error))
        : "result" in record ? finish(undefined, record.result as WaitResult)
        : finish(requestWritten ? new BridgeUncertainError(method.AGENTS_WAIT, "the wait reply returned no result") : new BridgeDisconnectedError("agents.wait returned no result"));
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
            if (signal?.aborted) return finish(abortError(signal));
            if (deadline !== undefined && deadline <= Date.now()) return finish(new BridgeDeadlineError("wait transport deadline elapsed before agents.wait was written"));
            const id = connection!.request(method.AGENTS_WAIT, params, response, () => { requestWritten = true; }, finish,
              () => signal?.aborted ? abortError(signal) : deadline !== undefined && deadline <= Date.now()
                ? new BridgeDeadlineError("wait transport deadline elapsed before agents.wait was written") : undefined);
            if (id === undefined && !settled) finish(new BridgeDisconnectedError("could not write agents.wait"));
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
      if (!this.active) return reject(new Error("Demi bridge connection stopped"));
      if (options.signal?.aborted) return reject(abortError(options.signal));
      if (options.deadline !== undefined && options.deadline <= Date.now()) return reject(new BridgeDeadlineError());
      if (epoch !== undefined && !this.isCurrentEpoch(epoch)) return reject(new BridgeStaleEpochError());

      const call: PendingCall = { method: rpcMethod, params: params as object, resolve: (value) => resolve(value as MethodResult<M>), reject,
        written: false, signal: options.signal, deadline: options.deadline };
      if (options.signal) {
        call.onAbort = () => this.cancel(call, abortError(options.signal!));
        options.signal.addEventListener("abort", call.onAbort, { once: true });
      }
      if (options.deadline !== undefined) call.deadlineTimer = setTimeout(() => this.cancel(call, new BridgeDeadlineError()), Math.max(0, options.deadline - Date.now()));

      if (epoch !== undefined) {
        if (!this.connection || !this.isCurrentEpoch(epoch)) this.finish(call, new BridgeStaleEpochError());
        else this.writeCall(this.connection, call);
      } else {
        this.waiting.push(call);
        this.flush();
      }
    });
  }

  private cancel(call: PendingCall, reason: Error): void {
    if (this.waiting.includes(call)) this.finish(call, reason);
    else if (this.inFlight.has(call)) this.finish(call, this.failure(call, reason.message));
  }

  private finish(call: PendingCall, error?: Error, value?: unknown): void {
    const index = this.waiting.indexOf(call);
    if (index !== -1) this.waiting.splice(index, 1);
    this.inFlight.delete(call);
    if (call.id !== undefined) call.connection?.forget(call.id);
    call.id = undefined;
    call.connection = undefined;
    if (call.deadlineTimer) clearTimeout(call.deadlineTimer);
    if (call.signal && call.onAbort) call.signal.removeEventListener("abort", call.onAbort);
    if (error) call.reject(error); else call.resolve(value);
  }

  private open(): void {
    if (!this.active || this.connection) return;
    try {
      let connection!: RpcConnection;
      const panelLaunch = this.options.panelLaunch?.();
      connection = new RpcConnection({
        socketPath: this.options.socketPath,
        hello: { client: "bridge", protocolVersion: PROTOCOL_VERSION, agentId: this.options.agentId,
          panelLaunch: validPanelLaunch(panelLaunch) ? panelLaunch : undefined },
        source: "daemon",
        log: (message) => this.log(message),
        connected: () => { if (this.connection === connection) this.socketEpoch = ++this.nextEpoch; },
        ready: () => {
          if (this.connection !== connection || !this.active) return;
          this.ready = true;
          this.retryMs = this.initialRetryMs;
          this.flush();
        },
        refused: (error) => {
          if (this.connection !== connection) return;
          this.log(`hello refused: ${error.message}`);
          for (const call of [...this.waiting]) this.finish(call, error);
        },
        notification: (record) => this.notify(connection, record),
        closed: () => this.disconnected(connection),
      });
      this.connection = connection;
    } catch (error) {
      this.log(`connect failed: ${describe(error)}`);
      this.reconnect();
    }
  }

  private notify(connection: RpcConnection, record: RpcRecord): void {
    if (this.connection !== connection || !this.ready) return;
    const push = decodeNotification(record);
    if (!push) return;
    for (const listener of [...this.listeners]) {
      try {
        const result = listener(push, this.socketEpoch);
        if (result && typeof result.then === "function") void result.catch((error: unknown) => this.log(`notification handler failed: ${describe(error)}`));
      } catch (error) { this.log(`notification handler failed: ${describe(error)}`); }
    }
  }

  private flush(): void {
    const connection = this.connection;
    if (!this.ready || !connection || !this.active) return;
    while (this.waiting.length) {
      const call = this.waiting.shift()!;
      if (call.signal?.aborted) this.finish(call, abortError(call.signal));
      else if (call.deadline !== undefined && call.deadline <= Date.now()) this.finish(call, new BridgeDeadlineError());
      else this.writeCall(connection, call);
      if (this.connection !== connection || !this.ready) return;
    }
  }

  private writeCall(connection: RpcConnection, call: PendingCall): void {
    this.inFlight.add(call);
    const id = connection.request(call.method, call.params as MethodParams<typeof call.method>,
      (record) => isRecord(record.error) ? this.finish(call, createBridgeRpcError(record.error))
        : "result" in record ? this.finish(call, undefined, record.result) : this.finish(call, this.failure(call, `Demi call ${call.method} returned no result`)),
      () => { call.written = true; },
      (error) => this.finish(call, error),
      () => call.signal?.aborted ? abortError(call.signal)
        : call.deadline !== undefined && call.deadline <= Date.now() ? new BridgeDeadlineError() : undefined,
    );
    if (id !== undefined) { call.id = id; call.connection = connection; }
    if (id === undefined && this.inFlight.has(call)) {
      this.finish(call, new BridgeDisconnectedError(`could not write daemon call ${call.method}`));
      connection.close();
    }
  }

  private disconnected(connection: RpcConnection): void {
    if (this.connection !== connection) return;
    this.connection = undefined;
    this.ready = false;
    this.socketEpoch = 0;
    for (const call of [...this.inFlight]) this.finish(call, this.failure(call));
    if (this.active) this.reconnect();
  }

  private failure(call: PendingCall, reason?: string): Error {
    return call.written && isMutation(call.method)
      ? new BridgeUncertainError(call.method, reason ?? "the connection closed before its reply arrived")
      : new BridgeDisconnectedError(reason);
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

const MUTATING_METHODS = new Set<string>(["agents.spawn", "agents.send", "agents.wait", "agents.stop", "agents.remove", "requests.respond", "bridge.ack", "boards.post", "artifacts.publish"]);
function isMutation(rpcMethod: Method): boolean { return MUTATING_METHODS.has(rpcMethod); }
function createBridgeRpcError(error: RpcRecord): BridgeRpcError { return new BridgeRpcError(String(error.message ?? "daemon RPC failed"), typeof error.code === "number" ? error.code : 0); }
export function createBridgeClient(options: BridgeClientOptions): BridgeClient { return new JsonRpcBridgeClient(options); }
function asError(error: unknown): Error { return error instanceof Error ? error : new Error(String(error)); }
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
    if ((kind === "deliveries" || kind === "requests") && typeof token === "string" && typeof text === "string") {
      return { method: notification.BRIDGE_CLAIM, params: { kind, token, text } };
    }
  }
  return undefined;
}
