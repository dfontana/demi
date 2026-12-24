import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import type { BridgeClient } from "./client.ts";
import { method, type CleanupNext, type CleanupWorkspace } from "./protocol.ts";
import { resolveAgent } from "./resolve.ts";

const workspaceLabel: Record<CleanupWorkspace, string> = {
  unmanaged: "no recorded managed workspace",
  joined: "shared or joined workspace",
  created: "workspace created for this agent",
  unknown: "workspace relationship unverified",
};

const guidance: Record<CleanupNext, string> = {
  projectHold: "Project coordination is blocking cleanup. Check with the project lead or owner before acting.",
  settleWriter: "Settle the agent first: stop the live or queued agent, or release its attachment as applicable. If writer shutdown is unproven, use the existing recovery path; do not bypass the fence.",
  removeChildren: "Resolve and remove this agent's children before removing it. Ask the lead or owner about any children you cannot see.",
  askLeadOrOwner: "Ask the recorded workspace cleanup lead or the owner to handle removal. The immediate parent may not be the cleanup lead.",
  reviewWorkspace: "The workspace needs review. Ask the cleanup lead or owner to check its state, ownership, and possible users (including dormant users) and preserve needed work. Do not force deletion.",
  refresh: "The snapshot is uncertain or changed. Refresh the agent state and inspect again before acting.",
  removeKeep: "The applicable form is remove without forget_workspace. It removes the agent record and Demi logs, not the workspace directory.",
  preserveThenRemoveForget: "First preserve and verify any needed work. If removal is intended, use remove with forget_workspace: true; this can delete the workspace directory and its cache as well as the agent record and Demi logs.",
};

/** Register read-only cleanup guidance, separate from the destructive tool. */
export function registerCleanupTool(pi: ExtensionAPI, client: BridgeClient): void {
  pi.registerTool({
    name: "cleanup_plan",
    label: "Cleanup plan",
    description: "Inspect one visible descendant before cleanup. Shows what to check or which remove form applies. Does not stop or remove anything, confirm work is preserved, or grant permission to act.",
    parameters: Type.Object({ agent_id: Type.String({ description: "Agent name or id" }) }, { additionalProperties: false }),
    async execute(_toolCallId, { agent_id }, signal) {
      const options = { signal, deadline: Date.now() + 5_000 };
      const agent = await resolveAgent(client, agent_id, signal, options.deadline);
      const plan = await client.callWith(method.AGENTS_CLEANUP_PLAN, { id: agent.id }, options);
      if (plan.agentId !== agent.id) throw new Error("Demi returned a cleanup plan for a different agent");
      return {
        content: [{ type: "text", text: [
          `Cleanup plan for ${plan.agentId} · ${workspaceLabel[plan.workspace]}`,
          guidance[plan.next],
          "No cleanup was performed. This snapshot does not authorize or guarantee removal; the remove command rechecks current state.",
        ].join("\n") }],
        details: plan,
      };
    },
  });
}
