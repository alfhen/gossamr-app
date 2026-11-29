import { create } from "zustand";
import type { Backend } from "../backend/types";
import { labelsByRun } from "../lib/workstreamStage";
import { HANDED_OVER_ASK, RESUMED_HERE, type CleanupResult, type ClearFilter, type DeleteResult, type ItemRef, type ModelChoice, type Run, type RunText } from "../types";
import { useWorkspace } from "../workspaceStore";
import { clearSentence } from "../lib/archiveRuns";
import { providerKind } from "../lib/providerKinds";
import { STILL_UNTRUSTED, failureHelp, installUrl, type FailureAct } from "./failureHelp";
import { NO_FILTERS, agentGroups, stepRun, stopAllText, type AgentFilters, type NeedsScope } from "./agentsLogic";
import { openTicket, showMe } from "./jump";
import { forgetSettledAnswers } from "./keptAnswers";
import { answerSentText } from "./runSheetLogic";
import { answeringKey } from "./permissionLogic";
import { noteAnswer } from "./buttonMoves";
import { readStored, writeStored } from "./storage";
import { messageOf, useToasts } from "./toasts";
import { DEFAULT_INSTANCE, instanceOf } from "./providerLogic";
import { offerUndo } from "./undo";
import { useTabs } from "./tabsStore";
import { useWorkstreams } from "./workstreamsStore";

const DISMISSED_KEY = "gossamr-runs-dismissed";
/** How long the list is waited for before the view says so and offers Retry, rather than showing a spinner for good. */
export const LOAD_LIMIT_MS = 15_000;
const DISMISSED_KEPT = 500;

const loadDismissed = (): ReadonlySet<string> => {
  const raw = readStored(DISMISSED_KEY);
  return new Set(Array.isArray(raw) ? raw.filter((x): x is string => typeof x === "string") : []);
};

/** What the sheet over the screen shows; starting an agent has its own store. */
export type RunSheetTarget = { type: "run"; id: string } | { type: "safety" };

/**
 * The order j and k walk through: the one the sheet opened with (`snapshot`), runs gone from it dropped and new ones
 * added at the end, so a run that changes state while its sheet is open keeps its place; the live order without one.
 */
export function browseList(snapshot: readonly string[] | null, live: readonly string[]): string[] {
  if (!snapshot) return [...live];
  const now = new Set(live);
  const kept = snapshot.filter((id) => now.has(id));
  const had = new Set(kept);
  return [...kept, ...live.filter((id) => !had.has(id))];
}

/** A request in a run's list that the pointer is on. */
export interface PermissionHover {
  /** Which list: a run's card or its sheet. */
  where: "card" | "sheet";
  runId: string;
  key: string;
  index: number;
  height: number;
}

interface RunsState {
  backend: Backend | null;
  /** The runs on the Agents view; archived ones are in `archived`, so nothing that counts or lists runs sees them. */
  runs: Run[];
  archived: Run[];
  archivedOpen: boolean;
  status: "idle" | "loading" | "ready" | "error";
  error: string | null;
  filters: AgentFilters;
  selectedId: string | null;
  /**
   * Ids of runs whose failure, stop or unclear state the person dismissed, so they leave Needs you. Looking at a run never
   * adds one: a failure leaves only when it is dealt with (a retry or a fix) or dismissed.
   */
  dismissed: ReadonlySet<string>;
  /** Ids of failed runs the person has taken the step in Terminal for, or copied its command; Retry waits for this. */
  terminalOpened: ReadonlySet<string>;
  /** Failed runs Gossamr is trusting the clone of right now. */
  trusting: ReadonlySet<string>;
  /** Why Gossamr didn't trust the clone of a failed run, in its own words, by run id; Terminal comes first for these. */
  trustRefused: ReadonlyMap<string, string>;
  /** Stop all is under way. */
  stopping: boolean;
  /** The run a draft is being made from, so its buttons wait. */
  drafting: string | null;
  /** Runs whose answer is on its way to the agent. */
  answering: ReadonlySet<string>;
  /** Runs whose answer was refused because they were handed over to Terminal, until one goes through. */
  handedOverAsked: ReadonlySet<string>;
  /** Permission requests whose answer is on its way, by `answeringKey`, with what was answered. */
  permissionAnswering: ReadonlyMap<string, "allow" | "deny">;
  /** Permission requests answered here, by `answeringKey`: never answered again, while the list still shows them. */
  permissionAnswered: ReadonlySet<string>;
  /** Why the last answer to a permission request was refused, by `answeringKey`, until the next answer to it. */
  permissionRefused: ReadonlyMap<string, string>;
  /**
   * Counts every change to the open permission requests anywhere on the page: one answered here, and one that a read
   * finds added, answered or withdrawn. Every item holds its buttons for a moment after it moves, since a change in one
   * run's card moves the cards below it.
   */
  permissionEpoch: number;
  /** What was answered here, by `answeringKey`, for the line an answered request leaves while the pointer is on it. */
  permissionDecided: ReadonlyMap<string, "allow" | "deny">;
  /**
   * The request in a run's list the pointer is on: its place and height. When it closes (answered or withdrawn) the list
   * keeps that place until the pointer leaves, so nothing moves under it.
   */
  permissionHover: PermissionHover | null;
  hoverPermission(hover: PermissionHover | null): void;
  /** Runs Pip started that have not left the queue: a launch that fails is announced. */
  launching: ReadonlySet<string>;
  sheet: RunSheetTarget | null;
  /** The order the run sheet browses in, taken when it opened; see `browseList`. */
  browseOrder: readonly string[] | null;
  /** Runs whose answer went through, with the progress time they had then: "Answer sent" shows until it moves on. */
  answered: Readonly<Record<string, string>>;
  /**
   * What each working run's agent has streamed of its current block. One that `ended` stays until the run's timeline is
   * read again (`settleLive`), which then holds the block's row in its place, so the block never shows twice or not at all.
   */
  live: Readonly<Record<string, LiveBlock>>;
  /** Counts what streamed text the page has heard, so a read can tell whether it began after a block ended. */
  liveHeard: number;
  hearLive(live: RunText): void;
  /** The run's timeline was read again, by a read that began when `liveHeard` was `from`: a block that ended before then is in it now. */
  settleLive(id: string, from: number): void;
  init(backend: Backend): void;
  dispose(): void;
  reload(): Promise<void>;
  /** Loads again from wherever the store stands: from scratch when it has no backend (a hot reload resets it), else a re-read. */
  recover(): void;
  setFilter(patch: Partial<AgentFilters>): void;
  clearFilters(): void;
  select(id: string | null): void;
  /** Opens the run's sheet, on the Agents view unless `stay` keeps the screen the person is on. */
  openRun(id: string, opts?: { stay?: boolean }): void;
  openSafety(): void;
  closeSheet(): void;
  /** Shows a ticket's drafts, where a draft is approved, and closes the run sheet over it. */
  showDraft(item: ItemRef | null): void;
  /** Moves the run sheet to the next (`1`) or previous (`-1`) run, in the order the Agents view lists them, grouped as it is. */
  browse(delta: 1 | -1): void;
  stop(id: string): Promise<void>;
  startNow(id: string): Promise<void>;
  /** Changes what a queued run runs on. */
  setModel(id: string, choice: ModelChoice): Promise<void>;
  /** Sends the person's answer to a run that is asking a question; the run carries on under the same id. `tookBack`: you took a run handed over to Terminal back. */
  answer(id: string, text: string, options?: { tookBack?: boolean }): Promise<boolean>;
  /** Allows or denies one open permission request of a run, once: a second answer while one is on its way does nothing. */
  answerPermission(id: string, request: string, decision: "allow" | "deny"): Promise<boolean>;
  /** Takes a listed session over as the continuation of a stopped or finished run, after the person chose it. */
  adoptSession(id: string, session: string): Promise<void>;
  /** With `trust`, Gossamr first trusts the run's own clone for its login; a refusal is kept for the run's card. */
  retryLaunch(id: string, options?: { trust?: boolean }): Promise<void>;
  /** The step a failed launch needs the person for: trusting the clone, Terminal to sign in or trust the folder, or the install page. */
  fix(id: string, act: Exclude<FailureAct, "pip" | "cleanup">): Promise<void>;
  /** Notes that the person copied the command to run it themselves, which is as good as opening Terminal. */
  noteCopied(id: string): void;
  /**
   * Takes run `id` out of Needs you: the person's explicit Dismiss of its failure, unclear state or possible
   * continuation. It is local (nothing reaches the run), so it offers Undo; `undismiss` is what Undo calls.
   */
  dismiss(id: string): void;
  /** Puts run `id` back in Needs you if it is dismissed, leaving every other dismissal as it is. */
  undismiss(id: string, before?: ReadonlySet<string>): void;
  attach(id: string): Promise<void>;
  /** Take over in Terminal, from a permission request Gossamr can only deny. */
  takeOver(id: string): Promise<void>;
  /** Resume here, once you said you took the run back from Terminal; `true` once the harness took it back. */
  takeBack(id: string): Promise<boolean>;
  stopAll(): Promise<void>;
  /** Removes a finished run's worktree. Null when the call failed, which is shown as a message. */
  cleanup(id: string): Promise<CleanupResult | null>;
  /** Cleans up each run in turn and says how many Claude removed and what it kept. */
  cleanupAll(ids: readonly string[]): Promise<{ removed: number; refused: string[] }>;
  setArchivedOpen(open: boolean): void;
  /** Archives runs that are over, with an Undo that restores them. */
  archive(ids: readonly string[]): Promise<boolean>;
  restore(id: string): Promise<void>;
  /** Archives what `filter` selects, with an Undo; says how many. */
  clearFinished(filter: ClearFilter): Promise<number>;
  /** Deletes an archived run for good, and its worktree when asked. Null when the call failed, which is shown as a message. */
  deleteArchived(id: string, removeWorktree: boolean): Promise<DeleteResult | null>;
}

/** A run's streamed block as the page shows it until its row is read. */
export interface LiveBlock {
  text: string;
  ended: boolean;
  /** `liveHeard` when it ended. */
  endedAt?: number;
}

const idle = { live: {} as Readonly<Record<string, LiveBlock>>, liveHeard: 0, runs: [] as Run[], archived: [] as Run[], launching: new Set<string>() as ReadonlySet<string>, status: "idle" as const, error: null, selectedId: null, sheet: null as RunSheetTarget | null, browseOrder: null };

// Set by needsActions, which can read Needs you; this store cannot import it without a cycle.
let noticeOpener: ((runId: string) => void) | null = null;
let scopeSource: () => NeedsScope | undefined = () => undefined;
export const setNoticeOpener = (open: (runId: string) => void, scope?: () => NeedsScope) => {
  noticeOpener = open;
  if (scope) scopeSource = scope;
};

/** Which runs and workstreams hold a need right now, for the Needs you filter. */
export const currentNeedsScope = () => scopeSource();

/** The order the Agents view lists runs in right now, grouped as it is. */
const liveOrder = (s: Pick<RunsState, "runs" | "filters">) => agentGroups(s.runs, useWorkstreams.getState().list, s.filters, currentNeedsScope()).order;

/** A run that was dismissed and has moved on (it retried, was resumed, carried on) starts over: if it fails or stops again, Needs you has it again. */
const DISMISSABLE: readonly Run["state"][] = ["failed", "stopped", "unknown"];

/** Every open permission request on the page, in order, to tell when one was added, answered or withdrawn. */
const openRequestIds = (runs: readonly Run[]) => runs.flatMap((run) => (run.permissions ?? []).map((p) => answeringKey(run.id, p.id))).join("\n");

/**
 * What streams still shows once the runs are read again: a run's block while it works, and an ended one only on the open
 * sheet, whatever the run does now, until the sheet reads the block's row and settles it.
 */
function liveOf(live: Readonly<Record<string, LiveBlock>>, runs: readonly Run[], sheet: RunSheetTarget | null): Readonly<Record<string, LiveBlock>> {
  const kept = Object.entries(live).filter(([id, block]) => (block.ended ? sheet?.type === "run" && sheet.id === id : runs.some((r) => r.id === id && r.state === "working")));
  return kept.length === Object.keys(live).length ? live : Object.fromEntries(kept);
}

function forgetRecovered(dismissed: ReadonlySet<string>, runs: readonly Run[]): ReadonlySet<string> {
  const recovered = runs.filter((r) => !DISMISSABLE.includes(r.state) && dismissed.has(r.id));
  if (!recovered.length) return dismissed;
  const kept = new Set([...dismissed].filter((id) => !recovered.some((r) => r.id === id)));
  writeStored(DISMISSED_KEY, [...kept]);
  return kept;
}

/** A run Pip started that failed before it got a session: say why, with the way on. Once it has moved on it is no longer watched. */
function announceFailedLaunches(get: () => RunsState, set: (patch: Partial<RunsState>) => void) {
  const { launching, runs } = get();
  const watching = new Set(launching);
  for (const r of runs) if (r.createdBy === "pip" && (r.state === "queued" || r.state === "launching")) watching.add(r.id);
  if (!watching.size) return;
  const still = new Set<string>();
  for (const id of watching) {
    const run = runs.find((r) => r.id === id);
    if (!run) continue;
    if (run.state === "queued" || run.state === "launching") {
      still.add(id);
      continue;
    }
    if (run.state !== "failed") continue;
    const reason = failureHelp(run, null, instanceOf(useWorkspace.getState().connections, run.runsOn?.instanceId ?? DEFAULT_INSTANCE))?.summary ?? run.error ?? "no reason was given";
    const where = run.item?.key ? ` on ${run.item.key}` : "";
    useToasts.getState().push(`The agent${where} didn't start. ${reason}`, "error", { label: "Fix it", run: () => get().openRun(id) });
  }
  set({ launching: still });
}


const openDraftsOn = (target: ItemRef) => showMe(target, { peek: true }) || void openTicket(target);

/** The toast for archived runs, with an Undo that brings them all back. */
function offerRestore(get: () => RunsState, ids: readonly string[], text: string) {
  offerUndo({
    what: "archive",
    text,
    undone: ids.length === 1 ? "Restored." : `Restored ${ids.length} runs.`,
    undo: async () => {
      const { backend } = get();
      if (!backend) return false;
      for (const id of ids) await backend.runsRestore(id);
      void get().reload();
    },
  });
}


let stop: (() => void) | null = null;
let seq = 0;
/** Counts the store's lives (each `init` and `dispose`), so an answer settles only into the life it was sent in. */
let life = 0;

export const useRuns = create<RunsState>((set, get) => ({
  backend: null,
  filters: NO_FILTERS,
  dismissed: loadDismissed(),
  terminalOpened: new Set<string>(),
  trusting: new Set<string>(),
  trustRefused: new Map<string, string>(),
  archivedOpen: false,
  stopping: false,
  drafting: null,
  answering: new Set<string>(),
  handedOverAsked: new Set<string>(),
  permissionAnswering: new Map(),
  permissionAnswered: new Set<string>(),
  permissionRefused: new Map(),
  permissionEpoch: 0,
  permissionDecided: new Map(),
  permissionHover: null,

  hoverPermission(hover) {
    set({ permissionHover: hover });
  },
  answered: {},
  ...idle,

  hearLive({ runId, text }) {
    const was = get().live[runId];
    const heard = get().liveHeard + 1;
    if (!text && !was) return set({ liveHeard: heard });
    set({ liveHeard: heard, live: { ...get().live, [runId]: text ? { text, ended: false } : { text: was.text, ended: true, endedAt: heard } } });
  },

  settleLive(id, from) {
    // A read that began before the block ended may not hold its row.
    const block = get().live[id];
    if (!block?.ended || (block.endedAt ?? 0) > from) return;
    const { [id]: _settled, ...rest } = get().live;
    set({ live: rest });
  },

  init(backend) {
    get().dispose();
    set({ backend, ...idle, status: "loading" });
    const offChanged = backend.onRunsChanged(() => void get().reload());
    const offOpen = backend.onOpenRun((id) => (noticeOpener ? noticeOpener(id) : get().openRun(id)));
    const offLive = backend.onRunText((live) => get().hearLive(live));
    stop = () => (offChanged(), offOpen(), offLive());
    void get().reload();
  },

  dispose() {
    stop?.();
    stop = null;
    seq++;
    life++;
    // An answer still on its way belongs to the backend being left: its mark goes with it, or the request could not be
    // answered again on a return there.
    set({ backend: null, ...idle, permissionAnswering: new Map(), permissionRefused: new Map(), permissionHover: null });
  },

  async reload() {
    const { backend } = get();
    if (!backend) return;
    const mine = ++seq;
    // Not a race on the call itself: an answer that arrives late still replaces the error.
    const watchdog = setTimeout(() => {
      if (mine === seq) set({ status: "error", error: "Reading your agents took too long." });
    }, LOAD_LIMIT_MS);
    try {
      const all = await backend.runsList();
      clearTimeout(watchdog);
      if (mine === seq) {
        const runs = all.filter((r) => !r.archivedAt);
        const moved = openRequestIds(runs) !== openRequestIds(get().runs);
        set({ live: liveOf(get().live, runs, get().sheet), runs, archived: all.filter((r) => r.archivedAt), status: "ready", error: null, dismissed: forgetRecovered(get().dismissed, runs), ...(moved ? { permissionEpoch: get().permissionEpoch + 1 } : {}) });
        forgetSettledAnswers(runs);
        announceFailedLaunches(get, set);
      }
    } catch (e) {
      clearTimeout(watchdog);
      if (mine === seq) set({ status: "error", error: messageOf(e) });
    }
  },

  recover() {
    const backend = get().backend ?? useWorkspace.getState().backend;
    if (!backend) return;
    if (get().backend !== backend) return get().init(backend);
    set({ status: "loading", error: null });
    void get().reload();
  },

  setFilter: (patch) => set((s) => ({ filters: { ...s.filters, ...patch } })),
  clearFilters: () => set({ filters: NO_FILTERS }),
  select: (selectedId) => set({ selectedId }),

  openRun(id, opts) {
    const filters = opts?.stay ? get().filters : NO_FILTERS;
    set({ selectedId: id, filters, sheet: { type: "run", id }, browseOrder: liveOrder({ ...get(), filters }) });
    const tabs = useTabs.getState();
    if (!opts?.stay || tabs.route === "settings" || tabs.route === "activity") tabs.setRoute("agents");
  },

  openSafety: () => set({ sheet: { type: "safety" }, browseOrder: null }),
  closeSheet: () => set({ sheet: null, browseOrder: null }),

  showDraft(item) {
    get().closeSheet();
    if (item) openDraftsOn(item);
  },
  browse(delta) {
    const { sheet, browseOrder } = get();
    if (sheet?.type !== "run") return;
    const next = stepRun(browseList(browseOrder, liveOrder(get())), sheet.id, delta);
    if (next) set({ selectedId: next, sheet: { type: "run", id: next } });
  },

  async stop(id) {
    const { backend } = get();
    if (!backend) return;
    try {
      await backend.runsStop(id);
    } catch (e) {
      useToasts.getState().push(`Couldn't stop it: ${messageOf(e)}`);
    }
    void get().reload();
  },

  async setModel(id, choice) {
    const { backend } = get();
    if (!backend) return;
    try {
      await backend.runsSetModel(id, choice);
    } catch (e) {
      useToasts.getState().push(`Couldn't change what it runs on: ${messageOf(e)}`);
    }
    void get().reload();
  },

  async startNow(id) {
    const { backend } = get();
    if (!backend) return;
    try {
      const run = await backend.runsStartNow(id);
      if (run.state === "queued" && run.waitReason) useToasts.getState().push(`${run.waitReason} It starts on its own once that changes.`, "info");
      else if (run.state === "queued" && run.slotWaitSince) useToasts.getState().push("Every slot is taken, so it waits and starts when one of the running agents finishes.", "info");
    } catch (e) {
      useToasts.getState().push(`Couldn't start it: ${messageOf(e)}`);
    }
    void get().reload();
  },

  async answer(id, text, options) {
    const { backend, answering } = get();
    if (!backend || answering.has(id)) return false;
    set({ answering: new Set([...answering, id]) });
    const asked = (on: boolean) => set({ handedOverAsked: new Set([...get().handedOverAsked].filter((x) => x !== id).concat(on ? [id] : [])) });
    // A run Resume here took back has no question: what you send is a message.
    const message = !!get().runs.find((r) => r.id === id)?.resumedHere;
    try {
      const run = await backend.runsAnswer(id, text, options);
      set({ answered: { ...get().answered, [id]: run.lastProgressAt } });
      asked(false);
      useToasts.getState().push(message ? "Message sent. Only the agent sees it; nothing goes to Jira." : `${answerSentText(run)} Only the agent sees your answer; nothing goes to Jira.`, "info");
      return true;
    } catch (e) {
      // The answer box asks whether you took it back, so a toast would only repeat it.
      if (messageOf(e).includes(HANDED_OVER_ASK)) asked(true);
      else useToasts.getState().push(`Couldn't send the answer: ${messageOf(e)}`);
      return false;
    } finally {
      set({ answering: new Set([...get().answering].filter((x) => x !== id)) });
      void get().reload();
    }
  },

  async answerPermission(id, request, decision) {
    const { backend, permissionAnswering, permissionAnswered } = get();
    const key = answeringKey(id, request);
    if (!backend || permissionAnswering.has(key) || permissionAnswered.has(key)) return false;
    // Every Allow after this one needs a fresh aim, wherever it is on the page.
    noteAnswer();
    const refused = new Map(get().permissionRefused);
    refused.delete(key);
    set({ permissionAnswering: new Map([...permissionAnswering, [key, decision]]), permissionRefused: refused });
    // An answer that settles after the store moved to another backend belongs to the old one, and touches nothing now.
    const mine = life;
    const same = () => life === mine && get().backend === backend;
    try {
      await backend.runsAnswerPermission(id, request, decision);
      if (!same()) return true;
      // Request ids are the harness's and never come back, so the key stays: the item is gone by the next read.
      set({ permissionAnswered: new Set([...get().permissionAnswered, key]), permissionDecided: new Map([...get().permissionDecided, [key, decision]]), permissionEpoch: get().permissionEpoch + 1 });
      return true;
    } catch (e) {
      if (!same()) return false;
      // The item keeps the reason until the next answer: a toast alone goes away.
      set({ permissionRefused: new Map([...get().permissionRefused, [key, messageOf(e)]]) });
      useToasts.getState().push(`Couldn't ${decision} it: ${messageOf(e)}`);
      return false;
    } finally {
      if (same()) {
        const left = new Map(get().permissionAnswering);
        left.delete(key);
        set({ permissionAnswering: left });
        void get().reload();
      }
    }
  },

  async adoptSession(id, session) {
    const { backend } = get();
    if (!backend) return;
    try {
      await backend.runsAdoptSession(id, session);
      useToasts.getState().push(`Adopted session ${session.slice(0, 8)}. Gossamr follows that session from here.`, "info");
    } catch (e) {
      useToasts.getState().push(`Couldn't adopt the session: ${messageOf(e)}`);
    }
    void get().reload();
  },

  async retryLaunch(id, options) {
    const { backend } = get();
    if (!backend) return;
    const trust = !!options?.trust;
    if (trust) set({ trusting: new Set([...get().trusting, id]) });
    const refuse = (why: string | null) => {
      const refused = new Map(get().trustRefused);
      if (why) refused.set(id, why);
      else refused.delete(id);
      set({ trustRefused: refused });
    };
    try {
      const before = get().runs.find((r) => r.id === id);
      const after = await backend.runsRetryLaunch(id, trust ? { trust: true } : undefined);
      const help = after.state === "failed" ? failureHelp(after, null, instanceOf(useWorkspace.getState().connections, after.runsOn?.instanceId ?? DEFAULT_INSTANCE)) : null;
      const again = !!help?.retryNeedsTerminal && help.kind === before?.failure?.type;
      if (trust) refuse(again ? STILL_UNTRUSTED : null);
      if (!again && get().terminalOpened.has(id)) {
        const opened = new Set(get().terminalOpened);
        opened.delete(id);
        set({ terminalOpened: opened });
      }
      if (after.state === "failed" && !(trust && again)) {
        useToasts.getState().push(again ? `Still blocked: ${help.summary} Finish the step in Terminal, then retry.` : `It failed again: ${after.error ?? "no reason was given"}`);
      }
    } catch (e) {
      if (trust) refuse(messageOf(e));
      else useToasts.getState().push(`Couldn't retry the launch: ${messageOf(e)}`);
    } finally {
      if (trust) {
        const trusting = new Set(get().trusting);
        trusting.delete(id);
        set({ trusting });
      }
    }
    void get().reload();
  },

  async fix(id, act) {
    const { backend } = get();
    if (!backend) return;
    try {
      if (act === "install") {
        const on = get().runs.find((r) => r.id === id)?.runsOn?.instanceId ?? DEFAULT_INSTANCE;
        return await backend.openUrl(installUrl(instanceOf(useWorkspace.getState().connections, on)));
      }
      if (act === "trust") return await get().retryLaunch(id, { trust: true });
      const run = get().runs.find((r) => r.id === id);
      const failure = run?.failure;
      const instanceId = run?.runsOn?.instanceId ?? DEFAULT_INSTANCE;
      // Take over may mark the run handed over with no event of its own: the store reads it again either way.
      if (failure?.type === "versionNotSupported") await backend.runsTakeOver(id).finally(() => void get().reload());
      else if (failure?.type === "modeRefused") await backend.runsAcceptMode(id, failure.mode);
      else if (failure?.type === "notSignedIn")
        // A CLI that signs in from inside a session (Claude's /login) opens in the run's own folder; another signs in with its own command.
        await (providerKind(instanceOf(useWorkspace.getState().connections, instanceId).driver)?.signInInSession ? backend.runsSignIn(id) : backend.connectionOpenTerminal(instanceId));
      else await backend.runsTrustFolder(id);
      get().noteCopied(id);
    } catch (e) {
      useToasts.getState().push(`Couldn't open ${act === "install" ? "the install page" : "Terminal"}: ${messageOf(e)}`);
    }
  },

  noteCopied(id) {
    if (!get().terminalOpened.has(id)) set({ terminalOpened: new Set([...get().terminalOpened, id]) });
  },

  dismiss(id) {
    const before = get().dismissed;
    if (before.has(id)) return;
    const kept = new Set([...before, id].slice(-DISMISSED_KEPT));
    writeStored(DISMISSED_KEY, [...kept]);
    set({ dismissed: kept });
    // A quiet spell is remembered as `quiet:<run id>@<last progress>`; the run is the part between.
    const quiet = id.startsWith("quiet:");
    const runId = quiet ? id.slice("quiet:".length).split("@")[0] : id;
    const run = get().runs.find((r) => r.id === runId);
    const name = labelsByRun(get().runs).get(runId) ?? run?.item?.key ?? "the run";
    // Local only: nothing reached the run, so it can be put back exactly.
    offerUndo({ what: quiet ? "keep waiting" : "dismiss", text: quiet ? `Waiting on ${name}; it is out of Needs you for now.` : `Dismissed ${name} from Needs you.`, undone: `${name} is back in Needs you.`, undo: async () => get().undismiss(id, before) });
  },

  undismiss(id, before) {
    const now = get().dismissed;
    if (!now.has(id)) return;
    // What it was before the dismissal, plus anything dismissed since.
    const had = before ?? new Set<string>();
    const kept = new Set([...had, ...[...now].filter((x) => x !== id && !had.has(x))].slice(-DISMISSED_KEPT));
    writeStored(DISMISSED_KEY, [...kept]);
    set({ dismissed: kept });
  },

  async attach(id) {
    const { backend } = get();
    if (!backend) return;
    try {
      await backend.runsAttach(id);
    } catch (e) {
      useToasts.getState().push(`Couldn't open Terminal: ${messageOf(e)}`);
    }
  },

  async takeOver(id) {
    const { backend } = get();
    if (!backend) return;
    try {
      await backend.runsTakeOver(id);
    } catch (e) {
      useToasts.getState().push(`Couldn't take it over in Terminal: ${messageOf(e)}`);
    }
    void get().reload();
  },

  async takeBack(id) {
    const { backend } = get();
    if (!backend) return false;
    try {
      await backend.runsTakeBack(id);
      useToasts.getState().push(RESUMED_HERE, "info");
      return true;
    } catch (e) {
      useToasts.getState().push(`Couldn't resume it here: ${messageOf(e)}`);
      return false;
    } finally {
      void get().reload();
    }
  },

  async stopAll() {
    const { backend, stopping } = get();
    if (!backend || stopping) return;
    set({ stopping: true });
    try {
      const { stopped, failed, waiting = 0 } = await backend.runsStopAll();
      const text = `Stopped ${stopAllText(stopped, waiting)}`;
      useToasts.getState().push(failed ? `${text}. ${failed} couldn't be stopped.` : text, failed ? "error" : "info");
    } catch (e) {
      useToasts.getState().push(`Couldn't stop the agents: ${messageOf(e)}`);
    } finally {
      set({ stopping: false });
      void get().reload();
    }
  },

  async cleanup(id) {
    const { backend } = get();
    if (!backend) return null;
    try {
      return await backend.runsCleanup(id);
    } catch (e) {
      useToasts.getState().push(`Couldn't clean it up: ${messageOf(e)}`);
      return null;
    } finally {
      void get().reload();
    }
  },

  async cleanupAll(ids) {
    const tally = { removed: 0, refused: [] as string[] };
    for (const id of ids) {
      const result = await get().cleanup(id);
      if (result?.type === "removed") tally.removed++;
      else if (result?.type === "refused") tally.refused.push(result.message);
    }
    return tally;
  },

  setArchivedOpen: (archivedOpen) => set({ archivedOpen }),

  async archive(ids) {
    const { backend } = get();
    if (!backend || !ids.length) return false;
    try {
      const done = await backend.runsArchive([...ids]);
      if (done.length) offerRestore(get, done, done.length === 1 ? `Archived ${labelsByRun(get().runs).get(done[0]) ?? get().runs.find((r) => r.id === done[0])?.item?.key ?? "the run"}.` : `Archived ${done.length} runs.`);
      return done.length > 0;
    } catch (e) {
      useToasts.getState().push(`Couldn't archive it: ${messageOf(e)}`);
      return false;
    } finally {
      void get().reload();
    }
  },

  async restore(id) {
    const { backend } = get();
    if (!backend) return;
    try {
      await backend.runsRestore(id);
    } catch (e) {
      useToasts.getState().push(`Couldn't restore it: ${messageOf(e)}`);
    }
    void get().reload();
  },

  async clearFinished(filter) {
    const { backend } = get();
    if (!backend) return 0;
    try {
      const done = await backend.runsClear(filter);
      if (done.length) offerRestore(get, done, `${clearSentence({ ids: done }, filter).replace(/^Archive/, "Archived")}.`);
      else useToasts.getState().push("Nothing was archived.", "info");
      return done.length;
    } catch (e) {
      useToasts.getState().push(`Couldn't clear them: ${messageOf(e)}`);
      return 0;
    } finally {
      void get().reload();
    }
  },

  async deleteArchived(id, removeWorktree) {
    const { backend } = get();
    if (!backend) return null;
    try {
      return await backend.runsDelete(id, removeWorktree);
    } catch (e) {
      useToasts.getState().push(`Couldn't delete it: ${messageOf(e)}`);
      return null;
    } finally {
      void get().reload();
    }
  },
}));
