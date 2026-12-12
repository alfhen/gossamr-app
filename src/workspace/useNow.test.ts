import { afterEach, describe, expect, it, vi } from "vitest";
import { RECHECK_MS, untilNextDay, whenPassed } from "./useNow";

const HOUR = 3_600_000;

describe("a step that waits for a time", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("turns ready the moment the time passes, not on a later tick, and not before", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const passed = vi.fn();
    whenPassed(1_000_000 + 75_000, passed);
    vi.advanceTimersByTime(74_999);
    expect(passed).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(passed).toHaveBeenCalledOnce();
  });

  it("never calls back before it returns, even for a time already passed, and once cancelled never calls back", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const gone = vi.fn();
    whenPassed(999_999, gone);
    expect(gone).not.toHaveBeenCalled();
    vi.advanceTimersByTime(0);
    expect(gone).toHaveBeenCalledOnce();
    const cancelled = vi.fn();
    whenPassed(1_000_000 + 10_000, cancelled)();
    vi.advanceTimersByTime(HOUR);
    expect(cancelled).not.toHaveBeenCalled();
  });

  it("never calls back for a time that isn't a number, and leaves no timer running", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const never = vi.fn();
    whenPassed(Number.NaN, never);
    whenPassed(Number.POSITIVE_INFINITY, never);
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(HOUR);
    expect(never).not.toHaveBeenCalled();
  });

  it("turns ready within 30 s of the clock passing the time after a sleep in which no timer ran", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const passed = vi.fn();
    whenPassed(1_000_000 + 3 * HOUR, passed);
    vi.advanceTimersByTime(10_000);
    // Eight hours asleep: the clock moves on, the timers do not.
    vi.setSystemTime(1_000_000 + 10_000 + 8 * HOUR);
    expect(passed).not.toHaveBeenCalled();
    vi.advanceTimersByTime(RECHECK_MS);
    expect(passed).toHaveBeenCalledOnce();
  });

  it("turns ready at once when the page is shown or focused again after the time passed", () => {
    for (const [target, event] of [["document", "visibilitychange"], ["window", "focus"]] as const) {
      const doc = new EventTarget();
      const win = new EventTarget();
      vi.stubGlobal("document", doc);
      vi.stubGlobal("window", win);
      vi.useFakeTimers({ now: 1_000_000 });
      const passed = vi.fn();
      whenPassed(1_000_000 + 3 * HOUR, passed);
      vi.setSystemTime(1_000_000 + 8 * HOUR);
      (target === "document" ? doc : win).dispatchEvent(new Event(event));
      expect(passed, event).toHaveBeenCalledOnce();
      doc.dispatchEvent(new Event("visibilitychange"));
      vi.advanceTimersByTime(HOUR);
      expect(passed, `${event}: once only`).toHaveBeenCalledOnce();
      vi.useRealTimers();
      vi.unstubAllGlobals();
    }
  });
});

describe("the timeline's day headings move on at local midnight", () => {
  it("counts the time left until the next local midnight", () => {
    expect(untilNextDay(new Date(2026, 9, 15, 23, 59, 0))).toBe(60_000);
    expect(untilNextDay(new Date(2026, 9, 15, 0, 0, 0))).toBe(new Date(2026, 9, 16).getTime() - new Date(2026, 9, 15).getTime());
    expect(untilNextDay(new Date(2026, 11, 31, 12, 0, 0))).toBe(new Date(2027, 0, 1).getTime() - new Date(2026, 11, 31, 12).getTime());
  });
});
