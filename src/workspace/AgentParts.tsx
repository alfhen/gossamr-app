import { useMemo, useState } from "react";
import type { ReactNode } from "react";
import { ModelPicker } from "../components/ModelPicker";
import type { ModelChoice, Run } from "../types";
import { Icon, STATE_ICON } from "./AgentIcons";
import { useDecisionShown } from "./decisionShown";
import { CloneActions } from "./CloneActions";
import { FailureStep } from "./FailureSteps";
import { failureHelp, retryEnabled, type FailureAct } from "./failureHelp";
import { createdFrom, stopControl } from "./runSheetLogic";
import { ownKey } from "./agentKeys";
import { useRuns } from "./runsStore";
import { useWorkstreams } from "./workstreamsStore";
import { PermissionAsk } from "./PermissionAsk";
import { PermissionRequests, useClosingIn } from "./PermissionRequests";
import { openPermissions, permissionsRow } from "./permissionLogic";
import { useStateView } from "./useStateView";
import { permissionRequest, progressText, quietMinutes, quietText, resultHeadline, slotQueue, stoppedText, streamedLine, type Tone } from "./agentsLogic";
import { Button } from "../components/Button";
import { CommitsAs } from "./CommitsAs";
import { runsOnText, useOpensInTerminal, useRunInstance, type RunInstance } from "./runInstance";
import { unclearHint } from "./providerLogic";
import { useModelOptions } from "./useModelOptions";

export const TONE: Record<Tone, { text: string; soft: string; color: string }> = {
  pip: { text: "text-ws-accent", soft: "bg-(--prominent)/12", color: "var(--prominent)" },
  accent: { text: "text-ws-accent", soft: "bg-ws-accent-soft", color: "var(--color-ws-accent)" },
  done: { text: "text-ws-done", soft: "bg-ws-done-soft", color: "var(--color-ws-done)" },
  warn: { text: "text-ws-warn", soft: "bg-ws-warn/15", color: "var(--color-ws-warn)" },
  blocked: { text: "text-ws-blocked", soft: "bg-ws-blocked-soft", color: "var(--color-ws-blocked)" },
  muted: { text: "text-ws-ink3", soft: "bg-ws-hover", color: "var(--color-ws-ink3)" },
};

export function StateChip({ run, now, plain = false }: { run: Run; now: number; plain?: boolean }) {
  const v = useStateView(run, now);
  const t = TONE[v.tone];
  if (plain) {
    return (
      <span data-state={run.state} className="text-xs font-medium whitespace-nowrap text-ws-ink2">
        {v.label}
      </span>
    );
  }
  return (
    <span data-state={run.state} className={`inline-flex items-center gap-1 rounded-full px-2 text-xs leading-[1.6] font-semibold whitespace-nowrap ${t.soft} ${t.text}`}>
      <Icon name={STATE_ICON[v.icon]} className="size-[11px]" />
      {v.label}
    </span>
  );
}

export function Dot({ tone, live }: { tone: Tone; live: boolean }) {
  return <span aria-hidden className={`size-2 shrink-0 rounded-full bg-current ${TONE[tone].text} ${live ? "ws-live" : ""}`} />;
}

/** Its children, only where the run's provider can open its session in Terminal. */
export function TerminalGate({ run, children }: { run: Run; children: ReactNode }) {
  return useOpensInTerminal(run) ? <>{children}</> : null;
}

/** The one way to answer anything from here: Terminal, where the person's own Claude asks. */
export function OpenInTerminal({ run, onOpen, filled = true }: { run: Run; onOpen(): void; filled?: boolean }) {
  return (
    <TerminalGate run={run}>
      <Button
        variant={filled ? "primary" : "plain"}
        size="sm"
        disabled={!run.shortId && !run.harnessSession}
        title={run.shortId || run.harnessSession ? undefined : "There is no session to open yet"}
        onClick={(ev) => (ev.stopPropagation(), onOpen())}
      >
        <Icon name="term" />
        Open in Terminal
      </Button>
    </TerminalGate>
  );
}

/** The states whose body has its own way into Terminal (or a failure's own step). */
const BODY_HAS_TERMINAL: readonly Run["state"][] = ["needsAnswer", "needsPermission", "systemBlocked", "unknown", "failed"];

/** What an agent's row offers beside its state: Open in Terminal where its body has no such button, and Stop, asked once as the run sheet does. */
export function RowActions({ run, now, onAttach, onStop }: { run: Run; now: number; onAttach(): void; onStop(): void }) {
  const [asking, setAsking] = useState(false);
  const stop = stopControl(run);
  const opens = useOpensInTerminal(run);
  const terminal = opens && !BODY_HAS_TERMINAL.includes(run.state) && quietMinutes(run, now) === null;
  if (!terminal && !stop.shown) return null;
  return (
    <>
      {terminal && <OpenInTerminal run={run} onOpen={onAttach} filled={false} />}
      {stop.shown &&
        (asking ? (
          <span
            role="group"
            aria-label={stop.label === "Cancel" ? "Cancel this run" : "Stop this agent"}
            data-esc-local
            onClick={(ev) => ev.stopPropagation()}
            onKeyDown={(ev) => {
              if (ev.key === "Escape") (ev.stopPropagation(), setAsking(false));
              else ownKey(ev);
            }}
            className="inline-flex flex-wrap items-center gap-2 text-sm"
          >
            <span className="text-ws-ink2">{stop.ask ?? "Stop this agent? Its work is kept."}</span>
            <Button variant="danger" size="sm" autoFocus onClick={() => (setAsking(false), onStop())}>
              {stop.yes ?? "Yes, stop"}
            </Button>
            <Button variant="plain" size="sm" onClick={() => setAsking(false)}>
              {stop.label === "Cancel" ? "Keep it" : "Keep going"}
            </Button>
          </span>
        ) : (
          <Button variant="plain" size="sm" destructive disabled={!stop.enabled} title={stop.title} onClick={(ev) => (ev.stopPropagation(), setAsking(true))} onKeyDown={ownKey}>
            <Icon name="stop" />
            {stop.label}
          </Button>
        ))}
    </>
  );
}

/** What the cards and the sheet can do about a failed launch. */
export interface FailureActions {
  act(act: FailureAct): void;
  retry(): void;
  /** The person copied the command to run it in their own terminal. */
  copied(): void;
}

/** Where trusting the run's clone stands: under way, or why Gossamr wouldn't. */
export interface TrustState {
  trusting: boolean;
  refused: string | null;
}

export interface FailureState {
  /** Terminal was opened for this run, or its command copied. */
  opened: boolean;
  trust?: TrustState;
  on: FailureActions;
}

const RETRY_WAITS = "Do the step above first, then retry";

export function FailureNext({ run, failure }: { run: Run; failure: FailureState }) {
  const { trusting = false, refused = null } = failure.trust ?? {};
  const help = failureHelp(run, refused, useRunInstance(run));
  if (!help) return null;
  const ready = retryEnabled(help, failure.opened);
  const next = help.primary && !(help.retryNeedsTerminal && failure.opened);
  const why = `retry-waits-${run.id}`;
  return (
    <div className="grid gap-2">
      <div className="flex flex-wrap items-center gap-2">
        {help.kind === "outsideWorkFolder" && <CloneActions run={run} />}
        {[help.primary, help.secondary].map((step, i) => step && <FailureStep key={step.act} run={run} step={step} primary={i === 0 && !!next} size="sm" trusting={trusting} onAct={failure.on.act} />)}
        {help.retry && (
          <Button variant={ready && !next ? "primary" : "secondary"} size="sm" disabled={!ready} aria-describedby={ready ? undefined : why} onClick={(ev) => (ev.stopPropagation(), failure.on.retry())}>
            <Icon name="retry" />
            Retry
          </Button>
        )}
        {!ready && (
          <span id={why} className="text-xs text-ws-ink2">
            {RETRY_WAITS}
          </span>
        )}
      </div>
      {help.refusal && (
        <p role="status" className="m-0 text-xs text-ws-blocked">
          {help.refusal}
        </p>
      )}
    </div>
  );
}

const clamp = (lines: 2 | 3) => (lines === 2 ? "line-clamp-2" : "line-clamp-3");

/** Every run that can be given a slot, from the live stores, so a run waiting for one is placed in the same line everywhere (`slotQueue`). */
export function useSlotQueue(): readonly Run[] {
  const runs = useRuns((s) => s.runs);
  const workstreams = useWorkstreams((s) => s.list);
  return useMemo(() => slotQueue(runs, workstreams), [runs, workstreams]);
}

/** What a card or row says about the run's state, in the order the person needs it. */
export function RunBody({ run, now, onAttach, failure }: { run: Run; now: number; onAttach(): void; failure: FailureState }) {
  const runs = useSlotQueue();
  const quiet = quietMinutes(run, now);
  const shown = useDecisionShown();
  const instance = useRunInstance(run);
  // A request that closed under the pointer keeps its place until the pointer leaves, so the card below doesn't move up.
  const closing = useClosingIn(run, "card");
  if (openPermissions(run).length || closing) {
    // The one Needs you shows is answered there; the run's others stay here.
    const there = shown.need?.runId === run.id && shown.need.kind === "permission" ? shown.need.requestId : undefined;
    if (!closing && there && openPermissions(run).every((p) => p.id === there)) return <p className="m-0 text-ws-ink2">Asking you in Needs you, in the open workstream.</p>;
    return (
      <div className="grid gap-2 rounded-lg border border-ws-sep bg-ws-win px-2.5 py-2">
        {there && <p className="m-0 text-sm text-ws-ink2">One more is open in Needs you.</p>}
        <PermissionRequests run={run} size="sm" except={there} where="card" />
      </div>
    );
  }
  switch (run.state) {
    case "needsPermission":
      // Asked once: the open workstream's Needs you holds the buttons, so the card does not repeat them (nor take the keyboard when they are pressed).
      if (shown.need?.runId === run.id && shown.need.kind === "permission") return <p className="m-0 text-ws-ink2">Asking you in Needs you, in the open workstream.</p>;
      return (
        <div className="grid gap-2 rounded-lg border border-ws-sep bg-ws-win px-2.5 py-2">
          <PermissionAsk run={run} onAttach={onAttach} />
        </div>
      );
    case "needsAnswer":
      return (
        <div className="grid gap-2 rounded-lg border border-ws-sep bg-ws-win px-2.5 py-2">
          <q className={`${clamp(3)} [quotes:none] text-ws-ink`}>{run.needs?.trim() || "It is waiting for you"}</q>
          {run.handedOver && <p className="m-0 text-xs text-ws-ink2">Handed over to Terminal</p>}
          <div className="flex flex-wrap items-center gap-2">
            <OpenInTerminal run={run} onOpen={onAttach} />
          </div>
        </div>
      );
    case "systemBlocked":
      return (
        <div className="grid gap-2 rounded-lg border border-ws-sep bg-ws-win px-2.5 py-2">
          <p className="m-0 font-semibold text-ws-ink">{instance.name} needs you to sign in</p>
          {instance.signIn && <SignInCommand command={instance.signIn} />}
          <div className="flex flex-wrap items-center gap-2">
            <OpenInTerminal run={run} onOpen={onAttach} />
          </div>
        </div>
      );
    case "unknown":
      return (
        <div className="grid gap-2">
          <p className="m-0 text-ws-ink2">{run.needs?.trim() || run.lastDetail?.trim() || unclearHint(instance)}</p>
          <div className="flex flex-wrap items-center gap-2">
            <OpenInTerminal run={run} onOpen={onAttach} filled={false} />
          </div>
        </div>
      );
    case "failed": {
      const help = failureHelp(run, failure.trust?.refused ?? null, instance);
      const offersTrust = [help?.primary, help?.secondary].some((step) => step?.act === "trust");
      return (
        <div className="grid gap-2">
          <p className="m-0 flex items-start gap-1.5 text-ws-blocked">
            <Icon name="alert" className="mt-0.5 size-3.5" />
            <span className={`${clamp(3)} min-w-0 [overflow-wrap:anywhere]`}>{help?.summary ?? (run.error?.trim() || "It didn't start")}</span>
          </p>
          {offersTrust && <p data-trust-detail className="m-0 text-xs text-ws-ink2">{help?.detail}</p>}
          {help && <FailureNext run={run} failure={failure} />}
        </div>
      );
    }
    case "done":
      return (
        <>
          <p className={`${clamp(2)} m-0 min-w-0 text-ws-ink2 [overflow-wrap:anywhere]`}>{createdFrom(run) ?? resultHeadline(run.summary ?? run.result) ?? "Finished"}</p>
          {run.handedOver && <p className="m-0 text-xs text-ws-ink2">Handed over to Terminal</p>}
        </>
      );
    case "stopped":
      return (
        <p className={`${clamp(2)} m-0 min-w-0 text-ws-ink3`}>{stoppedText(run)}</p>
      );
    default: {
      return (
        <div className="grid gap-2">
          {quiet !== null && (
            <p className="m-0 flex items-center gap-1.5 font-semibold text-ws-warn">
              <Icon name="clock" className="size-3.5" />
              {quietText(quiet)}
            </p>
          )}
          <p data-slot-wait={run.slotWaitSince ? "" : undefined} className={`${clamp(2)} m-0 min-w-0 text-ws-ink2 [overflow-wrap:anywhere]`}>
            <Progress run={run} runs={runs} />
          </p>
          <RunsOnLine run={run} />
          <CommitsAs run={run} />
          {quiet !== null && (
            <div className="flex flex-wrap items-center gap-2">
              <OpenInTerminal run={run} onOpen={onAttach} filled={false} />
            </div>
          )}
        </div>
      );
    }
  }
}

/** What a working run is doing: the last line of the block its agent is writing as it streams, else its last update. */
function Progress({ run, runs }: { run: Run; runs?: readonly Run[] }) {
  const streamed = useRuns((s) => (run.state === "working" && !s.live[run.id]?.ended ? s.live[run.id]?.text : undefined));
  return <>{(streamed && streamedLine(streamed)) || progressText(run, runs)}</>;
}

/** `rowText` as an element, placing a run waiting for a slot in line among every run (`useSlotQueue`). */
export function RowText({ run, now }: { run: Run; now: number }) {
  return <>{rowText(run, now, useSlotQueue(), useRunInstance(run))}</>;
}

/** The single line a list row shows after the state chip; `runs` places a run waiting for a slot in line. */
export function rowText(run: Run, now: number, runs?: readonly Run[], instance: RunInstance | null = null): string {
  const quiet = quietMinutes(run, now);
  if (openPermissions(run).length) return permissionsRow(openPermissions(run));
  switch (run.state) {
    case "needsPermission":
      return permissionRequest(run.needs)?.command ?? "Waiting for permission";
    case "needsAnswer":
      return run.needs?.trim() || "It is waiting for you";
    case "systemBlocked":
      return "Claude needs you to sign in";
    case "unknown":
      return unclearHint(instance ?? { driver: "claude" });
    case "failed":
      return failureHelp(run, null, instance)?.summary ?? (run.error?.trim() || "It didn't start");
    case "done":
      return createdFrom(run) ?? resultHeadline(run.summary ?? run.result) ?? "Finished";
    case "stopped":
      return stoppedText(run);
    default:
      return quiet !== null ? `${quietText(quiet)}. ${progressText(run, runs)}` : progressText(run, runs);
  }
}

/** The command that signs a run's login in, for someone who would rather use their own terminal. */
export function SignInCommand({ command }: { command: string }) {
  return (
    <p className="m-0 text-sm text-ws-ink2">
      Or run <code className="selectable font-mono [overflow-wrap:anywhere]">{command}</code>.
    </p>
  );
}

/** Where a run runs, with Change while it is queued. The picker stops its clicks and keys so they don't open the card. */
export function RunsOnView({ text, picker }: { text: string; picker?: ReactNode }) {
  return (
    <div data-runs-on className="m-0 flex min-w-0 flex-wrap items-center gap-x-1.5 text-sm text-ws-ink3">
      <span className="selectable min-w-0 [overflow-wrap:anywhere]">{text}</span>
      {picker && (
        <span className="shrink-0" onClick={(ev) => ev.stopPropagation()} onKeyDown={ownKey}>
          {picker}
        </span>
      )}
    </div>
  );
}

export function RunsOnLine({ run }: { run: Run }) {
  const text = runsOnText(run, useRunInstance(run));
  if (!text) return null;
  return <RunsOnView text={text} picker={run.state === "queued" ? <ChangeRunsOn run={run} /> : undefined} />;
}

function ChangeRunsOn({ run }: { run: Run }) {
  const { instances, models, backend, read } = useModelOptions("agents");
  if (!backend || !run.runsOn) return null;
  return (
    <ModelPicker
      instances={instances}
      models={models}
      value={run.runsOn}
      onChange={(choice: ModelChoice) => void useRuns.getState().setModel(run.id, choice)}
      onAddModel={async (instanceId, model) => {
        const listed = await backend.providerAddModel(instanceId, model);
        await read();
        return listed;
      }}
      name="Runs on"
      action="Change"
      title="Choose the Claude and model for this run"
    />
  );
}
