import { createConnection, type Socket } from "node:net";
import { PROTOCOL_VERSION, type Hello } from "./protocol.ts";

export interface BridgeNotification {
  method: string;
  params?: unknown;
}

export type NotificationHandler = (notification: BridgeNotification) => void | Promise<void>;

export interface BridgeClient {
  /** Start (or restart) the connection. Safe to call more than once. */
  start(): void;
  /** Stop reconnecting and close the current session connection. */
  stop(): void;
  /** Call a daemon method after the hello handshake. */
  call<T = unknown>(method: string, params?: Record<string, unknown>): Promise<T>;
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

interface PendingCall {
  id: number;
  method: string;
  params: Record<string, unknown>;
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
}

type RpcRecord = Record<string, unknown>;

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
  private readonly options: BridgeClientOptions;

  constructor(options: BridgeClientOptions) {
    this.options = options;
    this.retryMs = options.reconnectInitialMs ?? 250;
  }

  start(): void {
    if (this.active) return;
    this.active = true;
    this.retryMs = this.options.reconnectInitialMs ?? 250;
    this.open();
  }

  stop(): void {
    this.active = false;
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
  }

  call<T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    if (!this.active) this.start();
    return new Promise<T>((resolve, reject) => {
      const call: PendingCall = {
        id: ++this.nextId,
        method,
        params,
        resolve: (value) => resolve(value as T),
        reject,
      };
      this.waiting.push(call);
      this.flush();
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
      if (!this.write(socket, { jsonrpc: "2.0", id, method: "hello", params: hello })) {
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
    let newline: number;
    while ((newline = this.input.indexOf("\n")) !== -1) {
      let line = this.input.slice(0, newline);
      this.input = this.input.slice(newline + 1);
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
      const notification: BridgeNotification = {
        method: record.method,
        ...(Object.hasOwn(record, "params") ? { params: record.params } : {}),
      };
      for (const listener of this.listeners) {
        try {
          const result = listener(notification);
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
        const error = new BridgeRpcError(
          String(record.error.message ?? "daemon RPC failed"),
          typeof record.error.code === "number" ? record.error.code : 0,
        );
        this.log(`hello refused: ${error.message}`);
        for (const call of this.waiting.splice(0)) call.reject(error);
        socket.destroy();
        return;
      }
      if (!("result" in record)) {
        this.log("hello returned no result");
        socket.destroy();
        return;
      }
      this.ready = true;
      this.retryMs = this.options.reconnectInitialMs ?? 250;
      this.flush();
      return;
    }

    const call = this.inFlight.get(record.id);
    if (!call) return;
    this.inFlight.delete(record.id);
    if (isRecord(record.error)) {
      call.reject(new BridgeRpcError(
        String(record.error.message ?? "daemon RPC failed"),
        typeof record.error.code === "number" ? record.error.code : 0,
      ));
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
    const error = new Error("Demi daemon connection closed before the reply arrived");
    for (const call of this.inFlight.values()) call.reject(error);
    this.inFlight.clear();
    if (this.active) this.reconnect();
  }

  private reconnect(): void {
    if (!this.active || this.retryTimer) return;
    const delay = this.retryMs;
    const max = this.options.reconnectMaxMs ?? 10_000;
    this.retryMs = Math.min(max, Math.max(delay, 1) * 2);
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

function isRecord(value: unknown): value is RpcRecord {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
