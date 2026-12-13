import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer, type Server, type Socket } from "node:net";
import { join } from "node:path";
import { test } from "node:test";
import { BridgeDeadlineError, BridgeDisconnectedError, BridgeRpcError, BridgeStaleEpochError, BridgeUncertainError, createBridgeClient } from "../src/client.ts";
import { PROTOCOL_VERSION } from "../src/protocol.ts";
import { waitForResults } from "../src/wait.ts";

interface Request { id: number; method: string; params?: Record<string, unknown> }
type PeerHandler = (peer: Peer, socket: Socket, request: Request) => void;
/** A deterministic LF peer shared by the transport behavior cases. */
class Peer {
  readonly sockets = new Set<Socket>();
  readonly requests: { socket: Socket; request: Request }[] = [];
  readonly server: Server;

  readonly socketPath: string;
  private readonly handle: PeerHandler;
  constructor(socketPath: string, handle: PeerHandler) {
    this.socketPath = socketPath;
    this.handle = handle;
    this.server = createServer((socket) => {
      this.sockets.add(socket);
      socket.on("error", () => {});
      socket.setEncoding("utf8");
      let input = "";
      socket.on("data", (chunk: string) => {
        input += chunk;
        for (;;) {
          const end = input.indexOf("\n");
          if (end < 0) break;
          const request = JSON.parse(input.slice(0, end)) as Request;
          input = input.slice(end + 1);
          this.requests.push({ socket, request });
          this.handle(this, socket, request);
        }
      });
    });
  }

  listen(): Promise<void> { return new Promise((resolve, reject) => { this.server.once("error", reject); this.server.listen(this.socketPath, resolve); }); }
  reply(socket: Socket, request: Request, result: unknown): void { socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: request.id, result })}\n`); }
  refuse(socket: Socket, request: Request, code: number, message: string): void { socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: request.id, error: { code, message } })}\n`); }
  push(socket: Socket, method: string, params?: unknown): void { socket.write(`${JSON.stringify({ jsonrpc: "2.0", method, ...(params === undefined ? {} : { params }) })}\n`); }
  destroy(socket: Socket): void { socket.destroy(); }
  async close(): Promise<void> {
    for (const socket of this.sockets) socket.destroy();
    await new Promise<void>((resolve) => this.server.close(() => resolve()));
  }
}

async function withPeer(handler: PeerHandler, run: (peer: Peer) => Promise<void>): Promise<void> {
  // Test the Unix socket in a short private runtime directory, like demid.
  const directory = await mkdtemp("/tmp/demi-bridge-peer-");
  const peer = new Peer(join(directory, "demid.sock"), handler);
  try {
    await peer.listen();
    try { await run(peer); }
    finally { await peer.close(); }
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}

async function until(predicate: () => boolean, message: string): Promise<void> {
  const deadline = Date.now() + 3000;
  while (!predicate() && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 5));
  assert.ok(predicate(), message);
}

test("hello, malformed frames, notifications and RPC errors use the shared socket", async () => {
  const logs: string[] = [];
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") {
      peer.reply(socket, request, { daemonVersion: "test", protocolVersion: PROTOCOL_VERSION });
      peer.push(socket, "future.push", {});
      peer.push(socket, "bridge.claim", { kind: "unknown", token: "x", text: "x" });
      peer.push(socket, "bridge.claim", { kind: "requests", token: "r1", text: "rendered" });
    } else if (request.method === "agents.list") peer.reply(socket, request, []);
    else if (request.method === "boards.post") socket.write("{bad json}\n");
    else peer.refuse(socket, request, -7, "ordinary refusal");
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a", log: (line) => logs.push(line) });
    let pushed!: (value: unknown) => void;
    const notification = new Promise<unknown>((resolve) => { pushed = resolve; });
    client.onNotification((value) => pushed(value));
    client.start();
    try {
      assert.deepEqual(await client.call("agents.list"), []);
      assert.deepEqual(await notification, { method: "bridge.claim", params: { kind: "requests", token: "r1", text: "rendered" } });
      await assert.rejects(client.call("agents.get", { id: "a" }), (error: unknown) => {
        assert.ok(error instanceof BridgeRpcError);
        assert.equal(error.code, -7);
        assert.equal(error.message, "ordinary refusal");
        return true;
      });
      const deadline = Date.now() + 50;
      const slow = { id: "a", text: "slow" };
      Object.defineProperty(slow, "toJSON", { value: () => { while (Date.now() <= deadline) {} return { id: "a", text: "slow" }; } });
      await assert.rejects(client.callWith("agents.send", slow, { deadline }), BridgeDeadlineError);
      await assert.rejects(client.call("boards.post", {
        parentId: "a", clientKey: "malformed", draft: { kind: "reply", threadId: "t", body: "note" },
      }), BridgeUncertainError);
      assert.ok(logs.some((line) => line.includes("closing connection after invalid daemon JSON")));
      assert.deepEqual(peer.requests.map(({ request }) => request.method), ["hello", "agents.list", "agents.get", "boards.post"]);
    } finally { client.stop(); }
  });
});

test("long-lived bridge opts into typed handback and owner-decision claims", async () => {
  const seen: unknown[] = [];
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") {
      assert.equal(request.params?.bridgeCoordination, true);
      peer.reply(socket, request, { daemonVersion: "test", protocolVersion: PROTOCOL_VERSION });
      peer.push(socket, "bridge.claim", { kind: "handback", token: "r", text: "return note" });
      peer.push(socket, "bridge.claim", { kind: "owner_decision", token: "d", text: "settled decision" });
    } else {
      peer.reply(socket, request, {});
    }
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a" });
    client.onNotification((push) => { seen.push(push); });
    client.start();
    try {
      await until(() => seen.length === 2, "both typed claims decoded");
      assert.deepEqual(seen, [
        { method: "bridge.claim", params: { kind: "handback", token: "r", text: "return note" } },
        { method: "bridge.claim", params: { kind: "owner_decision", token: "d", text: "settled decision" } },
      ]);
    } finally { client.stop(); }
  });
});

test("stale acknowledgements are not queued and a stopped session stays closed", async () => {
  let hellos = 0;
  let firstSocket: Socket | undefined;
  await withPeer((peer, socket, request) => {
    if (request.method !== "hello") return;
    hellos += 1;
    if (hellos === 1) firstSocket = socket;
    peer.reply(socket, request, { daemonVersion: "test", protocolVersion: PROTOCOL_VERSION });
    if (hellos === 1) peer.push(socket, "bridge.claim", { kind: "deliveries", token: "old", text: "claim" });
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a", reconnectInitialMs: 2, reconnectMaxMs: 4 });
    let observed!: (epoch: number) => void;
    const claim = new Promise<number>((resolve) => { observed = resolve; });
    let oldEpoch = 0;
    client.onNotification((value, epoch) => {
      if (value.method === "bridge.claim") {
        oldEpoch = epoch;
        observed(epoch);
        peer.destroy(firstSocket!);
      }
    });
    client.start();
    try {
      await claim;
      await until(() => hellos >= 2, "session did not reconnect");
      assert.equal(client.isCurrentEpoch(oldEpoch), false);
      await assert.rejects(client.callInEpoch(oldEpoch, "bridge.ack", { token: "old" }), BridgeStaleEpochError);
      assert.equal(peer.requests.filter(({ request }) => request.method === "bridge.ack").length, 0);
      client.stop();
      const connections = peer.sockets.size;
      await assert.rejects(client.call("agents.list"), /connection stopped/);
      await new Promise((resolve) => setTimeout(resolve, 20));
      assert.equal(peer.sockets.size, connections, "stopped sessions do not resurrect themselves");
    } finally { client.stop(); }
  });
});

test("stop during notification delivery does not offer the old push to later listeners", async () => {
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") {
      peer.reply(socket, request, {});
      peer.push(socket, "lagged");
    } else assert.fail(`unexpected ${request.method}`);
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a" });
    let observedEpoch: number | undefined;
    const laterEpochs: number[] = [];
    client.onNotification((_push, epoch) => {
      if (!client.isCurrentEpoch(epoch)) return;
      observedEpoch = epoch;
      client.stop();
    });
    client.onNotification((_push, epoch) => { laterEpochs.push(epoch); });
    client.start();
    try {
      await until(() => observedEpoch !== undefined, "first listener did not receive a live push");
      assert.deepEqual(laterEpochs, [], "a stopped connection cannot deliver more notifications");
      assert.equal(client.isCurrentEpoch(observedEpoch!), false);
    } finally { client.stop(); }
  });
});

test("expired queued mutation is dropped and hello refusal stays a definite RPC error", async () => {
  let firstHello: { socket: Socket; request: Request } | undefined;
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") firstHello = { socket, request };
    else assert.fail(`queued method was written: ${request.method}`);
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a" });
    client.start();
    try {
      await until(() => firstHello !== undefined, "hello was not sent");
      await assert.rejects(client.callWith("agents.send", { id: "w1", text: "x" }, { deadline: Date.now() + 15 }), BridgeDeadlineError);
      const abort = new AbortController();
      const canceled = client.callWith("agents.stop", { id: "w1", mode: "park" }, { signal: abort.signal });
      abort.abort();
      await assert.rejects(canceled, (error: unknown) => error instanceof Error && error.name === "AbortError");
      const refused = client.call("agents.spawn", { cwd: "/repo", role: "worker", task: "x" });
      peer.refuse(firstHello!.socket, firstHello!.request, -32001, "protocol mismatch");
      await assert.rejects(refused, (error: unknown) => {
        assert.ok(error instanceof BridgeRpcError);
        assert.equal(error.message, "protocol mismatch");
        return true;
      });
      assert.deepEqual(peer.requests.map(({ request }) => request.method), ["hello"]);
    } finally { client.stop(); }
  });
});

test("written mutations report uncertainty on disconnect and stop, never replay", async () => {
  let posts = 0;
  let hellos = 0;
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") { hellos += 1; peer.reply(socket, request, {}); }
    else if (request.method === "boards.post") {
      posts += 1;
      if (posts === 1) peer.destroy(socket);
    } else assert.fail(`unexpected ${request.method}`);
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a", reconnectInitialMs: 3, reconnectMaxMs: 6 });
    client.start();
    const post = (clientKey: string) => client.call("boards.post", {
      parentId: "a", clientKey, draft: { kind: "reply", threadId: "t", body: "note" },
    });
    try {
      await assert.rejects(post("disconnect"), BridgeUncertainError);
      await until(() => hellos >= 2, "session did not reconnect after the lost reply");
      const pending = post("stop");
      await until(() => posts === 2, "second mutation was not written");
      client.stop();
      await assert.rejects(pending, (error: unknown) => {
        assert.ok(error instanceof BridgeUncertainError);
        assert.equal(error.method, "boards.post");
        assert.match(error.message, /shut down/);
        return true;
      });
      assert.equal(posts, 2, "written mutations are never replayed");
    } finally { client.stop(); }
  });
});

test("a lost publication reply is uncertain and not replayed after reconnect", async () => {
  const params = { key: "status", title: "Status", entry: "index.md", files: ["index.md"] };
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") peer.reply(socket, request, {});
    else if (request.method === "artifacts.publish") peer.destroy(socket);
    else if (request.method === "agents.list") peer.reply(socket, request, []);
    else assert.fail(`unexpected ${request.method}`);
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "producer", reconnectInitialMs: 2 });
    client.start();
    try {
      await assert.rejects(client.call("artifacts.publish", params), (error: unknown) => {
        assert.ok(error instanceof BridgeUncertainError);
        assert.equal(error.method, "artifacts.publish");
        return true;
      });
      assert.deepEqual(await client.call("agents.list"), []);
      assert.deepEqual(peer.requests.map(({ request }) => request.method),
        ["hello", "artifacts.publish", "hello", "agents.list"]);
      assert.deepEqual(peer.requests[0]?.request.params?.agentId, "producer");
      assert.deepEqual(peer.requests[1]?.request.params, params);
    } finally { client.stop(); }
  });
});

for (const rpcMethod of ["boards.repoPost", "director.create", "agents.get"] as const) {
  test(`disconnect after ${rpcMethod} distinguishes uncertain writes from a lost read`, async () => {
    await withPeer((peer, socket, request) => {
      if (request.method === "hello") peer.reply(socket, request, {});
      else if (request.method === rpcMethod) peer.destroy(socket);
      else if (request.method === "agents.list") peer.reply(socket, request, []);
      else assert.fail(`unexpected ${request.method}`);
    }, async (peer) => {
      const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a", reconnectInitialMs: 2 });
      client.start();
      try {
        const params = {
          "boards.repoPost": { repoId: "repo", clientKey: "keep-this-key", draft: { kind: "root" as const, topic: "contract" as const, title: "Note", body: "text" } },
          "director.create": { name: "new-thread" },
          "agents.get": { id: "a" },
        }[rpcMethod];
        await assert.rejects(client.call(rpcMethod, params), rpcMethod === "agents.get" ? BridgeDisconnectedError
          : (error: unknown) => error instanceof BridgeUncertainError && error.method === rpcMethod);
        assert.deepEqual(await client.call("agents.list"), []);
        assert.deepEqual(peer.requests.map(({ request }) => request.method), ["hello", rpcMethod, "hello", "agents.list"]);
        assert.deepEqual(peer.requests[1]?.request.params, params);
      } finally { client.stop(); }
    });
  });
}

test("canceling a written mutation forgets its reply without closing the session", async () => {
  let written: { socket: Socket; request: Request } | undefined;
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") peer.reply(socket, request, {});
    else if (request.method === "agents.send") written = { socket, request };
    else if (request.method === "agents.list") {
      // A late reply to the canceled call must not be mistaken for this one.
      peer.reply(socket, written!.request, { ignored: true });
      peer.reply(socket, request, []);
    } else assert.fail(`unexpected ${request.method}`);
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a" });
    const abort = new AbortController();
    client.start();
    try {
      // Exercise acceptance even when the write exceeds Node's high-water mark.
      const pending = client.callWith("agents.send", { id: "a", text: "x".repeat(512 * 1024) }, { signal: abort.signal });
      await until(() => written !== undefined, "mutation was not written");
      abort.abort(new Error("user canceled"));
      await assert.rejects(pending, (error: unknown) => {
        assert.ok(error instanceof BridgeUncertainError);
        assert.match(error.message, /user canceled/);
        return true;
      });
      assert.deepEqual(await client.call("agents.list"), []);
      assert.ok(peer.requests.every(({ socket }) => socket === written!.socket));
    } finally { client.stop(); }
  });
});

test("wait uses isolated CLI sockets, retries a disconnect, and never repeats a zero poll", async () => {
  const hellos: string[] = [];
  const waitSockets: Socket[] = [];
  let waits = 0;
  let bridgeSocket: Socket | undefined;
  await withPeer((peer, socket, request) => {
    if (request.method === "hello") {
      const hello = request.params as { client: string };
      hellos.push(hello.client);
      if (hello.client === "bridge") bridgeSocket = socket;
      peer.reply(socket, request, {});
    } else if (request.method === "agents.wait") {
      waits += 1;
      waitSockets.push(socket);
      if (waits === 1 || waits === 3) peer.destroy(socket);
      else if (waits === 2) peer.reply(socket, request, { deliveries: [], renderedResults: "" });
      else if (waits === 4) socket.write(`${JSON.stringify({ id: request.id })}\n`);
    } else if (request.method === "agents.list") peer.reply(socket, request, []);
    else assert.fail(`unexpected ${request.method}`);
  }, async (peer) => {
    const client = createBridgeClient({ socketPath: peer.socketPath, agentId: "a" });
    client.start();
    try {
      assert.deepEqual(await waitForResults(client, ["w1"], 1_000, undefined), { deliveries: [], renderedResults: "" });
      assert.deepEqual(hellos, ["bridge", "cli", "cli"]);
      assert.ok(bridgeSocket && waitSockets.every((socket) => socket !== bridgeSocket));
      assert.deepEqual(await client.call("agents.list"), [], "wait disconnect leaves the bridge session live");
      await assert.rejects(waitForResults(client, undefined, 0, undefined), BridgeUncertainError);
      assert.equal(waits, 3, "a written zero-duration poll is not retried");
      await assert.rejects(client.wait({ timeoutMs: 0 }, undefined, Date.now() + 2_000), BridgeUncertainError);
      assert.equal(waits, 4, "a malformed written wait reply is uncertain");
      assert.deepEqual(hellos, ["bridge", "cli", "cli", "cli", "cli"]);
      const pending = client.wait({ timeoutMs: 2_000 });
      await until(() => waits === 5, "last wait was not written");
      client.stop();
      await assert.rejects(pending, /Demi bridge connection stopped/);
    } finally { client.stop(); }
  });
});
