import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { registerAckedPush } from "./acked-push.ts";
import { createBridgeClient } from "./client.ts";
import { registerRolePrompt } from "./director-prompt.ts";
import { registerNativePanels, validPanelLaunch } from "./panels.ts";
import { method, notification } from "./protocol.ts";
import { registerProjectOrigin } from "./project-origin.ts";
import { registerProjectReport } from "./project-report.ts";

export default async function demiBridgeExtension(pi: ExtensionAPI): Promise<void> {
  const agentId = process.env.DEMI_AGENT_ID?.trim();
  const socketPath = process.env.DEMI_SOCKET?.trim();
  if (!agentId || !socketPath) return;

  // Pi supplies TypeBox. Resolve schemas before binding any session hooks.
  const { registerDemiTools } = await import("./tools.ts");
  const rawLaunch = process.env.DEMI_PANEL_LAUNCH;
  const launch = rawLaunch && /^[1-9][0-9]{0,9}$/.test(rawLaunch) ? Number(rawLaunch) : undefined;
  let closed = false;
  let rpcSession: ExtensionContext | undefined;
  const client = createBridgeClient({ socketPath, agentId, panelLaunch: () => rpcSession ? launch : undefined,
    log: (message) => process.stderr.write(`${message}\n`) });
  if (validPanelLaunch(launch)) registerNativePanels(pi, client, launch);
  const role = process.env.DEMI_ROLE;
  const report = role === "worker" && validPanelLaunch(launch)
    ? registerProjectReport(pi, agentId, (signal) => client.callWith(method.BRIDGE_REPORT_CHECK, { launch }, { signal }))
    : undefined;
  registerProjectOrigin(pi, role === "director" || role === "worker", report);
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
  registerDemiTools(pi, client, role === "director", process.env.DEMI_ARTIFACT_STAGE, agentId);
  registerAckedPush(pi, client);
}
