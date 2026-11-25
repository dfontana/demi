import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerAckedPush } from "./acked-push.ts";
import { createBridgeClient } from "./client.ts";
import { registerRolePrompt } from "./director-prompt.ts";
import { method } from "./protocol.ts";

export default async function demiBridgeExtension(pi: ExtensionAPI): Promise<void> {
  const agentId = process.env.DEMI_AGENT_ID?.trim();
  const socketPath = process.env.DEMI_SOCKET?.trim();
  if (!agentId || !socketPath) return;

  // Pi supplies TypeBox. Resolve schemas before binding any session hooks.
  const { registerDemiTools } = await import("./tools.ts");
  const client = createBridgeClient({ socketPath, agentId, log: (message) => process.stderr.write(`${message}\n`) });
  let closed = false;
  pi.on("session_start", () => { if (!closed) client.start(); });
  pi.on("session_shutdown", () => { closed = true; client.stop(); });
  registerRolePrompt(pi, process.env, agentId, (id, deadline) =>
    client.callWith(method.AGENTS_GET, { id }, { deadline }).then(({ row }) => row));
  registerDemiTools(pi, client, process.env.DEMI_ROLE === "director");
  registerAckedPush(pi, client);
}
