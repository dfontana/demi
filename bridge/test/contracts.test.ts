import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { BridgeDisconnectedError, createBridgeClient } from "../src/client.ts";
import { MAX_WAIT_MS, RESULT_TEXT_CAP } from "../src/protocol.ts";

interface Request {
  id: number;
  method: string;
  params: Record<string, unknown>;
}

test("normal and isolated typed calls keep protocol-4 params, scalar/page/null replies and no isolated replay", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-contract-"));
  const socketPath = join(directory, "d.sock");
  const sockets = new Set<Socket>();
  const requests: Request[] = [];
  let drop = false;
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const request = JSON.parse(input.slice(0, newline)) as Request;
        input = input.slice(newline + 1);
        requests.push(request);
        let result: unknown;
        switch (request.method) {
          case "hello": result = { daemonVersion: "test", protocolVersion: 4, capabilities: [] }; break;
          case "agents.send": result = "queued"; break;
          case "transcript.get": result = { entries: [], before: null, unavailableLaunches: [1] }; break;
          case "workspaces.diff": result = "λ🙂"; break;
          case "attach.status":
          case "agents.result":
            if (drop) { socket.destroy(); return; }
            result = null; break;
          default: throw new Error(`unexpected method ${request.method}`);
        }
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: request.id, result })}\n`);
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });
  const client = createBridgeClient({ socketPath, agentId: "caller" });
  try {
    assert.equal(await client.call("agents.send", { id: "a", text: "λ🙂", mode: "follow_up" }), "queued");
    assert.deepEqual(await client.call("transcript.get", { id: "a", limit: 200 }), { entries: [], before: null, unavailableLaunches: [1] });
    assert.equal(await client.callIsolated("attach.status", { id: "a" }), null);
    assert.equal(await client.callIsolated("agents.result", { id: "a", full: true }), null);
    assert.equal(await client.callIsolated("workspaces.diff", { id: "a" }), "λ🙂");
    assert.deepEqual(requests.filter((r) => r.method !== "hello").map(({ method, params }) => ({ method, params })), [
      { method: "agents.send", params: { id: "a", text: "λ🙂", mode: "follow_up" } },
      { method: "transcript.get", params: { id: "a", limit: 200 } },
      { method: "attach.status", params: { id: "a" } },
      { method: "agents.result", params: { id: "a", full: true } },
      { method: "workspaces.diff", params: { id: "a" } },
    ]);
    assert.deepEqual(requests.filter((r) => r.method === "hello").map((r) => r.params), [
      { client: "bridge", protocolVersion: 4, agentId: "caller" },
      ...Array.from({ length: 3 }, () => ({ client: "cli", protocolVersion: 4, agentId: "caller" })),
    ]);
    assert.equal(MAX_WAIT_MS, 120_000);
    assert.equal(RESULT_TEXT_CAP, 16 * 1024);
    drop = true;
    await assert.rejects(client.callIsolated("attach.status", { id: "a" }), BridgeDisconnectedError);
    const count = requests.length;
    await new Promise((resolve) => setTimeout(resolve, 40));
    assert.equal(requests.length, count, "an isolated failure must neither reconnect nor replay");

    const previousSession = client.shutdownSignal;
    client.stop();
    assert.equal(previousSession.aborted, true);
    await assert.rejects(client.callIsolated("attach.status", { id: "a" }), /stopped/);
    assert.equal(requests.length, count, "a stopped isolated call must open no connection");
    drop = false;
    client.start();
    assert.notEqual(client.shutdownSignal, previousSession);
    assert.equal(client.shutdownSignal.aborted, false);
    assert.equal(previousSession.aborted, true, "restart cannot unabort a previous session");
    assert.equal(await client.callIsolated("attach.status", { id: "a" }), null);
  } finally {
    client.stop();
    for (const socket of sockets) socket.destroy();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    await rm(directory, { recursive: true, force: true });
  }
});
