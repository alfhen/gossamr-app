import { useEffect, useState } from "react";
import { dayKey } from "./activityLogic";

/** Re-renders now and then so ages and the quiet chip move without a refresh, and counts of quiet runs with them. */
export function useNow(everyMs = 30_000) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), everyMs);
    return () => clearInterval(id);
  }, [everyMs]);
  return now;
}

/** setTimeout's longest delay; a later time is waited for in steps. */
export const LONGEST_TIMEOUT_MS = 2 ** 31 - 1;

/** Calls `passed` once the clock reaches `at` (ms since the epoch), or at once if it has. Returns what cancels it. */
export function whenPassed(at: number, passed: () => void): () => void {
  let id: ReturnType<typeof setTimeout> | undefined;
  const check = () => {
    const left = at - Date.now();
    if (left <= 0) return passed();
    id = setTimeout(check, Math.min(left, LONGEST_TIMEOUT_MS));
  };
  check();
  return () => clearTimeout(id);
}

/** Whether the clock has reached `at`, re-rendering the moment it does. */
export function usePassed(at: number): boolean {
  const [passed, setPassed] = useState(() => Date.now() >= at);
  useEffect(() => {
    setPassed(Date.now() >= at);
    return whenPassed(at, () => setPassed(true));
  }, [at]);
  return passed;
}

/** How long from `now` until the next local midnight, in milliseconds. */
export const untilNextDay = (now: Date) => new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1).getTime() - now.getTime();

/** Today as a local day key ("2026-10-15"), moving on at the next local midnight, so day headings don't keep yesterday's "Today". */
export function useToday() {
  const [today, setToday] = useState(() => dayKey(new Date()));
  useEffect(() => {
    const id = setTimeout(() => setToday(dayKey(new Date())), untilNextDay(new Date()) + 50);
    return () => clearTimeout(id);
  }, [today]);
  return today;
}
