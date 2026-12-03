import type { Run } from "../types";
import { Btn, Box, CodeBox, Sec } from "./AgentSheet";
import { branchOf } from "./agentsLogic";
import { CommitsAs } from "./CommitsAs";

export interface Place {
  label: string;
  value: string;
  what: string;
}

export const placesOf = (run: Pick<Run, "expectedWorktree" | "spec" | "branch" | "inWorkFolder">): Place[] => [
  { label: "Worktree: where it edits", value: run.expectedWorktree, what: "the worktree path" },
  { label: run.inWorkFolder === false ? "Your clone it was made from" : "Gossamr's clone it was made from", value: run.spec.clonePath, what: "the clone path" },
  { label: "Branch", value: branchOf(run), what: "the branch name" },
];

/** What the worktree is, for a run in Gossamr's own clone and for one an earlier release set up in the person's. */
export const whereText = (run: Pick<Run, "spec" | "inWorkFolder" | "state" | "shortId">): string =>
  run.inWorkFolder === false
    ? !run.shortId && (run.state === "failed" || run.state === "queued")
      ? "This agent was set up in your own clone, before Gossamr kept its own. It never started there. Ask Pip to start it again in Gossamr's clone."
      : "This agent started in your own clone, before Gossamr kept its own. It keeps working there until it's done."
    : `A worktree of Gossamr's own clone of ${run.spec.repo}. Your own clones are not touched, and stopping keeps everything it wrote.`;

export function RunWhere({ run, onReveal }: { run: Run; onReveal(path: string): void }) {
  return (
    <Sec title="Where it runs" aside={<Btn tone="ghost" icon="folder" className="py-px" onClick={() => onReveal(run.expectedWorktree)}>Reveal in Finder</Btn>}>
      <Box>
        {placesOf(run).map((p) => (
          <div key={p.label} className="grid gap-1">
            <span className="text-xs font-medium text-ws-ink3">{p.label}</span>
            <CodeBox text={p.value} what={p.what} />
          </div>
        ))}
        <p className="m-0 text-sm text-ws-ink2">{whereText(run)}</p>
        <CommitsAs run={run} />
      </Box>
    </Sec>
  );
}
