import assert from "node:assert/strict";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { DIRECTOR_PROMPT, registerDirectorPrompt } from "../src/director-prompt.ts";

function mockPi() {
  const handlers = new Map<string, (event: unknown) => void>();
  const api = {
    on(event: string, handler: (event: unknown) => void) {
      handlers.set(event, handler);
      return () => handlers.delete(event);
    },
  } as unknown as Pick<ExtensionAPI, "on">;
  return { api, handlers };
}

test("director prompt is appended as a structured system-prompt section only for directors", () => {
  const worker = mockPi();
  registerDirectorPrompt(worker.api, "worker");
  assert.equal(worker.handlers.size, 0);

  const director = mockPi();
  registerDirectorPrompt(director.api, "director");
  const update = director.handlers.get("before_agent_start");
  assert.ok(update);
  const event = { systemPromptOptions: { sections: { existing: "preserved" } } };
  update(event);
  assert.deepEqual(event.systemPromptOptions.sections, {
    existing: "preserved",
    demi_director: DIRECTOR_PROMPT,
  });
  assert.match(DIRECTOR_PROMPT, /explicit absolute cwd/);
  assert.match(DIRECTOR_PROMPT, /ignore a repeated pair/);
  assert.match(DIRECTOR_PROMPT, /Never merge, land/);
});
