import type { Run } from "../types";
import type { RunInstance } from "./runInstance";
import { providerKind } from "../lib/providerKinds";

export const INSTALL_COMMAND = "curl -fsSL https://claude.ai/install.sh | bash";
export const INSTALL_URL = "https://code.claude.com/docs/en/setup";

/** The provider table's install page for the run's CLI, Claude Code's when the table doesn't have it. */
export const installUrl = (instance: Pick<RunInstance, "driver"> | null) => providerKind(instance?.driver ?? "claude")?.installUrl ?? INSTALL_URL;

/**
 * `pip` asks Pip to start the agent again; `cleanup` removes the run's worktree once you confirm; `carryOn` tells the
 * agent in its own session to go on from where it stopped.
 */
export type FailureAct = "terminal" | "install" | "pip" | "cleanup" | "carryOn";

/**
 * One step a failure offers. `waits`: the step can't be taken until `until` (ISO 8601), and `said` says so beside its
 * disabled button.
 */
export interface FailureStepHelp {
  label: string;
  act: FailureAct;
  waits?: { said: string; until: string };
}

export interface FailureHelp {
  kind: "notSignedIn" | "claudeMissing" | "noClone" | "outsideWorkFolder" | "cloneOccupied" | "capReached" | "signingNeedsYou" | "interrupted" | "versionNotSupported" | "usageLimit";
  /** One line for a card or row. */
  summary: string;
  /** The sheet's explanation. */
  detail: string;
  primary: FailureStepHelp | null;
  /** The button after the primary one. */
  secondary?: FailureStepHelp | null;
  /** The exact text for someone who would rather use their own terminal. */
  command: { text: string; note: string | null } | null;
  /** Retry waits for the person to have used Terminal (or copied the command) when there is something to do there first. */
  retryNeedsTerminal: boolean;
  /** Whether Retry is offered at all. A run set up outside the work folder can only be started again by Pip. */
  retry: boolean;
}

const OUTSIDE_WORK_FOLDER = {
  kind: "outsideWorkFolder",
  summary: "This agent was set up before Gossamr kept its own clones.",
  detail: "It was set up in your own clone, which Gossamr no longer starts agents in. Ask Pip to start it again, and it will use Gossamr's clone in ~/Gossamr/agents.",
  primary: null,
  command: null,
  retryNeedsTerminal: false,
  retry: false,
} as const satisfies FailureHelp;

const sentence = (text: string | null | undefined, fallback: string) => (text?.trim() || fallback).replace(/\.?$/, ".");

function occupiedDetail(error: string | null | undefined): string {
  const said = sentence(error, "A folder that isn't a clone of the repository is in the way.");
  return `${said} Gossamr never removes it.${/move it away/i.test(said) ? "" : " Move it away, then retry."}`;
}

const START_AGAIN = { label: "Ask Pip to start it again", act: "pip" } as const;

/** What Carry on sends the agent of a run a usage limit stopped. True whether or not Gossamr knew when the limit resets. */
export const CARRY_ON = "Your last turn stopped at the usage limit. Carry on from where you stopped.";

/** When a usage limit resets, as the run's card says it: today's by the clock, a later day's with its date. Null when unknown. */
export function resetsAtSaid(resetsAt: string | null, now = new Date()): string | null {
  const at = resetsAt ? new Date(resetsAt) : null;
  if (!at || Number.isNaN(at.getTime())) return null;
  const time = at.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  return at.toDateString() === now.toDateString() ? time : `${at.toLocaleDateString([], { weekday: "short", day: "numeric", month: "short" })}, ${time}`;
}

/** The usage limit stopped the run and resets later than `now`. */
export const limitHolds = (run: Run, now = new Date()) =>
  run.failure?.type === "usageLimit" && !!run.failure.resetsAt && new Date(run.failure.resetsAt).getTime() > now.getTime();

/** The soonest reset still to come of a failed run's usage limit, in ms since the epoch; null when none is to come. */
export function nextLimitReset(runs: readonly Run[], now = Date.now()): number | null {
  const resets = runs.flatMap((run) => (run.state === "failed" && run.failure?.type === "usageLimit" && run.failure.resetsAt ? [Date.parse(run.failure.resetsAt)] : []));
  const ahead = resets.filter((at) => at > now);
  return ahead.length ? Math.min(...ahead) : null;
}

/** When a usage limit resets, or reset, in a sentence. Null for a run no usage limit stopped. */
export function resetSaid(run: Run, now = new Date()): string | null {
  if (run.failure?.type !== "usageLimit") return null;
  const when = resetsAtSaid(run.failure.resetsAt, now);
  return !when ? "Gossamr doesn't know when it resets." : limitHolds(run, now) ? `It resets at ${when}.` : `It reset at ${when}.`;
}

function usageLimitHelp(run: Run, resetsAt: string | null, now: Date): FailureHelp {
  const when = resetsAtSaid(resetsAt, now);
  const holds = limitHolds(run, now);
  const reset = resetSaid(run, now);
  const base = { kind: "usageLimit", summary: `The usage limit was reached, so the agent stopped. ${reset}`, command: null, retryNeedsTerminal: false, retry: false } as const;
  if (!run.harnessSession) return { ...base, detail: `${reset} Ask Pip to start it again once it has.`, primary: START_AGAIN };
  // Clean up keeps the session's id, but there is nothing left for the agent to go on in.
  if (run.worktreeRemovedAt) return { ...base, detail: `${reset} Its worktree was removed, so the agent can't go on from where it stopped. Ask Pip to start it again${holds ? " once the limit resets" : ""}.`, primary: START_AGAIN };
  return {
    ...base,
    detail: `${reset} The worktree keeps what the agent did so far. Once the limit resets, Carry on tells the agent to go on from where it stopped, in the same session.`,
    // Before the reset a message would only meet the limit again.
    primary: holds && when && resetsAt ? { label: "Carry on", act: "carryOn", waits: { said: `Carry on is ready at ${when}.`, until: resetsAt } } : { label: "Carry on", act: "carryOn" },
  };
}

/** The failures of a run that got a session and that you can act on. */
function endedHelp(run: Run, now: Date): FailureHelp | null {
  const ended = { command: null, retryNeedsTerminal: false, retry: false } as const;
  switch (run.failure?.type) {
    case "usageLimit":
      return usageLimitHelp(run, run.failure.resetsAt, now);
    case "signingNeedsYou":
      return {
        ...ended,
        kind: "signingNeedsYou",
        summary: "Git couldn't sign a commit, so the agent stopped.",
        detail: "Git signs each commit with your key, and your signing app said no or didn't answer. Unlock it or check its settings, then ask Pip to start the agent again. The worktree keeps what it did so far.",
        primary: START_AGAIN,
      };
    case "versionNotSupported": {
      const seen = run.failure.version ? ` Gossamr last saw Codex ${run.failure.version} installed.` : "";
      const why = `Gossamr's harness can't drive this Codex: it failed the harness's protocol check.${seen}`;
      // Only a session that started has something of its own to open: its thread, in its worktree.
      if (!run.harnessSession)
        return { ...ended, kind: "versionNotSupported", summary: "This Codex version isn't supported, so the agent didn't start.", detail: `${why} Update Codex to a version Gossamr supports, then ask Pip to start it again.`, primary: START_AGAIN };
      return {
        ...ended,
        kind: "versionNotSupported",
        summary: "This Codex version isn't supported, so the agent stopped.",
        detail: `${why} Take over in Terminal resumes the agent's session in its worktree, to go on with it there. Updating Codex to a version Gossamr supports lets Pip start agents on it again.`,
        primary: { label: "Take over in Terminal", act: "terminal" },
      };
    }
    case "interrupted":
      return run.worktreeRemovedAt
        ? { ...ended, kind: "interrupted", summary: "Gossamr stopped this agent when it updated how agents run.", detail: "Its worktree was removed. Ask Pip to start it again if the work still needs doing.", primary: START_AGAIN }
        : {
            ...ended,
            kind: "interrupted",
            summary: "Gossamr stopped this agent when it updated how agents run.",
            detail: "An earlier version of Gossamr started it. Its worktree keeps what it did so far. Clean up removes the worktree with git once you no longer need it, or ask Pip to start it again.",
            primary: { label: "Clean up", act: "cleanup" },
            secondary: START_AGAIN,
          };
    default:
      return null;
  }
}

/**
 * What to offer for a failed run that never got a session, or one that ended in a failure you can act on. Null for anything
 * else. A run on the harness is never retried, since Retry would open a second session for it: Pip starts it again.
 */
export function failureHelp(run: Run, instance: RunInstance | null = null, now = new Date()): FailureHelp | null {
  if (run.state !== "failed") return null;
  const ended = endedHelp(run, now);
  if (ended || run.shortId) return ended;
  if (run.harnessSession) {
    const help = run.failure?.type === "notSignedIn" ? launchHelp(run, instance) : null;
    const name = instance?.name ?? "Claude";
    return help && { ...help, detail: `${name} was signed out while the agent worked. Sign in again in Terminal, then ask Pip to start it again.`, secondary: START_AGAIN, retry: false, retryNeedsTerminal: false };
  }
  return launchHelp(run, instance);
}

function launchHelp(run: Run, instance: RunInstance | null): FailureHelp | null {
  const failure = run.failure;
  // Every start in a folder outside the work folder is refused, so no retry or step in Terminal would help.
  if (run.inWorkFolder === false) return { ...OUTSIDE_WORK_FOLDER };
  const name = instance?.name ?? "Claude";
  switch (failure?.type) {
    case "notSignedIn": {
      const kind = providerKind(instance?.driver ?? "claude");
      if (instance && kind && !kind.signInInSession) {
        return {
          kind: "notSignedIn",
          summary: `${name} isn't signed in.`,
          detail: `Terminal opens with ${name}'s sign-in. Finish signing in, then close it and retry.`,
          primary: { label: "Open Terminal to sign in", act: "terminal" },
          command: { text: instance.signIn ?? kind.signIn, note: null },
          retryNeedsTerminal: true,
          retry: true,
        };
      }
      return {
        kind: "notSignedIn",
        summary: `${name} isn't signed in.`,
        detail: `Terminal opens with ${name} in this run's folder. Type ${kind?.signInInSession ?? "/login"}, finish signing in, then close it and retry.`,
        primary: { label: "Open Terminal to sign in", act: "terminal" },
        command: instance?.signIn ? { text: instance.signIn, note: null } : { text: kind?.binary ?? "claude", note: `Then type ${kind?.signInInSession ?? "/login"}.` },
        retryNeedsTerminal: true,
        retry: true,
      };
    }
    case "claudeMissing": {
      const kind = providerKind(instance?.driver);
      if (instance && kind && instance.driver !== "claude") {
        return {
          kind: "claudeMissing",
          summary: `${kind.label} isn't installed, or Gossamr can't find it for ${name}.`,
          detail: `Agents on ${name} are ${kind.label} sessions. ${kind.installHint} Then retry.`,
          primary: { label: "Open the install page", act: "install" },
          command: null,
          retryNeedsTerminal: false,
          retry: true,
        };
      }
      return {
        kind: "claudeMissing",
        summary: name !== "Claude" ? `Claude Code isn't installed for ${name}, or Gossamr can't find it.` :"Claude Code isn't installed, or Gossamr can't find it.",
        detail: "Agents are Claude Code sessions, so Gossamr needs the claude command. Install it, then retry.",
        primary: { label: "Open the install page", act: "install" },
        command: { text: INSTALL_COMMAND, note: null },
        retryNeedsTerminal: false,
        retry: true,
      };
    }
    case "noClone":
      return {
        kind: "noClone",
        summary: `Gossamr couldn't make its clone of ${run.spec.repo}.`,
        detail: `${sentence(run.error, "The clone is gone or can't be read.")} Retry makes it again.`,
        primary: null,
        command: null,
        retryNeedsTerminal: false,
        retry: true,
      };
    case "outsideWorkFolder":
      return { ...OUTSIDE_WORK_FOLDER };
    case "cloneOccupied":
      return {
        kind: "cloneOccupied",
        summary: "Something else is where Gossamr keeps its clone.",
        detail: occupiedDetail(run.error),
        primary: null,
        command: null,
        retryNeedsTerminal: false,
        retry: true,
      };
    case "capReached":
      return {
        kind: "capReached",
        summary: "Too many agents are running at once.",
        detail: `${sentence(run.error, "The limit on agents running at once is reached.")} Gossamr never starts more than that. Stop one or wait for one to finish, then retry.`,
        primary: null,
        command: null,
        retryNeedsTerminal: false,
        retry: true,
      };
    default:
      return null;
  }
}

/** Whether Retry can be pressed: always for a run that never got a session, once the step in Terminal was taken where there is one. */
export function retryEnabled(help: FailureHelp, opened: boolean): boolean {
  return !help.retryNeedsTerminal || opened;
}
