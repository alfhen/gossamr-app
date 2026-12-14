import { useState } from "react";
import { Button } from "../components/Button";
import { mergeable, type Need } from "../lib/needs";
import { WAVE_BASE_NOT_YET, waveGuarded } from "../lib/waveBase";
import type { PrLanding, Run, Wave, WaveAction, WaveCall, WaveState } from "../types";
import { openNeed } from "./needsActions";
import { useRuns } from "./runsStore";
import { useNeedsYou } from "./useNeeds";
import { useWorkstreams } from "./workstreamsStore";

const STATE: Record<WaveState, string> = {
  proposed: "Pip proposes it",
  declined: "Declined",
  running: "Running",
  interrupted: "Cut short",
  stopped: "Stopped",
  blocked: "Blocked",
  done: "Done",
  failed: "Failed",
};

/** What you can do to a wave in each state: only you start, decline or resume one. */
const ACTIONS: Partial<Record<WaveState, [WaveAction, string][]>> = {
  proposed: [
    ["start", "Start wave"],
    ["decline", "Decline"],
  ],
  interrupted: [["resume", "Resume wave"]],
  blocked: [["resume", "Resume wave"]],
};

/**
 * A wave with a base can't be started yet (`WAVE_BASE_NOT_YET`), so it is offered no Start. A blocked wave on the host has
 * ended. A wave on the host can be stopped for good while it runs or can be resumed, and one that failed can be resumed.
 */
export function actionsOf(w: Wave): [WaveAction, string][] | undefined {
  if (w.prep && w.state === "blocked") return undefined;
  if (w.prep && w.state === "running") return [["stop", "Stop wave"]];
  if (w.prep && w.state === "failed") return w.resumable ? [["resume", "Resume wave"], ["stop", "Stop wave"]] : undefined;
  if (w.prep && w.state === "interrupted") return [["resume", "Resume wave"], ["stop", "Stop wave"]];
  const all = ACTIONS[w.state];
  return w.base ? all?.filter(([action]) => action !== "start") : all;
}

/** What a cut wave on the host leaves you: agents that may still run, unwatched, and steps that may have written. */
export function cutText(w: Wave): string {
  if (!w.prep) return "Nothing is sent to its agent until you resume it. Resume picks the wave up where it stopped.";
  return `Interrupted. Its agents may still be running, and nothing watches or answers them until you resume it. Resume picks the wave up where it stopped.${unsureText(w)}${forgetText(w)}`;
}

/** The steps that started and did not end, which may have written and which Resume runs again. */
export function unsureText(w: Pick<Wave, "unsure">): string {
  return w.unsure.length ? ` These steps may have written to GitHub before it stopped: ${w.unsure.join(", ")}. Check them there: Resume runs them again.` : "";
}

/** A role without its plugin's name: `agent-pr-pipeline:reviewer` reads `reviewer`. */
const roleName = (role: string) => role.slice(role.indexOf(":") + 1);

/** What a call is and where it runs, in a line: "Review (reviewer), on Codex, Work". */
export function callText(c: WaveCall): string {
  const what = c.label && c.role ? `${c.label} (${roleName(c.role)})` : (c.label ?? (c.role ? roleName(c.role) : c.key));
  if (c.kind !== "agent") return `${what}, a step`;
  return [what, c.provider && `on ${c.provider}`, c.login].filter(Boolean).join(", ");
}

const LIMITS = "Its provider can't hold it to its role's tools, so it works in a worktree of its own.";

/** Where a call stands: one that didn't end runs only while its wave does. */
export function callState(c: Pick<WaveCall, "ended">, wave: WaveState): string {
  if (c.ended) return "ended";
  if (wave === "running") return "running";
  return wave === "stopped" ? "stopped" : "didn't end";
}

/** What a call's agent can do from the wave: open while it is on Agents, restore once archived, nothing once deleted. */
export function callAgent(runId: string | null | undefined, runs: readonly Pick<Run, "id">[], archived: readonly Pick<Run, "id">[]): "open" | "restore" | null {
  if (!runId) return null;
  if (runs.some((r) => r.id === runId)) return "open";
  return archived.some((r) => r.id === runId) ? "restore" : null;
}

/** Each call of a wave on the host, from the journals: its role, provider and login, and its agent's run. */
function WaveCalls({ calls, state, runs, archived }: { calls: readonly WaveCall[]; state: WaveState; runs: readonly Run[]; archived: readonly Run[] }) {
  if (!calls.length) return null;
  return (
    <details data-wave-calls className="text-xs text-ws-ink3">
      <summary className="cursor-default">Agents and steps ({calls.length})</summary>
      <ul className="m-0 mt-1 grid list-none gap-0.5 p-0">
        {calls.map((c) => (
          <li key={`${c.run}:${c.key}`} data-wave-call={c.key} className="flex flex-wrap items-baseline gap-x-1.5">
            <span className="text-ws-ink2">{callText(c)}</span>
            {c.limitsNotEnforced && (
              <span data-limits-not-enforced title={LIMITS} className="rounded-full border border-ws-sep px-1.5">
                Limits not enforced
              </span>
            )}
            <span>{callState(c, state)}</span>
            {callAgent(c.runId, runs, archived) === "open" && (
              <button type="button" data-wave-call-run={c.runId} onClick={() => useRuns.getState().openRun(c.runId!)} className="text-ws-ink2 underline decoration-ws-sep2 underline-offset-2 hover:bg-ws-hover">
                Open agent
              </button>
            )}
            {callAgent(c.runId, runs, archived) === "restore" && (
              <button type="button" data-wave-call-restore={c.runId} onClick={() => void useRuns.getState().restore(c.runId!)} className="text-ws-ink2 underline decoration-ws-sep2 underline-offset-2 hover:bg-ws-hover">
                Restore agent
              </button>
            )}
          </li>
        ))}
      </ul>
    </details>
  );
}

/** The calls a changed workflow no longer asks for, which Resume drops. */
export function forgetText(w: Pick<Wave, "forget">): string {
  return w.forget.length ? ` Its workflow changed and no longer asks for these steps that started: ${w.forget.join(", ")}. Check what they did: Resume goes on without them.` : "";
}

/** What a failed wave on the host can still do: run its workflow again from what finished. */
export const HOST_FAILED = "Resume runs its workflow again from what finished; Stop wave ends it for good.";

/** What the prep chose, before the first build: each pull request's branch and the checks. */
export function prepText(args: Wave["args"]): string | null {
  if (!args?.prs?.length) return null;
  const prs = args.prs.map((pr) => `${pr.id} on ${pr.branch}`).join(", ");
  return `The prep chose ${prs}${args.checks?.length ? `, checked with ${args.checks.join("; ")}` : ""}.`;
}

export const HOST_BLOCKED = "Some of its pull requests aren't ready. Its workflow ended, so ask Pip for a new wave for what is left.";

/** Why a blocked wave stopped, by its run's loose ends, and what Resume does then. */
export function blockedText(ends: Run["looseEnds"] | undefined): string {
  if (ends?.blocked) return "Its agent reported a blocker. Clear it, then resume: its agent finishes the blocked entries.";
  if (ends?.unreported) return "Its agent gave no report. Resume to have it finish.";
  return "Its agent stopped on a blocker or without a report. Clear what stopped it, then resume.";
}

/**
 * With `needs`, a wave waiting in Needs you is decided only there: its row names its state, says when it can't start
 * yet, and links to its need, so the proposal is not shown again, with its own buttons, in the workstream and Pip's pane.
 */
export function WaveRows({ waves, onAct, needs = [] }: { waves: readonly Wave[]; onAct(id: string, action: WaveAction): void; needs?: readonly Need[] }) {
  const runs = useRuns((s) => s.runs);
  const archived = useRuns((s) => s.archived);
  if (!waves.length) return null;
  return (
    <section aria-label="Waves" className="grid gap-1.5">
      <h3 className="m-0 text-xs font-semibold text-ws-ink3">Waves</h3>
      <ul className="m-0 grid list-none gap-1.5 p-0">
        {waves.map((w) => {
          const need = needs.find((n) => n.key === `wave:${w.id}`);
          const actions = actionsOf(w);
          const notYet = w.state === "proposed" && w.base && (
            <>
              <strong data-wave-not-yet className="font-semibold text-ws-ink2">Can't start yet.</strong> {WAVE_BASE_NOT_YET}
            </>
          );
          return (
            <li key={w.id} data-wave={w.state} className="grid gap-1 rounded-[10px] border border-ws-sep px-2.5 py-2 text-sm">
              <span className="text-ws-ink2">
                {w.entries.join(", ")} in {w.repo}
                {w.base && (
                  <>
                    {" "}on <code data-wave-base={w.base} className="selectable font-mono [overflow-wrap:anywhere]">{w.base}</code>
                  </>
                )}{" "}
                · <span className="text-ws-ink3">{STATE[w.state]}</span>
              </span>
              <WaveCalls calls={w.calls} state={w.state} runs={runs} archived={archived} />
              {need ? (
                <span>
                  {notYet && <span className="block text-xs text-ws-ink3">{notYet}</span>}
                  <button type="button" data-wave-need={need.key} onClick={() => openNeed(need)} className="text-left text-xs text-ws-ink2 underline decoration-ws-sep2 underline-offset-2 hover:bg-ws-hover">
                    Decide in Needs you
                  </button>
                </span>
              ) : (
                <>
                  {w.state === "proposed" && (
                    <span className="text-xs text-ws-ink3">
                      {notYet} {w.why} It goes as far as open pull requests; you merge. Gossamr stops it if it starts a merge or a push to {waveGuarded(w.base)}, but only while the app runs and only for what it can see: only branch protection on {waveGuarded(w.base)}, with a required review and no direct pushes, makes that certain.
                    </span>
                  )}
                  {w.said && <span data-wave-said className="selectable text-xs text-ws-ink2 [overflow-wrap:anywhere]">{w.said}</span>}
                  {w.landing.length > 0 && (
                    <ul data-wave-landing className="m-0 grid list-none gap-0.5 p-0 text-xs">
                      {w.landing.map((l) => (
                        <LandingRow key={l.pr} wave={w.id} landing={l} />
                      ))}
                    </ul>
                  )}
                  {prepText(w.args) && <span data-wave-prep className="selectable text-xs text-ws-ink3 [overflow-wrap:anywhere]">{prepText(w.args)}</span>}
                  {w.state === "interrupted" && <span className="text-xs text-ws-ink3">{cutText(w)}</span>}
                  {w.state === "failed" && w.prep && w.resumable && <span className="text-xs text-ws-ink3">{HOST_FAILED}{unsureText(w)}{forgetText(w)}</span>}
                  {w.state === "blocked" && <span className="text-xs text-ws-ink3">{w.prep ? HOST_BLOCKED : blockedText(runs.find((r) => r.id === w.runId)?.looseEnds)}</span>}
                  {actions?.length ? (
                    <span className="flex gap-2">
                      {actions.map(([action, label], i) => (
                        <Button key={action} size="sm" variant={i === 0 && action !== "decline" && action !== "stop" ? "primary" : "plain"} onClick={() => onAct(w.id, action)}>
                          {label}
                        </Button>
                      ))}
                    </span>
                  ) : null}
                </>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

export interface LandingRowViewProps {
  landing: PrLanding;
  /** Whether you pressed Merge and Gossamr asks you to confirm the head. */
  asking: boolean;
  busy: boolean;
  onAsk(): void;
  onCancel(): void;
  onConfirm(sha: string): void;
}

/**
 * A pull request a wave made ready, and your own Merge of it at the head the wave verified, once you confirm that head.
 * Only that merge, through Gossamr, counts as you landing a wave in the repo: one seen on GitHub never does, since every
 * agent holds `gh` as you.
 */
export function LandingRowView({ landing: l, asking, busy, onAsk, onCancel, onConfirm }: LandingRowViewProps) {
  const name = l.number ? `#${l.number}` : l.pr;
  const sha = mergeable(l) ? l.sha : null;
  return (
    <li data-landed={l.merged} className={`grid gap-1 [overflow-wrap:anywhere] ${l.merged ? "text-ws-ink2" : "text-ws-ink3"}`}>
      <span className="selectable">
        {name}: {l.said}
      </span>
      {sha &&
        (asking ? (
          <span role="group" aria-label={`Merge ${name}`} data-esc-local className="flex flex-wrap items-center gap-2" onKeyDown={(ev) => ev.key === "Escape" && (ev.stopPropagation(), onCancel())}>
            <span className="text-ws-ink2">
              Merge {name} at <code className="selectable font-mono">{sha.slice(0, 7)}</code>, the head its test agent reported as passing?
              {l.blocked && (
                <>
                  {" "}
                  <strong data-merge-blocked className="font-semibold">“{l.blocked}” doesn't hold for it.</strong>
                </>
              )}{" "}
              Gossamr squash-merges it only while that is still its head and it merges into the default branch.
            </span>
            {/* Cancel takes the focus, and a held key never confirms: the merge is for good. */}
            <Button size="sm" variant="plain" disabled={busy} onKeyDown={(ev) => ev.repeat && ev.preventDefault()} onClick={() => onConfirm(sha)}>
              {busy ? "Merging…" : `Yes, merge ${name}`}
            </Button>
            <Button size="sm" variant="plain" autoFocus disabled={busy} onClick={onCancel}>
              Cancel
            </Button>
          </span>
        ) : (
          <span>
            <Button size="sm" variant="plain" data-wave-merge={l.pr} onClick={onAsk} title="Merges it at the head the wave verified. A merge here records that you have landed a wave in this repo; one on GitHub doesn't.">
              Merge {name}
            </Button>
          </span>
        ))}
    </li>
  );
}

export function LandingRow({ wave, landing }: { wave: string; landing: PrLanding }) {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const confirm = async (sha: string) => {
    setBusy(true);
    await useWorkstreams.getState().mergeWavePr(wave, landing.pr, sha);
    setBusy(false);
    setAsking(false);
  };
  return <LandingRowView landing={landing} asking={asking} busy={busy} onAsk={() => setAsking(true)} onCancel={() => setAsking(false)} onConfirm={(sha) => void confirm(sha)} />;
}

/** The waves of workstream `id`, newest first. */
export function WaveList({ id }: { id: string }) {
  const waves = useWorkstreams((s) => s.waves);
  const needs = useNeedsYou();
  const mine = waves.filter((w) => w.workstream === id);
  return <WaveRows waves={mine} needs={needs} onAct={(wave, action) => void useWorkstreams.getState().actOnWave(wave, action)} />;
}
