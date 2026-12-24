import type { BridgeClient } from "./client.ts";
import { method, type AgentRow } from "./protocol.ts";

export const EXACT_AGENT_ID = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/i;

/** An exact ID must never be redirected to another agent with a matching name. */
export async function resolveAgent(
  client: BridgeClient, value: string, signal?: AbortSignal, deadline?: number,
): Promise<AgentRow> {
  const options = { signal, deadline };
  if (!EXACT_AGENT_ID.test(value)) return client.callWith(method.AGENTS_RESOLVE, { agent: value }, options);
  const id = value.toUpperCase();
  const { row } = await client.callWith(method.AGENTS_GET, { id }, options);
  if (row.id !== id) throw new Error("Demi returned a different agent for an exact ID");
  return row;
}
