import type { KeyboardEvent } from "react";
import { HoldCardHeight } from "./PermissionRequests";
import { archiveControl } from "../lib/archiveRuns";
import { roleLabel } from "../lib/roles";
import type { ReviewView, Run } from "../types";
import { Icon } from "./AgentIcons";
import { Dot, RowActions, RunBody, StateChip, type FailureState } from "./AgentParts";
import { ownKey } from "./agentKeys";
import { ageSince, ageText, branchOf, formatTokens, repoName, runTitle } from "./agentsLogic";
import { useStateView } from "./useStateView";
import { runRef } from "../lib/runNames";
import { shownKey, wholeKey } from "../lib/shownKey";
import { verdictChip, verdictText } from "./runSheetLogic";
import { Button } from "../components/Button";

export const agentId = (id: string) => `agent-${id}`;

export interface AgentItemProps {
  run: Run;
  now: number;
  selected: boolean;
  position: number;
  total: number;
  /** The ticket's title when it is cached. */
  ticketTitle: string | null;
  /** The run's short name in its workstream (`R1`), when it is shown grouped by workstream. */
  label?: string;
  onOpen(): void;
  onAttach(): void;
  onStop?(): void;
  /** Present on a finished run that has something to post. */
  onDraftComment?(): void;
  /** Present on a finished plan run that can be built from. */
  onBuildFromPlan?(): void;
  /** Present on a run that is over: takes it out of Agents and Needs you. */
  onArchive?(): void;
  /** Present on a finished build that opened a pull request that can be reviewed. */
  onReviewThis?(): void;
  /** A comment draft from this run is waiting. */
  draftReady?: boolean;
  /** A breakdown into subtasks from this run is waiting; opening it shows the ticket's drafts. */
  breakdownReady?: boolean;
  onOpenDraft?(): void;
  /** Opens the breakdown draft itself, apart from the comment or ticket draft. */
  onOpenBreakdown?(): void;
  /** A description update that adds this plan to its ticket is waiting as a draft. */
  descriptionReady?: boolean;
  onOpenDescription?(): void;
  /** A finished review's verdict; null when it gave none, absent while unread or for any other run. */
  review?: ReviewView | null;
  failure: FailureState;
  /** Present while the run is one of the things in Needs you: pressing it opens that need's decision at the top of the view. */
  onOpenNeed?(): void;
  /** What a key pressed on the card waits for Enter to do ("↵ allow this once in Terminal · any other key cancels"), while one does. */
  asking?: string;
}

/** The line a card or row shows while a key waits for Enter. */
export function KeyAsking({ text }: { text?: string }) {
  if (!text) return null;
  return (
    <span data-needs-asking role="status" className="min-w-0 text-xs font-semibold text-ws-pip [overflow-wrap:anywhere]">
      {text}
    </span>
  );
}

/** The pill on a run that is in Needs you; pressing it opens the need rather than the run. */
export function InNeedsYou({ onOpen }: { onOpen(): void }) {
  return (
    <Button variant="plain" pip size="sm" className="shrink-0" data-in-needs-you onClick={(ev) => (ev.stopPropagation(), onOpen())} onKeyDown={(ev) => ev.key === "Enter" && ev.stopPropagation()} title="This run is in Needs you. Open its decision at the top.">
      In Needs you
    </Button>
  );
}

/** A finished review's verdict in a chip: "Blocking · 2" or "Pass". */
export function VerdictChip({ review }: { review: ReviewView }) {
  const blocking = review.verdict === "blocking";
  return (
    <span
      data-verdict={review.verdict}
      data-blocking-count={review.blocking}
      title={`The reviewer's verdict: ${verdictText(review)}`}
      className={`inline-flex shrink-0 items-center rounded-full px-2 text-xs leading-[1.6] font-semibold whitespace-nowrap ${blocking ? "bg-ws-blocked-soft text-ws-blocked" : "bg-ws-done-soft text-ws-done"}`}
    >
      {verdictChip(review)}
    </span>
  );
}

export const ticketLabel = (run: Run) => (run.item ? shownKey(run.item) : null);

export function onActivate(open: () => void) {
  return (ev: KeyboardEvent) => {
    if (ev.target !== ev.currentTarget || ev.key !== "Enter") return;
    ev.preventDefault();
    open();
  };
}

/** The part of the run's id the composer's commands take (`/stop 3f9a12bc`), shown wherever the run is. */
export function RunRef({ run, className = "" }: { run: Run; className?: string }) {
  const ref = runRef(run);
  return (
    <span data-run-ref={ref} title="This run's id" className={`font-mono text-xs text-ws-ink3 ${className}`}>
      {ref}
    </span>
  );
}

/** The short name of a run in its workstream, before the rest of its heading. */
export function RunLabel({ label }: { label?: string }) {
  if (!label) return null;
  const n = /^R(\d+)$/.exec(label)?.[1];
  return (
    <span data-run-label={label} title={n ? `Run ${n} in this workstream` : undefined} className="shrink-0 rounded bg-ws-pip-soft px-1 font-mono text-xs font-semibold text-ws-pip">
      {label}
    </span>
  );
}

/** The run's role, as a plain label. */
export function RoleChip({ role }: { role: string }) {
  return (
    <span data-role={role} className="shrink-0 text-xs font-medium text-ws-ink2">
      {roleLabel(role)}
    </span>
  );
}

export function AgentCard({ run, now, selected, position, total, ticketTitle, label, onOpen, onAttach, onStop, onDraftComment, onBuildFromPlan, onReviewThis, onArchive, draftReady, breakdownReady, onOpenDraft, onOpenBreakdown, descriptionReady, onOpenDescription, review, failure, onOpenNeed, asking }: AgentItemProps) {
  const view = useStateView(run, now);
  const title = runTitle(run, ticketTitle);
  const tokens = formatTokens(run.tokens);
  return (
    <article
      id={agentId(run.id)}
      data-run-id={run.id}
      data-state={run.state}
      tabIndex={0}
      aria-label={`${title}${run.item && !ticketTitle?.trim() && wholeKey(run.item) ? ` (${wholeKey(run.item)})` : ""}, ${view.label}`}
      aria-posinset={position}
      aria-setsize={total}
      aria-current={selected ? "true" : undefined}
      onClick={onOpen}
      // While a key of the Agents list waits for Enter, Enter is that key's (the window's handler does it), not "open".
      onKeyDown={asking ? undefined : onActivate(onOpen)}
      className={`ws-agent-card relative grid cursor-pointer content-start gap-1.5 border-b border-ws-sep py-3 pr-2 pl-6 outline-offset-[-2px] ${selected ? "bg-ws-accent-soft" : "hover:bg-ws-hover"}`}
    >
      <HoldCardHeight run={run} />
      <span className="absolute top-[17px] left-2 flex">
        <Dot tone={view.tone} live={view.live} />
      </span>
      <div className="flex min-w-0 items-center gap-2">
        <RunLabel label={label} />
        <RoleChip role={run.spec.role} />
        {run.item && <span title={wholeKey(run.item)} className="font-mono text-sm font-semibold text-ws-ink2">{ticketLabel(run)}</span>}
        <span className="ml-auto flex shrink-0 items-center gap-1">
          {review && <VerdictChip review={review} />}
          {onOpenNeed && <InNeedsYou onOpen={onOpenNeed} />}
          <StateChip run={run} now={now} plain />
        </span>
      </div>
      <h3 className="m-0 line-clamp-2 text-[13.5px] leading-[1.3] font-semibold text-balance [overflow-wrap:anywhere]">{title}</h3>
      <p className="m-0 flex min-w-0 items-center gap-1.5 font-mono text-xs text-ws-ink3" title={`${run.spec.repo} on ${branchOf(run)}`}>
        <Icon name="branch" className="size-3" />
        <span className="min-w-0 truncate">
          {repoName(run.spec.repo)} · {branchOf(run)}
        </span>
        <RunRef run={run} className="ml-auto shrink-0" />
      </p>
      <KeyAsking text={asking} />
      <RunBody run={run} now={now} onAttach={onAttach} failure={failure} />
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        {onStop && <RowActions run={run} now={now} onAttach={onAttach} onStop={onStop} />}
        {draftReady && onOpenDraft ? (
          <Button
            variant="pip"
            size="sm"
            onClick={(ev) => (ev.stopPropagation(), onOpenDraft())}
            onKeyDown={ownKey}
            title="Open the comment draft."
          >
            Draft ready
          </Button>
        ) : (
          onDraftComment && (
            <Button
              variant="plain"
              pip
              size="sm"
              onClick={(ev) => (ev.stopPropagation(), onDraftComment())}
              onKeyDown={ownKey}
              title="Makes a comment draft."
              aria-label={`Draft comment on ${ticketLabel(run) ?? title}`}
            >
              Draft comment
            </Button>
          )
        )}
        {onBuildFromPlan && (
          <Button
            variant="plain"
            pip
            size="sm"
            onClick={(ev) => (ev.stopPropagation(), onBuildFromPlan())}
            onKeyDown={ownKey}
            title="Asks Pip to start a build from this plan"
          >
            Ask Pip to build
          </Button>
        )}
        {onReviewThis && (
          <Button
            variant="plain"
            pip
            size="sm"
            onClick={(ev) => (ev.stopPropagation(), onReviewThis())}
            onKeyDown={ownKey}
            title="Asks Pip to review this build's pull request"
          >
            Ask Pip to review
          </Button>
        )}
        {descriptionReady && onOpenDescription && (
          <Button
            variant="pip"
            size="sm"
            onClick={(ev) => (ev.stopPropagation(), onOpenDescription())}
            onKeyDown={ownKey}
            title="The description draft with this plan added."
          >
            Description update ready
          </Button>
        )}
        {breakdownReady && onOpenBreakdown && (
          <Button
            variant="pip"
            size="sm"
            onClick={(ev) => (ev.stopPropagation(), onOpenBreakdown())}
            onKeyDown={ownKey}
            title="The subtasks draft."
          >
            Breakdown proposed
          </Button>
        )}
        {tokens && <span className="text-sm text-ws-ink3 tabular-nums">{tokens}</span>}
        {onArchive && (
          <Button variant="plain" size="sm" data-archive onClick={(ev) => (ev.stopPropagation(), onArchive())} onKeyDown={ownKey} title={archiveControl(run).title}>
            Archive
          </Button>
        )}
        <time dateTime={ageSince(run)} className="ml-auto text-sm text-ws-ink3 tabular-nums" title={run.endedAt ? "Ended" : "Started"}>
          {ageText(run, now)}
        </time>
      </div>
    </article>
  );
}
