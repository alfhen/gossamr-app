import { afterEach, describe, expect, it, vi } from "vitest";
import { LONGEST_TIMEOUT_MS, untilNextDay, whenPassed } from "./useNow";

describe("a step that waits for a time", () => {
  afterEach(() => void vi.useRealTimers());

  it("turns ready the moment the time passes, not on a later tick, and not before", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const passed = vi.fn();
    whenPassed(1_000_000 + 90_000, passed);
    vi.advanceTimersByTime(89_999);
    expect(passed).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(passed).toHaveBeenCalledOnce();
  });

  it("is ready at once for a time already passed, waits past setTimeout's longest delay in steps, and cancels", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const gone = vi.fn();
    whenPassed(999_999, gone);
    expect(gone).toHaveBeenCalledOnce();
    const far = vi.fn();
    whenPassed(1_000_000 + LONGEST_TIMEOUT_MS + 5_000, far);
    vi.advanceTimersByTime(LONGEST_TIMEOUT_MS);
    expect(far).not.toHaveBeenCalled();
    vi.advanceTimersByTime(5_000);
    expect(far).toHaveBeenCalledOnce();
    const cancelled = vi.fn();
    whenPassed(1_000_000 + LONGEST_TIMEOUT_MS + 10_000, cancelled)();
    vi.advanceTimersByTime(10_000);
    expect(cancelled).not.toHaveBeenCalled();
  });
});

describe("the timeline's day headings move on at local midnight", () => {
  it("counts the time left until the next local midnight", () => {
    expect(untilNextDay(new Date(2026, 9, 15, 23, 59, 0))).toBe(60_000);
    expect(untilNextDay(new Date(2026, 9, 15, 0, 0, 0))).toBe(new Date(2026, 9, 16).getTime() - new Date(2026, 9, 15).getTime());
    expect(untilNextDay(new Date(2026, 11, 31, 12, 0, 0))).toBe(new Date(2027, 0, 1).getTime() - new Date(2026, 11, 31, 12).getTime());
  });
});
