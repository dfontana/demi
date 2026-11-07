import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { createBridgeClient, type BridgeClient } from "./client.ts";
import { registerDirectorPrompt, registerWorkerPrompt } from "./director-prompt.ts";
import { registerDemiTools, type SchemaBuilder } from "./tools.ts";
import { registerDeliveryPush } from "./delivery.ts";
import { registerRequestPush } from "./requests.ts";
import type { AgentDetail } from "./protocol.ts";

export interface BridgeEnvironment {
  DEMI_AGENT_ID?: string;
  DEMI_ROLE?: string;
  DEMI_PARENT_ID?: string;
  DEMI_SOCKET?: string;
}

type LifecycleApi = Pick<ExtensionAPI, "on">;
type Log = (message: string) => void;

/** Register the M2-03 bridge transport, or do nothing outside Demi launches. */
export function registerDemiBridge(
  pi: LifecycleApi,
  environment: BridgeEnvironment = process.env,
  log: Log = stderr,
): BridgeClient | undefined {
  const agentId = environment.DEMI_AGENT_ID?.trim();
  const socketPath = environment.DEMI_SOCKET?.trim();
  if (!agentId || !socketPath) return undefined;

  const safeLog: Log = (message) => {
    try {
      log(message);
    } catch {
      // Diagnostics must not become Pi extension failures.
    }
  };
  const client = createBridgeClient({ socketPath, agentId, log: safeLog });
  try {
    // Pi may load extensions in contexts without a session; start resources
    // only after session_start, and release them on shutdown or replacement.
    pi.on("session_start", () => {
      try {
        client.start();
      } catch (error) {
        safeLog(`could not start the daemon client: ${describe(error)}`);
      }
    });
    pi.on("session_shutdown", () => {
      try {
        client.stop();
      } catch (error) {
        safeLog(`could not stop the daemon client: ${describe(error)}`);
      }
    });
  } catch (error) {
    try {
      client.stop();
    } catch {
      // Keep setup failures outside Pi's extension error path.
    }
    safeLog(`could not register lifecycle handlers: ${describe(error)}`);
    return undefined;
  }
  return client;
}

export async function registerDemiExtension(
  pi: ExtensionAPI,
  environment: BridgeEnvironment = process.env,
  log: Log = stderr,
  typebox?: SchemaBuilder,
): Promise<BridgeClient | undefined> {
  const client = registerDemiBridge(pi, environment, log);
  if (!client) return undefined;
  registerDirectorPrompt(pi, environment, (id) => client.call<AgentDetail>("agents.get", { id }));
  registerWorkerPrompt(pi, environment, (id) => client.call<AgentDetail>("agents.get", { id }));
  // Pi 1.4 maps this host-provided dependency into extension modules. Let a
  // registration failure reject extension loading instead of hiding missing tools.
  const builder = typebox ?? (await import("typebox")).Type;
  registerDemiTools(pi, client, builder);
  registerDeliveryPush(pi, client);
  registerRequestPush(pi, client);
  return client;
}

export default async function demiBridgeExtension(pi: ExtensionAPI): Promise<void> {
  await registerDemiExtension(pi);
}

function stderr(message: string): void {
  try {
    process.stderr.write(`${message}\n`);
  } catch {
    // Pi must not fail because its diagnostic stream is unavailable.
  }
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
