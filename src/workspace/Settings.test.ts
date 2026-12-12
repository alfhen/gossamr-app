import { describe, expect, it } from "vitest";
import { agentsPromise, PROMISES } from "./Settings";

describe("the agents promise in Settings", () => {
  it("names the Claude new agents run on", () => {
    expect(agentsPromise("Claude work")).toBe("Agents run on Claude work with its own Claude Code settings, so they can push branches and use your own tools. Gossamr sets their permission mode from Agent settings, not from your Claude Code settings.");
  });

  it("says agy asks in Needs you for a Gemini instance", () => {
    expect(agentsPromise("Gemini", "gemini")).toBe("Agents run on Gemini with its own agy settings. agy asks you in Needs you before the edits and commands its settings don't allow.");
  });

  it("names Codex settings and the danger-full-access rule for a Codex instance", () => {
    expect(agentsPromise("Codex work", "codex")).toBe("Agents run on Codex work with its own Codex settings. Only danger-full-access lets them commit and push.");
  });

  it("keeps the general wording until the instance is known", () => {
    expect(agentsPromise(null)).toBe(PROMISES[1]);
  });
});
