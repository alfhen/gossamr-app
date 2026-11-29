import type { Run } from "../types";
import type { RunInstance } from "./runInstance";
import { providerKind } from "../lib/providerKinds";

export const INSTALL_COMMAND = "curl -fsSL https://claude.ai/install.sh | bash";
export const INSTALL_URL = "https://code.claude.com/docs/en/setup";

/** The provider table's install page for the run's CLI, Claude Code's when the table doesn't have it. */
export const installUrl = (instance: Pick<RunInstance, "driver"> | null) => providerKind(instance?.driver ?? "claude")?.installUrl ?? INSTALL_URL;

/** `pip` asks Pip to start the agent again; `cleanup` removes the run's worktree once you confirm. */
export type FailureAct = "terminal" | "install" | "trust" | "pip" | "cleanup";

export interface FailureHelp {
  kind: "untrustedFolder" | "notSignedIn" | "modeRefused" | "claudeMissing" | "noClone" | "outsideWorkFolder" | "cloneOccupied" | "capReached" | "signingNeedsYou" | "interrupted" | "versionNotSupported";
  /** One line for a card or row. */
  summary: string;
  /** The sheet's explanation. */
  detail: string;
  primary: { label: string; act: FailureAct } | null;
  /** The button after the primary one: Terminal, when the primary one is Trust. */
  secondary?: { label: string; act: FailureAct } | null;
  /** Why Gossamr didn't trust the clone, in the words it gave, when the person tried. */
  refusal?: string | null;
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

/** What the card says when Claude still refuses after the trust was saved. */
export const STILL_UNTRUSTED = "Claude still doesn't trust it. Its settings may have changed in a new version. Trust it in Terminal.";

const trustDetail = (name: string) =>
  `Trusting a folder lets the repository's own Claude settings run with the agent: the hooks, MCP servers and permission rules in its .claude folder and .mcp.json. They run on your Mac as you. Trust it only if you'd run this repository's code yourself. Gossamr trusts this one folder, for ${name} only, and then starts the agent.`;

function untrusted(run: Run, path: string, refusal: string | null, name: string): FailureHelp {
  const command = { text: `cd ${shellQuote(path)} && claude`, note: null };
  if (run.inWorkFolder !== true) {
    return {
      kind: "untrustedFolder",
      summary: `${name} asks you once per folder before it will work there.`,
      detail: `${name} hasn't been trusted in ${path} yet, so it won't start an agent there. Terminal opens in that folder with Claude: accept its trust question, then close it and retry. Claude asks because a cloned repository's own hooks, tools and settings run with the agent.`,
      primary: { label: "Trust this folder in Terminal", act: "terminal" },
      command,
      retryNeedsTerminal: true,
      retry: true,
    };
  }
  const trust = { label: `Trust this clone for ${name}`, act: "trust" } as const;
  const [primary, secondary] = refusal
    ? [{ label: "Trust in Terminal", act: "terminal" } as const, refusal === STILL_UNTRUSTED ? null : trust]
    : [trust, { label: "Trust in Terminal instead", act: "terminal" } as const];
  return {
    kind: "untrustedFolder",
    summary: `${name} hasn't trusted Gossamr's clone of ${run.spec.repo} yet.`,
    detail: trustDetail(name),
    primary,
    secondary,
    refusal,
    command,
    retryNeedsTerminal: true,
    retry: true,
  };
}

/** `path` as one shell word, so the copied command works for a folder with spaces or quotes in its name. */
export function shellQuote(path: string): string {
  return `'${path.replace(/'/g, "'\\''")}'`;
}

const sentence = (text: string | null | undefined, fallback: string) => (text?.trim() || fallback).replace(/\.?$/, ".");

function occupiedDetail(error: string | null | undefined): string {
  const said = sentence(error, "A folder that isn't a clone of the repository is in the way.");
  return `${said} Gossamr never removes it.${/move it away/i.test(said) ? "" : " Move it away, then retry."}`;
}

const START_AGAIN = { label: "Ask Pip to start it again", act: "pip" } as const;

/** The failures of a run that got a session and that you can act on. */
function endedHelp(run: Run): FailureHelp | null {
  const ended = { command: null, retryNeedsTerminal: false, retry: false } as const;
  switch (run.failure?.type) {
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
export function failureHelp(run: Run, refusal: string | null = null, instance: RunInstance | null = null): FailureHelp | null {
  if (run.state !== "failed") return null;
  const ended = endedHelp(run);
  if (ended || run.shortId) return ended;
  if (run.harnessSession) {
    const help = run.failure?.type === "notSignedIn" ? launchHelp(run, refusal, instance) : null;
    const name = instance?.name ?? "Claude";
    return help && { ...help, detail: `${name} was signed out while the agent worked. Sign in again in Terminal, then ask Pip to start it again.`, secondary: START_AGAIN, retry: false, retryNeedsTerminal: false };
  }
  return launchHelp(run, refusal, instance);
}

function launchHelp(run: Run, refusal: string | null, instance: RunInstance | null): FailureHelp | null {
  const failure = run.failure;
  // Every start in a folder outside the work folder is refused, so no retry or step in Terminal would help.
  if (run.inWorkFolder === false) return { ...OUTSIDE_WORK_FOLDER };
  const name = instance?.name ?? "Claude";
  switch (failure?.type) {
    case "untrustedFolder":
      return untrusted(run, failure.path, refusal, name);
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
    case "modeRefused": {
      const flag = failure.mode === "auto" ? "--permission-mode auto" : "--dangerously-skip-permissions";
      return {
        kind: "modeRefused",
        summary: `Claude hasn't accepted ${failure.mode} mode yet.`,
        detail: `${sentence(run.error, "Claude refused to run in the background in your permission mode.")} Terminal opens an interactive Claude in ${failure.mode} mode: accept its prompt, then close it and retry.`,
        primary: { label: `Open Terminal to accept ${failure.mode} mode`, act: "terminal" },
        command: { text: `claude ${flag}`, note: "Accept the prompt, then exit." },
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
