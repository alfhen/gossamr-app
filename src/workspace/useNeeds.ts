import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { atTicket, needs as buildNeeds, type Need, type TicketRef } from "../lib/needs";
import { useWorkspace } from "../workspaceStore";
import { lastPausedAt } from "./workViewLogic";
import { useRuns } from "./runsStore";
import { useWorkstreams } from "./workstreamsStore";
import { nextLimitReset } from "./failureHelp";

/**
 * When each paused open workstream was last paused, read from its audit once per pause, so a pause ranks in the list by when
 * it happened rather than by when the workstream opened. Only reads.
 */
let lastRead: Record<string, string> = {};

/** The pause times last read, shared so Pip is told the same order and top need as the list shows. */
export const lastReadPausedTimes = () => lastRead;
export const setLastReadPausedTimes = (times: Record<string, string>) => void (lastRead = times);

function usePausedTimes(): Record<string, string> {
  const backend = useWorkstreams((s) => s.backend);
  const pauses = useWorkstreams((s) =>
    s.list
      .filter((v) => v.workstream.closedAt === null && v.workstream.pausedReason)
      .map((v) => `${v.workstream.id}\n${v.workstream.pausedReason}`)
      .join("\t"),
  );
  const [times, setTimes] = useState<Record<string, string>>({});
  useEffect(() => {
    if (!backend || !pauses) return;
    let live = true;
    const ids = pauses.split("\t").map((h) => h.split("\n")[0]);
    void Promise.all(ids.map((id) => backend.workstreamsEvents(id).then((events) => [id, lastPausedAt(events)] as const, () => [id, null] as const))).then((read) => {
      if (!live) return;
      const next = Object.fromEntries(read.filter((r): r is readonly [string, string] => r[1] !== null));
      setLastReadPausedTimes(next);
      setTimes(next);
    });
    return () => {
      live = false;
    };
  }, [backend, pauses]);
  return times;
}

/** setTimeout's longest delay; a later reset is waited for in steps. */
const LONGEST_TIMEOUT_MS = 2 ** 31 - 1;

/**
 * How many usage-limit resets have passed while the page watched, kept by one timer to the soonest reset still to come
 * among the runs, so every list of needs that says "It resets at" reads again then.
 */
const resets = (() => {
  let passed = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let unwatch: (() => void) | undefined;
  const listeners = new Set<() => void>();
  const schedule = () => {
    clearTimeout(timer);
    const { runs, archived } = useRuns.getState();
    const next = nextLimitReset([...runs, ...archived]);
    if (next === null) return;
    timer = setTimeout(
      () => {
        passed++;
        listeners.forEach((l) => l());
        schedule();
      },
      Math.min(Math.max(0, next - Date.now()) + 50, LONGEST_TIMEOUT_MS),
    );
  };
  return {
    subscribe(listener: () => void) {
      listeners.add(listener);
      if (listeners.size === 1) {
        unwatch = useRuns.subscribe((s, before) => (s.runs !== before.runs || s.archived !== before.archived) && schedule());
        schedule();
      }
      return () => {
        listeners.delete(listener);
        if (listeners.size) return;
        unwatch?.();
        clearTimeout(timer);
      };
    },
    passed: () => passed,
  };
})();

/**
 * Everything waiting on the person across the workstreams and General, highest rank first, kept current from the live
 * stores: `needs` (src/lib/needs.ts) over what they hold. Its length is the one count every screen gives.
 */
export function useNeedsYou(): Need[] {
  const workstreams = useWorkstreams((s) => s.list);
  const active = useRuns((s) => s.runs);
  const archived = useRuns((s) => s.archived);
  const runs = useMemo(() => [...active, ...archived], [active, archived]);
  const dismissed = useRuns((s) => s.dismissed);
  const proposals = useWorkspace((s) => s.proposals);
  const items = useWorkspace((s) => s.items);
  const peeked = useWorkspace((s) => s.peeked);
  const connections = useWorkspace((s) => s.connections);
  const waves = useWorkstreams((s) => s.waves);
  const pausedAt = usePausedTimes();
  const reset = useSyncExternalStore(resets.subscribe, resets.passed, resets.passed);
  return useMemo(
    () => buildNeeds({ workstreams, runs, proposals: Object.values(proposals), dismissed, pausedAt, titleOf: titlesOf(items, peeked), connections, waves }),
    // `reset` is read by buildNeeds through the clock: a need whose limit just reset words itself again.
    [workstreams, runs, proposals, dismissed, pausedAt, items, peeked, connections, waves, reset],
  );
}

/** A ticket's title by its connection and key; one peeked from outside the watched projects has its title in the peek. */
export function titlesOf(items: ReturnType<typeof useWorkspace.getState>["items"], peeked: ReturnType<typeof useWorkspace.getState>["peeked"]) {
  const titles = new Map([...Object.values(peeked).map((p) => [atTicket(p.item.item), p.item.title] as const), ...Object.values(items).map((i) => [atTicket(i.item), i.title] as const)]);
  return (ref: TicketRef) => titles.get(atTicket(ref));
}

/** What needs the person right now, read from the stores when asked rather than kept current: for what Pip is told of the screen. */
export function currentNeeds(): Need[] {
  const ws = useWorkspace.getState();
  const runs = useRuns.getState();
  const { list, waves } = useWorkstreams.getState();
  return buildNeeds({ workstreams: list, runs: [...runs.runs, ...runs.archived], proposals: Object.values(ws.proposals), dismissed: runs.dismissed, pausedAt: lastRead, titleOf: titlesOf(ws.items, ws.peeked), connections: ws.connections, waves });
}

/** "1 thing needs you", "3 things need you": the one count, in the words the rail badge and the launcher say it. */
export const needsYouText = (n: number) => `${n} ${n === 1 ? "thing needs" : "things need"} you`;

