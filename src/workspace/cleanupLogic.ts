import type { CodeChange, ConnectionInfo, Run } from "../types";
import { DEFAULT_INSTANCE, instanceOf } from "./providerLogic";

export const STALE_DAYS = 14;
const DAY = 86_400_000;

/** How many earlier sessions of the run are still to be let go by a clean-up. */
export const leftoverSessions = (run: Pick<Run, "earlierSessions">) => (run.earlierSessions ?? []).filter((s) => !s.removed).length;

/**
 * A run that is over, has a session to remove, and still has its worktree or an earlier session that was kept. A run on
 * the harness is offered while its worktree is there, handed over or not, as `cleanup::cleanable` in Rust offers it once
 * Terminal no longer works in it: the page can't see the folder, so Clean up says in its own words what is in the way.
 */
export const cleanable = (run: Pick<Run, "state" | "shortId" | "worktreeRemovedAt" | "earlierSessions"> & Partial<Pick<Run, "harnessSession">>) =>
  ["done", "failed", "stopped"].includes(run.state) && (run.harnessSession ? !run.worktreeRemovedAt : !!run.shortId && (!run.worktreeRemovedAt || leftoverSessions(run) > 0));

const endedAt = (run: Pick<Run, "endedAt" | "lastProgressAt">) => Date.parse(run.endedAt ?? run.lastProgressAt);

/** Why cleaning this run up is worth offering, or null when it is not: its pull request is settled, or it is old. */
export function cleanupReason(run: Pick<Run, "state" | "shortId" | "worktreeRemovedAt" | "earlierSessions" | "endedAt" | "lastProgressAt"> & Partial<Pick<Run, "failure" | "harnessSession">>, now: number, known: { change: Pick<CodeChange, "state"> | null }): string | null {
  // Its failure already offers Clean up, so the sheet doesn't offer it twice.
  if (!cleanable(run) || run.failure?.type === "interrupted") return null;
  if (known.change?.state === "merged" || known.change?.state === "closed") return `Its pull request is ${known.change.state}.`;
  if (now - endedAt(run) > STALE_DAYS * DAY) return `It ended more than ${STALE_DAYS} days ago.`;
  return null;
}

export interface BulkCleanup {
  runs: Run[];
  reason: string;
}

/** The finished runs to offer cleaning up together, when any of them is old. */
export function bulkCleanup(runs: readonly Run[], now: number): BulkCleanup | null {
  const finished = runs.filter(cleanable);
  const old = finished.some((r) => now - endedAt(r) > STALE_DAYS * DAY);
  return old ? { runs: finished, reason: `Some ended more than ${STALE_DAYS} days ago.` } : null;
}

/** What "Clean up finished runs" did, in a sentence. */
export function cleanupReport(removed: number, refused: readonly string[]): string {
  const done = `Removed ${removed} ${removed === 1 ? "worktree" : "worktrees"}.`;
  if (!refused.length) return done;
  return `${done} ${refused.length} kept: ${refused[0]}`;
}

/** The login a run's session is left in when its worktree goes; null once that login is removed, or while the logins can't be read. */
export function loginLeftIn(run: Pick<Run, "runsOn">, connections: readonly ConnectionInfo[]): string | null {
  const instanceId = run.runsOn?.instanceId ?? DEFAULT_INSTANCE;
  const listed = connections.some((c) => c.kind === "provider" && c.instanceId === instanceId);
  return listed || !run.runsOn ? instanceOf(connections, instanceId).name : null;
}
