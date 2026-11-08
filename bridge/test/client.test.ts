import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerDemiBridge } from "../src/index.ts";
import { BridgeRpcError, createBridgeClient } from "../src/client.ts";
import type { Notification } from "../src/protocol.ts";

interface RpcRecord {
  jsonrpc?: string;
  id?: number;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: unknown;
}

function mockPi() {
  const handlers = new Map<string, () => void>();
  let registrations = 0;
  const api = {
    on(event: string, handler: () => void) {
      handlers.set(event, handler);
    },
    registerTool() {
      registrations += 1;
    },
    registerFlag() {
      registrations += 1;
    },
  } as unknown as Pick<ExtensionAPI, "on">;
  return {
    api,
    emit(event: string) {
      handlers.get(event)?.();
    },
    get listeners() {
      return [...handlers.keys()];
    },
    get registrations() {
      return registrations;
    },
  };
}

async function waitFor(predicate: () => boolean, message: string): Promise<void> {
  const deadline = Date.now() + 3000;
  while (!predicate() && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  assert.ok(predicate(), message);
}

function send(socket: Socket, record: RpcRecord): void {
  socket.write(`${JSON.stringify(record)}\n`);
}

async function closeServer(server: Server, sockets: Set<Socket>): Promise<void> {
  for (const socket of sockets) socket.destroy();
  await new Promise<void>((resolve) => server.close(() => resolve()));
}

function captureRejection(promise: Promise<unknown>): Promise<unknown> {
  return promise.then(
    () => { throw new Error("expected RPC call to reject"); },
    (error: unknown) => error,
  );
}

test("extension is inert unless both Demi identity variables are non-empty", () => {
  for (const environment of [
    {},
    { DEMI_AGENT_ID: "agent" },
    { DEMI_SOCKET: "/tmp/demid.sock" },
    { DEMI_AGENT_ID: " ", DEMI_SOCKET: "/tmp/demid.sock" },
    { DEMI_AGENT_ID: "agent", DEMI_SOCKET: " " },
  ]) {
    const pi = mockPi();
    assert.equal(registerDemiBridge(pi.api, environment, () => {}), undefined);
    assert.deepEqual(pi.listeners, []);
    assert.equal(pi.registrations, 0);
  }
});

test("lazy hello, RPC calls, notifications, reconnect, and Pi lifecycle are contained", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-bridge-test-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const hellos: RpcRecord[] = [];
  const methods: string[] = [];
  let connections = 0;
  let dropped = false;
  const server = createServer((socket) => {
    sockets.add(socket);
    connections += 1;
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const line = input.slice(0, newline);
        input = input.slice(newline + 1);
        const request = JSON.parse(line) as RpcRecord;
        if (request.method === "hello") {
          hellos.push(request);
          send(socket, {
            jsonrpc: "2.0",
            id: request.id,
            result: { daemonVersion: "test", protocolVersion: 4, capabilities: [] },
          });
          // Future methods and malformed known envelopes must not reach listeners.
          send(socket, { method: "future.push", params: {} });
          send(socket, { method: "deliveries.claim" });
          send(socket, { method: "deliveries.claim", params: null });
          send(socket, { method: "deliveries.claim", params: { deliveries: "bad" } });
          send(socket, { method: "requests.claim", params: { requests: null } });
          send(socket, {
            jsonrpc: "2.0",
            method: "deliveries.claim",
            params: { deliveries: [] },
          });
        } else if (request.method) {
          methods.push(request.method);
          const response = {
            jsonrpc: "2.0",
            id: request.id,
            result: request.method === "workspaces.diff" ? "diff for hello" : { agents: 0, running: 0, pid: 42, uptimeMs: 2 },
          };
          if (request.method === "workspaces.diff" && !dropped) {
            dropped = true;
            socket.write(`${JSON.stringify(response)}\n`, () => socket.destroy());
          } else {
            send(socket, response);
          }
        }
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });

  const pi = mockPi();
  const logs: string[] = [];
  const client = registerDemiBridge(
    pi.api,
    { DEMI_AGENT_ID: "agent-7", DEMI_SOCKET: socketPath },
    (message) => logs.push(message),
  );
  assert.ok(client);
  assert.equal(connections, 0, "factory registration must not open a socket");
  assert.equal(pi.registrations, 0, "M2-03 does not register tools or flags");

  let notificationResolve!: (notification: Notification) => void;
  const notification = new Promise<Notification>((resolve) => {
    notificationResolve = resolve;
  });
  client.onNotification(notificationResolve);

  try {
    assert.doesNotThrow(() => pi.emit("session_start"));
    await waitFor(() => hellos.length >= 1, "first daemon hello was not received");
    assert.deepEqual(hellos[0], {
      jsonrpc: "2.0",
      id: hellos[0].id,
      method: "hello",
      params: { client: "bridge", protocolVersion: 4, agentId: "agent-7" },
    });
    assert.deepEqual(await notification, {
      method: "deliveries.claim",
      params: { deliveries: [] },
    });

    assert.equal(await client.call("workspaces.diff", { id: "hello" }), "diff for hello");
    await waitFor(() => hellos.length >= 2, "bridge did not reconnect after socket close");
    assert.deepEqual(await client.call("daemon.status"), { agents: 0, running: 0, pid: 42, uptimeMs: 2 });
    assert.deepEqual(methods, ["workspaces.diff", "daemon.status"]);
    assert.deepEqual(hellos[1].params, hellos[0].params);
    assert.deepEqual(logs, [], "successful connections should not emit diagnostics");
    assert.doesNotThrow(() => pi.emit("session_shutdown"));
  } finally {
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("ordinary connection frames partial and coalesced lines without changing its parsing policy", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-bridge-lines-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const requests: RpcRecord[] = [];
  let peer: Socket | undefined;
  const server = createServer((socket) => {
    peer = socket;
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        requests.push(JSON.parse(input.slice(0, newline)) as RpcRecord);
        input = input.slice(newline + 1);
      }
    });
  });
  await new Promise<void>((resolve) => server.listen(socketPath, resolve));
  const logs: string[] = [];
  const pushes: Notification[] = [];
  const client = createBridgeClient({ socketPath, agentId: "lines", log: (line) => logs.push(line) });
  client.onNotification((push) => { pushes.push(push); });
  try {
    let settled = false;
    const call = client.call("agents.list").then((value) => { settled = true; return value; });
    await waitFor(() => requests.length === 1, "hello not received");
    peer!.write(`\n\r\n \t\r\n{bad}\n {"id":${requests[0]!.id}`);
    await waitFor(() => logs.length === 2, "invalid lines were not logged");
    assert.equal(requests.length, 1, "partial hello must not flush the call");
    assert.equal(settled, false);
    peer!.write(',"result":{}} \r\n{"method":"deliveries.claim","params":{"deliveries":[]}}\n');
    await waitFor(() => requests.length === 2 && pushes.length === 1, "hello or notification not processed");
    peer!.write(`{"method":"deliveries.claim","params":{"deliveries":[]}}\r\n{"id":${requests[1]!.id},"result":[`);
    await waitFor(() => pushes.length === 2, "coalesced notification not processed");
    assert.equal(settled, false, "partial reply must not settle the call");
    peer!.write(']}\r\n');
    assert.deepEqual(await call, []);
    assert.equal(logs.length, 2, "empty CRLF is ignored, whitespace and malformed JSON are logged");
    assert.ok(logs.every((line) => line.includes("ignored invalid daemon JSON")));
  } finally {
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("isolated connection frames partial and coalesced lines and silently ignores malformed input", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-isolated-lines-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const requests: RpcRecord[] = [];
  let peer: Socket | undefined;
  const server = createServer((socket) => {
    peer = socket;
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        requests.push(JSON.parse(input.slice(0, newline)) as RpcRecord);
        input = input.slice(newline + 1);
      }
    });
  });
  await new Promise<void>((resolve) => server.listen(socketPath, resolve));
  const logs: string[] = [];
  const client = createBridgeClient({ socketPath, agentId: "isolated-lines", log: (line) => logs.push(line) });
  try {
    let settled = false;
    const call = client.callIsolated("agents.list").then((value) => { settled = true; return value; });
    await waitFor(() => requests.length === 2, "isolated requests not received");
    assert.deepEqual(requests.map((request) => request.id), [1, 2]);
    peer!.write('\n\r\n \t\r\n{bad}\n{"id":99,"result":false}\n\u00a0{"id":1,"result":{}}\u00a0\r\n\u00a0{"id":2,"result":[');
    await new Promise((resolve) => setTimeout(resolve, 30));
    assert.equal(settled, false, "partial reply must not settle the isolated call");
    peer!.write(']}\u00a0\r\n{"id":2,"error":{"code":1,"message":"too late"}}\n');
    assert.deepEqual(await call, []);
    assert.deepEqual(logs, [], "isolated malformed and whitespace-only records are silent");
  } finally {
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("hello refusals reject waiting calls and disconnected in-flight calls are never replayed", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-bridge-refusal-test-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const methods: string[] = [];
  let hellos = 0;
  const refusalMessage = "protocol 4 != daemon 3; run `demi daemon restart`";
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const line = input.slice(0, newline);
        input = input.slice(newline + 1);
        const request = JSON.parse(line) as RpcRecord;
        if (request.method === "hello") {
          hellos += 1;
          if (hellos === 1) {
            send(socket, {
              jsonrpc: "2.0",
              id: request.id,
              error: { code: -32001, message: refusalMessage },
            });
          } else {
            send(socket, {
              jsonrpc: "2.0",
              id: request.id,
              result: { daemonVersion: "test", protocolVersion: 4, capabilities: [] },
            });
          }
        } else if (request.method) {
          methods.push(request.method);
          // Simulate a request that reached the daemon but whose reply was lost.
          socket.destroy();
        }
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });

  const pi = mockPi();
  const client = registerDemiBridge(
    pi.api,
    { DEMI_AGENT_ID: "agent-refused", DEMI_SOCKET: socketPath },
    () => {},
  );
  assert.ok(client);
  try {
    pi.emit("session_start");
    const refusedCalls = [client.call("agents.list"), client.call("agents.list")];
    const refusalErrors = await Promise.all(refusedCalls.map(captureRejection));
    for (const error of refusalErrors) {
      assert.ok(error instanceof BridgeRpcError);
      assert.equal(error.code, -32001);
      assert.equal(error.message, refusalMessage);
    }
    assert.notStrictEqual(refusalErrors[0], refusalErrors[1], "each refused call gets its own error");

    await waitFor(() => hellos >= 2, "bridge did not reconnect after a refused hello");
    const interruptedCall = client.call("agents.list");
    await assert.rejects(interruptedCall, /connection closed before the reply arrived/);
    await waitFor(() => hellos >= 3, "bridge did not reconnect after an in-flight disconnect");
    await new Promise((resolve) => setTimeout(resolve, 30));
    assert.deepEqual(methods, ["agents.list"], "an in-flight request must never be replayed");
  } finally {
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("RPC reply errors preserve details and create fresh errors for ordinary and isolated calls", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-bridge-rpc-error-test-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const methods: string[] = [];
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const request = JSON.parse(input.slice(0, newline)) as RpcRecord;
        input = input.slice(newline + 1);
        if (request.method === "hello") {
          send(socket, {
            jsonrpc: "2.0",
            id: request.id,
            result: { daemonVersion: "test", protocolVersion: 4, capabilities: [] },
          });
        } else if (request.method) {
          methods.push(request.method);
          const error = request.method === "daemon.status"
            ? { code: -32077, message: "ordinary refusal" }
            : { code: "invalid", message: null };
          send(socket, { jsonrpc: "2.0", id: request.id, error });
        }
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });

  const client = createBridgeClient({ socketPath, agentId: "rpc-errors" });
  try {
    client.start();
    const errors = await Promise.all([
      captureRejection(client.call("agents.list")),
      captureRejection(client.call("daemon.status")),
      captureRejection(client.callIsolated("agents.list")),
    ]);
    assert.deepEqual(methods.sort(), ["agents.list", "agents.list", "daemon.status"].sort());
    const [fallbackError, ordinaryError, isolatedError] = errors;
    assert.ok(fallbackError instanceof BridgeRpcError);
    assert.ok(ordinaryError instanceof BridgeRpcError);
    assert.ok(isolatedError instanceof BridgeRpcError);
    assert.equal(fallbackError.name, "BridgeRpcError");
    assert.equal(ordinaryError.name, "BridgeRpcError");
    assert.equal(isolatedError.name, "BridgeRpcError");
    assert.equal(fallbackError.message, "daemon RPC failed");
    assert.equal(fallbackError.code, 0);
    assert.equal(ordinaryError.message, "ordinary refusal");
    assert.equal(ordinaryError.code, -32077);
    assert.equal(isolatedError.message, "daemon RPC failed");
    assert.equal(isolatedError.code, 0);
    assert.notStrictEqual(fallbackError, ordinaryError);
    assert.notStrictEqual(fallbackError, isolatedError);
    assert.notStrictEqual(ordinaryError, isolatedError);
  } finally {
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

for (const { name, options, delays } of [
  { name: "defaults", options: {}, delays: [250, 500, 1000, 2000, 4000, 8000, 10000, 10000] },
  { name: "zero initial override", options: { reconnectInitialMs: 0, reconnectMaxMs: 5 }, delays: [0, 2, 4, 5, 5] },
  { name: "zero cap override", options: { reconnectInitialMs: 3, reconnectMaxMs: 0 }, delays: [3, 0, 0] },
]) {
  test(`reconnect ${name}: doubles, caps and resets on hello and start`, async (context) => {
    const directory = await mkdtemp(join(tmpdir(), "demi-reconnect-timing-"));
    const socketPath = join(directory, "d.sock");
    const sockets = new Set<Socket>();
    let latest: Socket | undefined;
    let accept = false;
    const server = createServer((socket) => {
      latest = socket;
      sockets.add(socket);
      socket.setEncoding("utf8");
      let input = "";
      socket.on("data", (chunk: string) => {
        input += chunk;
        let newline: number;
        while ((newline = input.indexOf("\n")) !== -1) {
          const request = JSON.parse(input.slice(0, newline)) as RpcRecord;
          input = input.slice(newline + 1);
          if (request.method === "hello" && !accept) {
            send(socket, { id: request.id, error: { code: 1, message: "retry hello" } });
          } else {
            send(socket, { id: request.id, result: request.method === "hello" ? {} : [] });
          }
        }
      });
    });
    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    context.mock.timers.enable({ apis: ["setTimeout"] });
    const timer = context.mock.method(globalThis, "setTimeout");
    // Socket events remain real; only advance retry timers explicitly.
    const scheduled = async (count: number) => {
      const deadline = Date.now() + 3000;
      while (timer.mock.callCount() < count && Date.now() < deadline) {
        await new Promise<void>((resolve) => setImmediate(resolve));
      }
      assert.equal(timer.mock.callCount(), count);
      return timer.mock.calls[count - 1]!.arguments[1];
    };
    const client = createBridgeClient({ socketPath, agentId: "timing", ...options });
    try {
      client.start();
      for (const [index, delay] of delays.entries()) {
        assert.equal(await scheduled(index + 1), delay);
        if (index < delays.length - 1) context.mock.timers.tick(delay);
      }
      accept = true;
      const ready = client.call("agents.list");
      context.mock.timers.tick(delays.at(-1)!);
      assert.deepEqual(await ready, []);
      accept = false;
      latest!.destroy();
      assert.equal(await scheduled(delays.length + 1), delays[0], "hello resets backoff");
      context.mock.timers.tick(delays[0]!);
      await scheduled(delays.length + 2); // Accumulate backoff before stop/start.
      client.stop();
      client.start();
      assert.equal(await scheduled(delays.length + 3), delays[0], "start resets backoff");
      client.stop();
      context.mock.timers.tick(20_000);
      await new Promise<void>((resolve) => setImmediate(resolve));
      assert.equal(timer.mock.callCount(), delays.length + 3, "stop clears the pending retry");
    } finally {
      client.stop();
      await closeServer(server, sockets);
      await rm(directory, { recursive: true, force: true });
    }
  });
}

test("socket startup failures are logged, not thrown through Pi", async () => {
  const pi = mockPi();
  const logs: string[] = [];
  const client = registerDemiBridge(
    pi.api,
    { DEMI_AGENT_ID: "agent", DEMI_SOCKET: join(tmpdir(), `missing-demid-${process.pid}.sock`) },
    (message) => logs.push(message),
  );
  assert.ok(client);
  try {
    assert.doesNotThrow(() => pi.emit("session_start"));
    await waitFor(() => logs.some((line) => line.includes("socket error")), "socket error was not logged");
    assert.doesNotThrow(() => pi.emit("session_shutdown"));
  } finally {
    client.stop();
  }
});
