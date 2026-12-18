/** Demi launch identity and transport settings; absent outside Demi. */
export interface BridgeEnvironment {
  DEMI_AGENT_ID?: string;
  DEMI_ROLE?: string;
  DEMI_PARENT_ID?: string;
  DEMI_SOCKET?: string;
  DEMI_LIGHTWEIGHT_LEAD?: string;
  DEMI_PROJECT_REPOSITORY?: string;
}

/**
 * Read the shared Pi extension child-environment registry by its public
 * Symbol.for key. Keep this bridge independent of individual extensions.
 */
const PROVIDERS = Symbol.for("pi-extensions.subagent.environment-providers.v1");

type Provider = () => Record<string, string>;

export function collectSubagentEnvironment(): Record<string, string> {
  const root = globalThis as Record<symbol, unknown>;
  const providers = root[PROVIDERS];
  if (!(providers instanceof Map)) return {};

  const environment: Record<string, string> = {};
  for (const provider of providers.values()) {
    if (typeof provider !== "function") continue;
    Object.assign(environment, (provider as Provider)());
  }
  return environment;
}
