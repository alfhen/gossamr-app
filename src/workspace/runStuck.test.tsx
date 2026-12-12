import { describe, expect, it } from "vitest";
import { MockBackend } from "../backend/mock";
import type { Run } from "../types";
import { stateView, stoppedText } from "./agentsLogic";
import { answerable, answerDraft } from "./runSheetLogic";

const NOW = Date.parse("2026-09-30T12:00:00Z");
const base = (): Run => new MockBackend().runs.list()[0];
const stopped = (over: Partial<Run> = {}): Run => ({ ...base(), state: "stopped", needs: null, unsentAnswer: null, suggestedReply: null, lastProgressAt: new Date(NOW - 60_000).toISOString(), ...over });

describe("a stopped run", () => {
  it("is called Stopped and says where it stopped", () => {
    expect(stateView(stopped(), NOW)).toMatchObject({ label: "Stopped", tone: "muted" });
    expect(stoppedText(stopped({ lastDetail: "Reading the cart" }))).toBe("Reading the cart");
    expect(stoppedText(stopped({ lastDetail: null }))).toBe("Stopped before it finished");
  });

  it("is answered only when an answer of the person's was stopped on its way", () => {
    expect(answerable(stopped())).toBe(false);
    expect(answerable(stopped({ unsentAnswer: "Use staging." }))).toBe(true);
    expect(answerDraft(stopped({ unsentAnswer: "Use staging." }))).toBe("Use staging.");
    expect(answerDraft(stopped())).toBe("");
  });
});
