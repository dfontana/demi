import type { AgentRow } from "./protocol.ts";

const MAX_HINT_IDS = 6;
const UNVERIFIABLE_HINT = "Request-only filtering is unavailable because descendant visibility could not be verified.";

export interface RequestRoster {
  rows: AgentRow[];
  hint?: string;
}

/**
 * Filter an already-fetched roster. Request-only mode uses parent links from
 * the full roster before applying the ordinary name/lifecycle/status filter.
 */
export function requestRoster(
  rows: AgentRow[],
  callerId: string | undefined,
  filter: string | undefined,
  requestsOnly: boolean,
): RequestRoster {
  const query = filter?.trim().toLowerCase();
  const matches = (row: AgentRow) => !query ||
    `${row.name} ${row.status} ${lifecycle(row.lifecycle)}`.toLowerCase().includes(query);
  const requests = visibleRequests(rows, callerId);
  if (requestsOnly && !requests) return { rows: [], hint: UNVERIFIABLE_HINT };

  const selected = (requests ?? []).filter(matches);
  const hint = selected.length ? requestHint(selected) : undefined;
  return {
    rows: requestsOnly ? selected : rows.filter(matches),
    ...(hint ? { hint } : {}),
  };
}

/** Memoize shared ancestry; a cyclic request path invalidates the projection. */
function visibleRequests(rows: AgentRow[], callerId: string | undefined): AgentRow[] | undefined {
  if (!callerId) return undefined;
  const byId = new Map<string, AgentRow>();
  for (const row of rows) {
    if (byId.has(row.id)) return undefined;
    byId.set(row.id, row);
  }
  if (!byId.has(callerId)) return undefined;

  const requests: AgentRow[] = [];
  const descendants = new Map<string, boolean>();
  for (const row of rows) {
    if (!Number.isSafeInteger(row.openRequests) || row.openRequests < 0) return undefined;
    if (row.openRequests === 0) continue;

    const path = new Set<AgentRow>();
    let current: AgentRow | undefined = row;
    while (current && !descendants.has(current.id)) {
      if (path.has(current)) return undefined;
      path.add(current);
      current = current.parentId ? byId.get(current.parentId) : undefined;
    }
    let descendant = current ? descendants.get(current.id) === true : false;
    for (const node of Array.from(path).reverse()) {
      descendant = descendant || node.parentId === callerId;
      descendants.set(node.id, descendant);
    }
    if (descendant) requests.push(row);
  }
  return requests;
}

function requestHint(rows: AgentRow[]): string {
  const listed = rows.slice(0, MAX_HINT_IDS).map((row) => `${row.id} (${row.openRequests})`);
  const more = rows.length > listed.length
    ? `, and ${rows.length - listed.length} more visible descendant${rows.length - listed.length === 1 ? "" : "s"}`
    : "";
  return `Open requests from visible descendants: ${listed.join(", ")}${more}. Use inbox to inspect the current requests; counts are not request contents.`;
}

export function lifecycle(value: AgentRow["lifecycle"]): string {
  if (value.state === "failed") return `failed: ${oneLine(value.message, 48)}`;
  if (value.state === "interrupted" && value.reason) {
    return `interrupted: ${oneLine(value.reason, 48)}`;
  }
  if (value.state === "stopped") return `stopped:${value.reason}`;
  return value.state;
}

export function oneLine(value: string, max: number): string {
  const text = value.replace(/\s+/g, " ").trim();
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}
