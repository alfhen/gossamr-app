import type { Run } from "../types";
import { useWorkspace } from "../workspaceStore";
import { leftUnfinished, runApproved, stateView, type StateView } from "./agentsLogic";
import { useRuns } from "./runsStore";

type Shown = Pick<Run, "id" | "state" | "lastProgressAt" | "slotWaitSince"> & Partial<Pick<Run, "endedAt" | "looseEnds" | "handedOver" | "worktreeRemovedAt" | "backgroundHeld" | "queueReason">> & { spec: Pick<Run["spec"], "role"> };

/**
 * `stateView` of a run as the drafts and Needs you stand: a done run whose main draft was applied reads "Approved", not
 * "Ready to review", and one that left loose ends you haven't dismissed reads what it left.
 */
export function useStateView(run: Shown, now: number): StateView {
  const approved = useWorkspace((s) => run.state === "done" && runApproved(run, Object.values(s.proposals)));
  const unfinished = useRuns((s) => leftUnfinished(run, s.dismissed, now));
  return stateView(run, now, approved, unfinished);
}
