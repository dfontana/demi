import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { SchemaBuilder } from "../src/tools.ts";

interface ToolResult {
  content: { type: string; text?: string }[];
  details: unknown;
}

type Execute = (
  id: string,
  params: Record<string, unknown>,
  signal: AbortSignal | undefined,
  onUpdate: unknown,
  ctx: { cwd: string },
) => Promise<ToolResult>;

// These tests invoke tool callbacks, not TypeBox validation or Pi's host code.
export function fakeTypebox(): SchemaBuilder {
  return {
    Object: (properties: unknown) => ({ type: "object", properties }),
    String: (options?: object) => ({ type: "string", ...options }),
    Boolean: (options?: object) => ({ type: "boolean", ...options }),
    Optional: (schema: unknown) => schema,
    Array: (items: unknown) => ({ type: "array", items }),
    Integer: (options?: object) => ({ type: "integer", ...options }),
    Number: (options?: object) => ({ type: "number", ...options }),
    Record: (_key: unknown, value: unknown, options?: object) => ({ type: "object", additionalProperties: value, ...options }),
    Any: (options?: object) => ({ type: "any", ...options }),
    Union: (schemas: unknown[]) => ({ anyOf: schemas }),
    Literal: (constValue: string) => ({ const: constValue }),
  } as unknown as SchemaBuilder;
}

export function fakeToolHost() {
  const handlers = new Map<string, () => void>();
  const tools = new Map<string, { name: string; execute: Execute }>();
  const api = {
    on(event: string, handler: () => void) {
      handlers.set(event, handler);
      return () => handlers.delete(event);
    },
    registerTool(tool: { name: string; execute: Execute }) {
      tools.set(tool.name, tool);
    },
  } as unknown as ExtensionAPI;
  return { api, tools, emit: (event: string) => handlers.get(event)?.() };
}

export async function invoke(
  host: ReturnType<typeof fakeToolHost>,
  name: string,
  params: Record<string, unknown> = {},
): Promise<ToolResult> {
  const tool = host.tools.get(name);
  assert.ok(tool, `missing tool ${name}`);
  return tool.execute("call", params, undefined, undefined, { cwd: "/repo" });
}

export function text(result: ToolResult): string {
  return result.content.map((part) => part.text ?? "").join("\n");
}
