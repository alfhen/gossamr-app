import { useMemo, type ReactNode } from "react";
import { needsIn } from "../lib/needs";
import type { WorkstreamView } from "../types";
import { StatusPill, WaitingForPr, useWorkstreamStatus } from "./StatusPill";
import { DecisionShownContext, decisionShown } from "./decisionShown";
import { groupId } from "./needsActions";
import { useNeedsYou } from "./useNeeds";
import { useWorkView } from "./workViewStore";
import { useWorkstreams } from "./workstreamsStore";
import { Button } from "../components/Button";
import { shownKeyOf, wholeKeyOf } from "../lib/shownKey";

/** The ticket's key comes first on its own, so the title loses it when it starts with it, as a workstream's title does. A
 * title that is only the key reads as the key is shown. */
export function rowTitle(ws: Pick<WorkstreamView["workstream"], "itemKey" | "title">): string {
  const key = ws.itemKey;
  return key && ws.title.startsWith(key) ? ws.title.slice(key.length).trim() || shownKeyOf(key) : ws.title;
}

/**
 * Wraps what shows a workstream or a decision so that the one open in a workstream's Needs you is not shown a second time (the
 * timeline, the step rail, the controls).
 */
export function DecisionScope({ children }: { children: ReactNode }) {
  const needs = useNeedsYou();
  const deciding = useWorkView((s) => s.deciding);
  const open = useWorkView((s) => s.selected);
  // Only while its workstream's detail, which holds the decision, is open.
  const decided = useMemo(() => {
    const need = needs.find((n) => n.key === deciding);
    return decisionShown(need && groupId(need.workstreamId) === open ? need : null);
  }, [needs, deciding, open]);
  return (
    <DecisionShownContext.Provider value={decided}>{children}</DecisionShownContext.Provider>
  );
}

/** "1 needs you", "3 need you"; nothing when nothing does. */
export function NeedsBadge({ count, total }: { count: number; total: number }) {
  if (!count) return null;
  return (
    <span data-needs-you-badge title={`${count} of the ${total} in Needs you ${count === 1 ? "is" : "are"} here`} className="inline-flex shrink-0 items-center gap-1.5 text-xs text-ws-ink2">
      <i className="grid h-4 min-w-4 place-items-center rounded-full bg-(--prominent) px-1 text-[10px] leading-none font-semibold text-white not-italic tabular-nums">{count}</i>{" "}
      {count === 1 ? "needs" : "need"} you
    </span>
  );
}

/** What a workstream's heading in the Agents list adds: where it stands (the status word and its one short detail) and how much of Needs you is in it. */
export function WorkstreamHeadExtras({ view }: { view: WorkstreamView }) {
  const status = useWorkstreamStatus(view);
  const needs = useNeedsYou();
  const mine = needsIn(needs, view.workstream.id);
  return (
    <>
      <StatusPill status={status} detail />
      <WaitingForPr view={view} status={status} />
      <NeedsBadge count={mine} total={needs.length} />
    </>
  );
}

/** What the list says before there is any workstream: what one is, in a line. */
export const NO_WORKSTREAMS = "No workstreams yet. Ask Pip about a ticket to start one.";

/** "Show closed", the way to the workstreams the list doesn't show. */
export function WorkstreamTools({ showClosed, onShowClosed }: { showClosed: boolean; onShowClosed(on: boolean): void }) {
  return (
    <Button variant="plain" size="sm" data-show-closed aria-pressed={showClosed} onClick={() => onShowClosed(!showClosed)}>
      {showClosed ? "Hide closed" : "Show closed"}
    </Button>
  );
}

/** The closed workstreams, read-only, each with a Reopen the backend refuses while the ticket has another open workstream. */
export function ClosedWorkstreams({ closed, open }: { closed: readonly WorkstreamView[]; open: readonly WorkstreamView[] }) {
  return (
    <section aria-label="Closed workstreams" data-closed-workstreams className="grid gap-2">
      <h3 className="m-0 text-sm font-semibold text-ws-ink2">Closed workstreams</h3>
      <ul className="m-0 grid list-none gap-0.5 p-0">
        {closed.map((v) => {
          const key = v.workstream.itemKey;
          // The backend refuses a reopen while the ticket has another open workstream: say so instead of pressing a button that does nothing.
          const blocked = key ? open.some((o) => o.workstream.itemKey === key && o.workstream.connectionId === v.workstream.connectionId) : false;
          return (
            <li key={v.workstream.id} data-closed-workstream={v.workstream.id} className="grid gap-0.5 px-2.5 py-1 text-sm text-ws-ink3">
              <span className="flex min-w-0 gap-1.5">
                {key && (
                  <b title={wholeKeyOf(key)} className="shrink-0 font-mono font-semibold">
                    {shownKeyOf(key)}
                  </b>
                )}
                {(!key || rowTitle(v.workstream) !== shownKeyOf(key)) && <span className="min-w-0 truncate">{rowTitle(v.workstream)}</span>}
              </span>
              <span className="flex flex-wrap items-baseline gap-x-2 text-xs">
                Closed
                <Button
                  variant="quiet"
                  size="sm"
                  data-reopen-workstream={v.workstream.id}
                  aria-label={`Reopen ${key ? shownKeyOf(key) : rowTitle(v.workstream)}`}
                  aria-disabled={blocked || undefined}
                  aria-describedby={blocked ? `reopen-blocked-${v.workstream.id}` : undefined}
                  onClick={() => !blocked && void useWorkstreams.getState().reopen(v.workstream.id)}
                  className={blocked ? "cursor-not-allowed text-ws-ink3" : ""}
                >
                  Reopen
                </Button>
                {blocked && (
                  <span id={`reopen-blocked-${v.workstream.id}`} data-reopen-blocked>
                    {shownKeyOf(key!)} already has an open workstream
                  </span>
                )}
              </span>
            </li>
          );
        })}
        {closed.length === 0 && <li className="px-2.5 py-1 text-sm text-ws-ink3">No closed workstreams.</li>}
      </ul>
    </section>
  );
}

