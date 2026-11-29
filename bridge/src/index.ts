import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { registerAckedPush } from "./acked-push.ts";
import { createBridgeClient } from "./client.ts";
import { registerRolePrompt } from "./director-prompt.ts";
import { method, notification } from "./protocol.ts";

export default async function demiBridgeExtension(pi: ExtensionAPI): Promise<void> {
  const agentId = process.env.DEMI_AGENT_ID?.trim();
  const socketPath = process.env.DEMI_SOCKET?.trim();
  if (!agentId || !socketPath) return;

  // Pi supplies TypeBox. Resolve schemas before binding any session hooks.
  const { registerDemiTools } = await import("./tools.ts");
  const client = createBridgeClient({ socketPath, agentId, log: (message) => process.stderr.write(`${message}\n`) });
  let closed = false;
  let rpcSession: ExtensionContext | undefined;
  pi.on("session_start", (_event, ctx) => {
    if (closed) return;
    rpcSession = ctx.mode === "rpc" ? ctx : undefined;
    client.start();
  });
  pi.on("session_shutdown", () => { closed = true; rpcSession = undefined; client.stop(); });
  client.onNotification(async (push, epoch) => {
    if (push.method !== notification.BRIDGE_MODELSCOPE) return;
    const scoped = rpcSession?.scopedModels;
    const current = rpcSession?.model;
    const scope = Array.isArray(scoped) ? {
      models: scoped.map(({ model: { provider, id, name } }) => ({ provider, id, name })),
      currentModel: current ? `${current.provider}/${current.id}` : undefined,
    } : null;
    await client.callInEpoch(epoch, method.BRIDGE_MODEL_SCOPE_REPLY, { token: push.params.token, scope });
  });
  registerRolePrompt(pi, process.env, agentId, (id, deadline) =>
    client.callWith(method.AGENTS_GET, { id }, { deadline }).then(({ row }) => row));
  registerDemiTools(pi, client, process.env.DEMI_ROLE === "director");
  registerAckedPush(pi, client);
}
