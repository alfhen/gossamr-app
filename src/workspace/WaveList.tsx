import { Button } from "../components/Button";
import type { Run, Wave, WaveAction, WaveState } from "../types";
import { useRuns } from "./runsStore";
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

/** Why a blocked wave stopped, by its run's loose ends, and what Resume does then. */
export function blockedText(ends: Run["looseEnds"] | undefined): string {
  if (ends?.blocked) return "Its agent reported a blocker. Clear it, then resume: its agent finishes the blocked entries.";
  if (ends?.unreported) return "Its agent gave no report. Resume to have it finish.";
  return "Its agent stopped on a blocker or without a report. Clear what stopped it, then resume.";
}

export function WaveRows({ waves, onAct }: { waves: readonly Wave[]; onAct(id: string, action: WaveAction): void }) {
  const runs = useRuns((s) => s.runs);
  if (!waves.length) return null;
  return (
    <section aria-label="Waves" className="grid gap-1.5">
      <h3 className="m-0 text-xs font-semibold text-ws-ink3">Waves</h3>
      <ul className="m-0 grid list-none gap-1.5 p-0">
        {waves.map((w) => (
          <li key={w.id} data-wave={w.state} className="grid gap-1 rounded-[10px] border border-ws-sep px-2.5 py-2 text-sm">
            <span className="text-ws-ink2">
              {w.entries.join(", ")} in {w.repo} · <span className="text-ws-ink3">{STATE[w.state]}</span>
            </span>
            {w.state === "proposed" && <span className="text-xs text-ws-ink3">{w.why} It goes as far as open pull requests; you merge. Gossamr stops it if it starts a merge or a push to the default branch, but only while the app runs and only for what it can see: only branch protection on the default branch, with a required review and no direct pushes, makes that certain.</span>}
            {w.state === "interrupted" && <span className="text-xs text-ws-ink3">Nothing is sent to its agent until you resume it. Resume picks the wave up where it stopped.</span>}
            {w.state === "blocked" && <span className="text-xs text-ws-ink3">{blockedText(runs.find((r) => r.id === w.runId)?.looseEnds)}</span>}
            {ACTIONS[w.state] && (
              <span className="flex gap-2">
                {ACTIONS[w.state]!.map(([action, label], i) => (
                  <Button key={action} size="sm" variant={i === 0 ? "primary" : "plain"} onClick={() => onAct(w.id, action)}>
                    {label}
                  </Button>
                ))}
              </span>
            )}
          </li>
        ))}
      </ul>
    </section>
  );
}

/** The waves of workstream `id`, newest first. */
export function WaveList({ id }: { id: string }) {
  const waves = useWorkstreams((s) => s.waves);
  const mine = waves.filter((w) => w.workstream === id);
  return <WaveRows waves={mine} onAct={(wave, action) => void useWorkstreams.getState().actOnWave(wave, action)} />;
}
