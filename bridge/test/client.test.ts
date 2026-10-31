import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerDemiBridge } from "../src/index.ts";
import { BridgeRpcError, type BridgeNotification } from "../src/client.ts";

interface RpcRecord {
  jsonrpc?: string;
  id?: number;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: { code: number; message: string };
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
          send(socket, {
            jsonrpc: "2.0",
            method: "deliveries.claim",
            params: { deliveries: [{ id: "d1" }] },
          });
        } else if (request.method) {
          methods.push(request.method);
          const response = {
            jsonrpc: "2.0",
            id: request.id,
            result: { echoed: request.params },
          };
          if (request.method === "test.echo" && !dropped) {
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

  let notificationResolve!: (notification: BridgeNotification) => void;
  const notification = new Promise<BridgeNotification>((resolve) => {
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
      params: { deliveries: [{ id: "d1" }] },
    });

    assert.deepEqual(await client.call("test.echo", { value: "hello" }), {
      echoed: { value: "hello" },
    });
    await waitFor(() => hellos.length >= 2, "bridge did not reconnect after socket close");
    assert.deepEqual(await client.call("test.afterRestart", { value: 2 }), {
      echoed: { value: 2 },
    });
    assert.deepEqual(methods, ["test.echo", "test.afterRestart"]);
    assert.deepEqual(hellos[1].params, hellos[0].params);
    assert.deepEqual(logs, [], "successful connections should not emit diagnostics");
    assert.doesNotThrow(() => pi.emit("session_shutdown"));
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
    const refusedCall = client.call("agents.list");
    await assert.rejects(refusedCall, (error: unknown) => {
      assert.ok(error instanceof BridgeRpcError);
      assert.equal(error.code, -32001);
      assert.equal(error.message, refusalMessage);
      return true;
    });

    await waitFor(() => hellos >= 2, "bridge did not reconnect after a refused hello");
    const interruptedCall = client.call("test.noReplay");
    await assert.rejects(interruptedCall, /connection closed before the reply arrived/);
    await waitFor(() => hellos >= 3, "bridge did not reconnect after an in-flight disconnect");
    await new Promise((resolve) => setTimeout(resolve, 30));
    assert.deepEqual(methods, ["test.noReplay"], "an in-flight request must never be replayed");
  } finally {
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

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
