import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { MockBackend } from "../backend/mock";
import { FailureStep } from "./FailureSteps";
import { failureHelp } from "./failureHelp";
import { usePassed, useNow } from "./useNow";

// The hooks the step may wait with, as spies over the real ones: which it calls is what decides when it turns ready.
vi.mock("./useNow", async (real) => {
  const actual = await real<typeof import("./useNow")>();
  return { ...actual, usePassed: vi.fn(actual.usePassed), useNow: vi.fn(actual.useNow) };
});

const limited = () => new MockBackend({ runs: { seed: "harness", epoch: Date.parse("2026-09-30T12:00:00Z") } }).runs.list().find((r) => r.item?.key === "CA-418")!;
const carryOn = (html: string) => /<button[^>]*>[\s\S]*?Carry on<\/button>/.exec(html)?.[0] ?? "";

describe("a step that waits for the usage limit's reset", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.mocked(usePassed).mockClear();
    vi.mocked(useNow).mockClear();
  });

  it("asks to be rendered again at the reset itself, not on a tick, and is disabled before it and ready from it", () => {
    const run = limited();
    const step = failureHelp(run)!.primary!;
    const reset = Date.parse(step.waits!.until);
    const render = () => renderToStaticMarkup(<FailureStep run={run} step={step} primary size="md" onAct={vi.fn()} />);
    vi.useFakeTimers({ toFake: ["Date"], now: reset - 1 });
    const before = render();
    expect(carryOn(before)).toContain('disabled=""');
    expect(before).toContain(step.waits!.said);
    expect(usePassed).toHaveBeenCalledWith(reset);
    expect(useNow).not.toHaveBeenCalled();
    vi.setSystemTime(reset);
    const after = render();
    expect(carryOn(after)).not.toContain("disabled");
    expect(after).not.toContain(step.waits!.said);
  });
});
