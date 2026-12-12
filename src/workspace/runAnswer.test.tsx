import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Run } from "../types";
import { answerKey, forgetSettledAnswers, KEEP_ACROSS_MS, keptAnswer } from "./keptAnswers";
import { forgetKeptAnswers, keepAnswer, RunAnswer } from "./RunAnswer";

const asking = (needs: string): Run => ({ id: "r-ask", state: "needsAnswer", needs, suggestedReply: null, unsentAnswer: null, error: null, lastDetail: null }) as unknown as Run;
const card = (run: Run) => renderToStaticMarkup(<RunAnswer run={run} answering={false} on={{ answer: vi.fn(), attach: vi.fn() }} />);
const textarea = (html: string) => /<textarea[^>]*>([^<]*)<\/textarea>/.exec(html)?.[1] ?? null;

afterEach(() => {
  forgetKeptAnswers();
  vi.restoreAllMocks();
});

describe("a typed answer to an agent's question (G1)", () => {
  it("is still there when the card is drawn again, and a new question starts empty", () => {
    const run = asking("Keep the old rounding?");
    expect(textarea(card(run))).toBe("");
    keepAnswer(run, "Yes, keep it.");
    expect(textarea(card(run))).toBe("Yes, keep it.");
    expect(textarea(card(asking("Which currency?")))).toBe("");
    forgetKeptAnswers("r-ask");
    expect(textarea(card(run))).toBe("");
  });
});

describe("forgetSettledAnswers", () => {
  it("drops what was kept for runs that stopped waiting, and keeps the ones still asking", () => {
    const run = asking("Keep the old rounding?");
    const other = { ...asking("Which currency?"), id: "r-two" } as Run;
    keepAnswer(run, "Yes.");
    keepAnswer(other, "Euro.");
    forgetSettledAnswers([{ id: run.id, state: "working" }, { id: other.id, state: "needsAnswer" }]);
    expect(keptAnswer(answerKey(run))).toBeUndefined();
    expect(keptAnswer(answerKey(other))).toBe("Euro.");
  });
});

describe("a typed answer when the question is asked again (G2)", () => {
  const at = 1_000_000;
  const settle = (run: Run, state: Run["state"], now: number) => forgetSettledAnswers([{ id: run.id, state }], now);

  it("is still there when the same question comes back with other spacing", () => {
    keepAnswer(asking("Keep the old rounding?"), "Yes, keep it.");
    expect(textarea(card(asking("  Keep the old\nrounding?  ")))).toBe("Yes, keep it.");
  });

  it("is still there when the agent asks the same question again within seconds of its ask ending", () => {
    const run = asking("Keep the old rounding?");
    keepAnswer(run, "Yes, keep it.");
    settle(run, "working", at);
    expect(keptAnswer(answerKey(run))).toBeUndefined();
    vi.spyOn(Date, "now").mockReturnValue(at + KEEP_ACROSS_MS - 1);
    expect(textarea(card(run))).toBe("Yes, keep it.");
    // Taken back, so a later load while it waits again keeps it.
    settle(run, "needsAnswer", at + KEEP_ACROSS_MS + 1);
    expect(keptAnswer(answerKey(run))).toBe("Yes, keep it.");
  });

  it("is still there after a permission request asked over the open question", () => {
    const run = asking("Keep the old rounding?");
    keepAnswer(run, "Yes, keep it.");
    settle(run, "needsPermission", at);
    expect(textarea(card(run))).toBe("Yes, keep it.");
  });

  it("starts empty when the same words are asked again after a while", () => {
    const run = asking("Keep the old rounding?");
    keepAnswer(run, "Yes, keep it.");
    settle(run, "working", at);
    vi.spyOn(Date, "now").mockReturnValue(at + KEEP_ACROSS_MS);
    expect(textarea(card(run))).toBe("");
  });

  it("starts empty once the run ended, or for another question", () => {
    const run = asking("Keep the old rounding?");
    keepAnswer(run, "Yes, keep it.");
    settle(run, "done", at);
    vi.spyOn(Date, "now").mockReturnValue(at + 1);
    expect(textarea(card(run))).toBe("");
    keepAnswer(run, "Yes, keep it.");
    settle(run, "working", at);
    expect(textarea(card(asking("Which currency?")))).toBe("");
  });
});
