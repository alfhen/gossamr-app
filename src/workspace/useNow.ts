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

/**
 * The longest `whenPassed` trusts one timer. Timers stop while the Mac sleeps, so a long one would fire hours after the
 * time it waits for; the clock is read again at least this often.
 */
export const RECHECK_MS = 30_000;

/**
 * Calls `passed` once the clock reaches `at` (ms since the epoch), never before `whenPassed` returns: on the next turn
 * when `at` has passed, else within `RECHECK_MS` of it, and at once when the page is shown or focused again after it.
 * Never for a time that isn't a number. Returns what cancels it.
 */
export function whenPassed(at: number, passed: () => void): () => void {
  if (!Number.isFinite(at)) return () => {};
  let id: ReturnType<typeof setTimeout> | undefined;
  let done = false;
  const stop = () => {
    done = true;
    clearTimeout(id);
    if (typeof document !== "undefined") document.removeEventListener("visibilitychange", check);
    if (typeof window !== "undefined") window.removeEventListener("focus", check);
  };
  function check() {
    if (done) return;
    clearTimeout(id);
    const left = at - Date.now();
    if (left <= 0) return void (stop(), passed());
    id = setTimeout(check, Math.min(left, RECHECK_MS));
  }
  if (typeof document !== "undefined") document.addEventListener("visibilitychange", check);
  if (typeof window !== "undefined") window.addEventListener("focus", check);
  id = setTimeout(check, Math.max(0, Math.min(at - Date.now(), RECHECK_MS)));
  return stop;
}

/** Whether the clock has reached `at`, read as it renders, and re-rendering when it does. */
export function usePassed(at: number): boolean {
  const [, passedOnce] = useState(0);
  useEffect(() => whenPassed(at, () => passedOnce((n) => n + 1)), [at]);
  return Date.now() >= at;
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
