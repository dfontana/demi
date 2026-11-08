import { createConnection, type Socket } from "node:net";
import {
  PROTOCOL_VERSION, method, notification,
  type CallArgs, type CallParams, type Hello, type IsolatedCallArgs, type IsolatedCallParams, type Method,
  type MethodResult, type Notification,
} from "./protocol.ts";
import { describe, isRecord } from "./util.ts";

const DEFAULT_RECONNECT_INITIAL_MS = 250;
const DEFAULT_RECONNECT_MAX_MS = 10_000;
const RECONNECT_MIN_BASE_MS = 1;

export type NotificationHandler = (notification: Notification) => void | Promise<void>;

export interface BridgeClient {
  /** Start (or restart) the connection. Safe to call more than once. */
  start(): void;
  /** Stop reconnecting and close the current session connection. */
  stop(): void;
  /** Aborted on stop, including gaps between calls. Start creates a fresh
   * signal for a new session; previously captured signals stay aborted. */
  readonly shutdownSignal: AbortSignal;
  /** Call a daemon method after the hello handshake. */
  call<M extends Method>(...args: CallArgs & [method: M, ...params: CallParams<NoInfer<M>>]): Promise<MethodResult<M>>;
  /**
   * Run one call on its own identity-bound connection, closed when the reply
   * arrives. Aborting `signal` rejects at once and closes that connection, so
   * demid drops whatever the call held (a pending wait's coverage and any
   * unwritten claim). Never retried here; a transport failure rejects with
   * `BridgeDisconnectedError` so a caller (the `wait` tool) may retry.
   */
  callIsolated<M extends Method>(...args: IsolatedCallArgs & [method: M, ...params: IsolatedCallParams<NoInfer<M>>]): Promise<MethodResult<M>>;
  /** Listen for daemon notifications; the returned function unsubscribes. */
  onNotification(handler: NotificationHandler): () => void;
}

export interface BridgeClientOptions {
  socketPath: string;
  agentId: string;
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

/** The daemon connection closed (or never opened) before a reply arrived:
 * a transport failure such as a daemon restart, not a refusal. */
export class BridgeDisconnectedError extends Error {
  constructor(message = "Demi daemon connection closed before the reply arrived") {
    super(message);
    this.name = "BridgeDisconnectedError";
  }
}

interface PendingCall {
  id: number;
  method: Method;
  params: object;
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
}

type RpcRecord = Record<string, unknown>;

/** Extract one raw LF-terminated line and the remaining input, if complete. */
function takeLine(input: string): [line: string, rest: string] | undefined {
  const newline = input.indexOf("\n");
  if (newline === -1) return undefined;
  return [input.slice(0, newline), input.slice(newline + 1)];
}

function createBridgeRpcError(error: RpcRecord): BridgeRpcError {
  return new BridgeRpcError(
    String(error.message ?? "daemon RPC failed"),
    typeof error.code === "number" ? error.code : 0,
  );
}

/** A small JSON-RPC/LF client for the daemon's Unix socket. */
class JsonRpcBridgeClient implements BridgeClient {
  private socket: Socket | undefined;
  private active = false;
  private ready = false;
  private connecting = false;
  private helloId: number | undefined;
  private nextId = 0;
  private input = "";
  private retryTimer: ReturnType<typeof setTimeout> | undefined;
  private retryMs: number;
  private readonly waiting: PendingCall[] = [];
  private readonly inFlight = new Map<number, PendingCall>();
  private readonly listeners = new Set<NotificationHandler>();
  private readonly isolated = new Set<() => void>();
  private readonly options: BridgeClientOptions;
  private shutdown = new AbortController();

  constructor(options: BridgeClientOptions) {
    this.options = options;
    this.retryMs = options.reconnectInitialMs ?? DEFAULT_RECONNECT_INITIAL_MS;
  }

  get shutdownSignal(): AbortSignal {
    return this.shutdown.signal;
  }

  start(): void {
    if (this.active) return;
    if (this.shutdown.signal.aborted) this.shutdown = new AbortController();
    this.active = true;
    this.retryMs = this.options.reconnectInitialMs ?? DEFAULT_RECONNECT_INITIAL_MS;
    this.open();
  }

  stop(): void {
    this.active = false;
    this.shutdown.abort(new Error("Demi bridge connection stopped"));
    this.ready = false;
    this.connecting = false;
    this.helloId = undefined;
    this.input = "";
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = undefined;

    const error = new Error("Demi bridge connection stopped");
    for (const call of this.waiting.splice(0)) call.reject(error);
    for (const call of this.inFlight.values()) call.reject(error);
    this.inFlight.clear();

    const socket = this.socket;
    this.socket = undefined;
    socket?.destroy();
    for (const close of [...this.isolated]) close();
  }

  call<M extends Method>(...args: CallArgs & [method: M, ...params: CallParams<NoInfer<M>>]): Promise<MethodResult<M>> {
    const [method, params = {}] = args;
    if (!this.active) this.start();
    return new Promise<MethodResult<M>>((resolve, reject) => {
      const call: PendingCall = {
        id: ++this.nextId,
        method,
        params,
        resolve: (value) => resolve(value as MethodResult<M>),
        reject,
      };
      this.waiting.push(call);
      this.flush();
    });
  }

  callIsolated<M extends Method>(...args: IsolatedCallArgs & [method: M, ...params: IsolatedCallParams<NoInfer<M>>]): Promise<MethodResult<M>> {
    const [rpcMethod, params = {}, callerSignal] = args;
    const signal = callerSignal
      ? AbortSignal.any([this.shutdownSignal, callerSignal])
      : this.shutdownSignal;
    return new Promise<MethodResult<M>>((resolve, reject) => {
      if (signal?.aborted) {
        reject(abortError(signal));
        return;
      }
      let socket: Socket;
      try {
        socket = createConnection({ path: this.options.socketPath });
      } catch (error) {
        reject(error instanceof Error ? error : new Error(String(error)));
        return;
      }
      let settled = false;
      let input = "";
      const finish = (error: Error | undefined, value?: unknown) => {
        if (settled) return;
        settled = true;
        signal?.removeEventListener("abort", onAbort);
        this.isolated.delete(close);
        // Closing the connection is the cancellation: demid releases the
        // call's reservations on disconnect.
        socket.destroy();
        if (error) reject(error);
        else resolve(value as MethodResult<M>);
      };
      const close = () => finish(new Error("Demi bridge connection stopped"));
      const onAbort = () => finish(abortError(signal!));
      this.isolated.add(close);
      signal?.addEventListener("abort", onAbort, { once: true });
      socket.setEncoding("utf8");
      socket.on("connect", () => {
        // A separate CLI-kind hello: it binds the caller identity without
        // registering a second bridge (push target) for this agent.
        const hello: Hello = {
          client: "cli",
          protocolVersion: PROTOCOL_VERSION,
          agentId: this.options.agentId,
        };
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: method.HELLO, params: hello })}\n`);
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: 2, method: rpcMethod, params })}\n`);
      });
      socket.on("data", (chunk: string) => {
        input += chunk;
        let frame: [string, string] | undefined;
        while ((frame = takeLine(input)) !== undefined) {
          const line = frame[0].trim();
          input = frame[1];
          if (!line) continue;
          let record: unknown;
          try {
            record = JSON.parse(line);
          } catch {
            continue;
          }
          if (!isRecord(record) || (record.id !== 1 && record.id !== 2)) continue;
          if (isRecord(record.error)) {
            finish(createBridgeRpcError(record.error));
            return;
          }
          if (record.id === 2) {
            finish(undefined, record.result);
            return;
          }
        }
      });
      socket.on("error", (error) => this.log(`socket error: ${error.message}`));
      socket.on("close", () => finish(new BridgeDisconnectedError()));
    });
  }

  onNotification(handler: NotificationHandler): () => void {
    this.listeners.add(handler);
    return () => this.listeners.delete(handler);
  }

  private open(): void {
    if (!this.active || this.socket || this.connecting) return;
    this.connecting = true;

    let socket: Socket;
    try {
      socket = createConnection({ path: this.options.socketPath });
    } catch (error) {
      this.connecting = false;
      this.log(`connect failed: ${describe(error)}`);
      this.reconnect();
      return;
    }

    this.socket = socket;
    socket.setEncoding("utf8");
    socket.on("connect", () => {
      if (this.socket !== socket || !this.active) return;
      this.connecting = false;
      const id = ++this.nextId;
      this.helloId = id;
      const hello: Hello = {
        client: "bridge",
        protocolVersion: PROTOCOL_VERSION,
        agentId: this.options.agentId,
      };
      if (!this.write(socket, { jsonrpc: "2.0", id, method: method.HELLO, params: hello })) {
        socket.destroy();
      }
    });
    socket.on("data", (chunk: string) => this.receive(socket, chunk));
    socket.on("error", (error) => this.log(`socket error: ${error.message}`));
    socket.on("close", () => this.disconnected(socket));
  }

  private receive(socket: Socket, chunk: string): void {
    if (this.socket !== socket) return;
    this.input += chunk;
    let frame: [string, string] | undefined;
    while ((frame = takeLine(this.input)) !== undefined) {
      let line = frame[0];
      this.input = frame[1];
      if (line.endsWith("\r")) line = line.slice(0, -1);
      if (!line) continue;
      try {
        const value: unknown = JSON.parse(line);
        if (isRecord(value)) this.handleRecord(socket, value);
      } catch (error) {
        this.log(`ignored invalid daemon JSON: ${describe(error)}`);
      }
    }
  }

  private handleRecord(socket: Socket, record: RpcRecord): void {
    if (typeof record.method === "string" && !("id" in record)) {
      const push = decodeNotification(record);
      if (!push) return; // Unknown future methods and malformed envelopes are harmless.
      for (const listener of this.listeners) {
        try {
          const result = listener(push);
          if (result && typeof result.then === "function") {
            void result.catch((error: unknown) => this.log(`notification handler failed: ${describe(error)}`));
          }
        } catch (error) {
          this.log(`notification handler failed: ${describe(error)}`);
        }
      }
      return;
    }

    if (typeof record.id !== "number") return;
    if (record.id === this.helloId) {
      this.helloId = undefined;
      if (isRecord(record.error)) {
        const error = createBridgeRpcError(record.error);
        this.log(`hello refused: ${error.message}`);
        for (const call of this.waiting.splice(0)) call.reject(createBridgeRpcError(record.error));
        socket.destroy();
        return;
      }
      if (!("result" in record)) {
        this.log("hello returned no result");
        socket.destroy();
        return;
      }
      this.ready = true;
      this.retryMs = this.options.reconnectInitialMs ?? DEFAULT_RECONNECT_INITIAL_MS;
      this.flush();
      return;
    }

    const call = this.inFlight.get(record.id);
    if (!call) return;
    this.inFlight.delete(record.id);
    if (isRecord(record.error)) {
      call.reject(createBridgeRpcError(record.error));
    } else {
      call.resolve(record.result);
    }
  }

  private flush(): void {
    const socket = this.socket;
    if (!this.ready || !socket || !this.active) return;
    while (this.waiting.length > 0) {
      const call = this.waiting.shift()!;
      this.inFlight.set(call.id, call);
      if (!this.write(socket, {
        jsonrpc: "2.0",
        id: call.id,
        method: call.method,
        params: call.params,
      })) {
        this.inFlight.delete(call.id);
        call.reject(new Error(`could not write daemon call ${call.method}`));
        socket.destroy();
        return;
      }
    }
  }

  private write(socket: Socket, record: RpcRecord): boolean {
    try {
      socket.write(`${JSON.stringify(record)}\n`, (error) => {
        if (error) {
          this.log(`socket write failed: ${error.message}`);
          socket.destroy();
        }
      });
      return true;
    } catch (error) {
      this.log(`socket write failed: ${describe(error)}`);
      return false;
    }
  }

  private disconnected(socket: Socket): void {
    if (this.socket !== socket) return;
    this.socket = undefined;
    this.ready = false;
    this.connecting = false;
    this.helloId = undefined;
    this.input = "";
    const error = new BridgeDisconnectedError();
    for (const call of this.inFlight.values()) call.reject(error);
    this.inFlight.clear();
    if (this.active) this.reconnect();
  }

  private reconnect(): void {
    if (!this.active || this.retryTimer) return;
    const delay = this.retryMs;
    const max = this.options.reconnectMaxMs ?? DEFAULT_RECONNECT_MAX_MS;
    this.retryMs = Math.min(max, Math.max(delay, RECONNECT_MIN_BASE_MS) * 2);
    this.retryTimer = setTimeout(() => {
      this.retryTimer = undefined;
      this.open();
    }, delay);
    this.retryTimer.unref?.();
  }

  private log(message: string): void {
    try {
      this.options.log?.(`demi-bridge: ${message}`);
    } catch {
      // Extension diagnostics must never interrupt Pi's lifecycle.
    }
  }
}

export function createBridgeClient(options: BridgeClientOptions): BridgeClient {
  return new JsonRpcBridgeClient(options);
}

function abortError(signal: AbortSignal): Error {
  const reason: unknown = signal.reason;
  if (reason instanceof Error) return reason;
  const error = new Error(reason === undefined ? "aborted" : `aborted: ${String(reason)}`);
  error.name = "AbortError";
  return error;
}

/** Decode only known push envelopes. Payload types, like RPC replies, come
 * from the same-user daemon; this is not a full JSON Schema validator. Check
 * claim collections before exposing them to handlers (which iterate them). */
function decodeNotification(record: RpcRecord): Notification | undefined {
  if (!Object.values(notification).some((name) => name === record.method)) return;
  if (record.method === notification.LAGGED) return { method: notification.LAGGED };
  if (!isRecord(record.params)) return;
  if (record.method === notification.DELIVERIES_CLAIM && !Array.isArray(record.params.deliveries)) return;
  if (record.method === notification.REQUESTS_CLAIM && !Array.isArray(record.params.requests)) return;
  return { method: record.method, params: record.params } as Notification;
}

