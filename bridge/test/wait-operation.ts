// Real, dependency-free driver for the native bridge wait operation. The Rust
// integration test runs it against demid with Node's built-in type stripping.
import { createBridgeClient } from "../src/client.ts";
import { waitForResults } from "../src/wait.ts";

const [socketPath, agentId] = process.argv.slice(2);
if (!socketPath || !agentId) throw new Error("usage: wait-operation.ts <socket> <agent-id>");

const client = createBridgeClient({ socketPath, agentId });
client.start();
try {
  // Keep the ordinary bridge connection alive while agents.wait uses its own
  // identity-bound CLI connection, as Pi does during the owning session.
  await client.call("agents.list");
  const controller = new AbortController();
  const pending = waitForResults(client, undefined, 60_000, controller.signal);
  await new Promise((resolve) => setTimeout(resolve, 300));
  const started = Date.now();
  controller.abort();
  let outcome = "pending";
  await Promise.race([
    pending.then(() => { outcome = "resolved"; }, () => { outcome = "rejected"; }),
    new Promise((resolve) => setTimeout(resolve, 2_000)),
  ]);
  console.log(JSON.stringify({ outcome, ms: Date.now() - started }));
  process.stdin.resume();
  await new Promise<void>((resolve) => process.stdin.once("end", resolve));
} finally {
  client.stop();
}
