import { create } from "zustand";
import type { ScreenContext, WorkFilter } from "../types";
import { usePrefs } from "./prefs";
import { activeTab, useTabs } from "./tabsStore";

/** A filter Pip put on a tab, with what it replaced, so the person can take it back. */
export interface PipFiltered {
  tabId: string;
  before: WorkFilter;
  beforeTitle: string | null;
  filter: WorkFilter;
  note: string;
  /** The question that asked for it, when one did. */
  requestId?: string | null;
}

/** Where a filter Pip applied stands: in place, taken back, or no longer the person's to undo because they changed the tab since. */
export type AppliedState = "applied" | "undone" | "changed" | "gone";

interface PipState {
  /** The last filter Pip put on a tab; drives the line under the filter bar. */
  filtered: PipFiltered | null;
  /** Every filter Pip applied for a question in the pane, by request, with whether it was taken back. */
  applied: Record<string, PipFiltered & { undone: boolean }>;
  /** Set while the context is pinned to this snapshot instead of following the screen. */
  pinned: ScreenContext | null;
  /** The Jira connection picked in the drawer, for a conversation with no ticket. */
  drawerConnection: string | null;
  /** Text the person selected in the peek sheet to ask about. */
  quote: string | null;
  /** A prompt waiting to land in the pane's input, in place of what is there or, with `append`, after it. */
  prefill: { text: string; append?: boolean } | null;
  /** A question chosen outside the composer, for the composer of `conversation` to ask as if typed. */
  asking: { conversation: string; text: string } | null;
  /**
   * The question Pip asked that the next message answers: its workstream and `seq`. Set only by the person choosing to
   * answer it, from its card or the answer box; a message sent without it is a new one and leaves the question open.
   */
  answering: PipAnswering | null;
  applyFilter(filter: WorkFilter, note: string, requestId?: string): void;
  undoFilter(): void;
  clearFiltered(): void;
  undoApplied(requestId: string): void;
  redoApplied(requestId: string): void;
  setPinned(context: ScreenContext | null): void;
  setDrawerConnection(connectionId: string | null): void;
  askAbout(text: string): void;
  clearQuote(): void;
  /** Opens the pane with `text` in the input, unsent. */
  openWith(text: string): void;
  /** Adds text to the end of the pane's input, as typing that landed on a draft card does. */
  typeOn(text: string): void;
  clearPrefill(): void;
  /** Asks `text` in `conversation` through its composer. */
  askIn(conversation: string, text: string): void;
  clearAsking(): void;
  /** The next message in workstream `workstream` answers the question Pip asked there on audit line `seq`. */
  answer(workstream: string, seq: number): void;
  /** The next message is a new one, not an answer. */
  dropAnswer(): void;
}

export interface PipAnswering {
  workstream: string;
  seq: number;
}

const showPip = () => usePrefs.getState().setPipOpen(true);

const setTabFilter = (tabId: string, filter: WorkFilter, title: string | null) =>
  useTabs.setState((s) => ({ tabs: s.tabs.map((t) => (t.id === tabId ? { ...t, filter, title } : t)) }));

export const usePip = create<PipState>((set, get) => ({
  filtered: null,
  applied: {},
  pinned: null,
  drawerConnection: null,
  quote: null,
  prefill: null,
  asking: null,
  answering: null,

  applyFilter(filter, note, requestId) {
    const tabs = useTabs.getState();
    const tab = activeTab(tabs);
    const filtered: PipFiltered = { tabId: tab.id, before: tab.filter, beforeTitle: tab.title, filter, note, requestId: requestId ?? null };
    set((s) => ({ filtered, applied: requestId ? { ...s.applied, [requestId]: { ...filtered, undone: false } } : s.applied }));
    tabs.setFilter(filter);
    // Agents stays where it is: the filter waits on the workspace tab for when the person goes there.
    if (tabs.route !== "agents") tabs.setRoute("workspace");
  },

  undoFilter() {
    const f = get().filtered;
    if (!f) return;
    setTabFilter(f.tabId, f.before, f.beforeTitle);
    set((s) => ({ filtered: null, applied: f.requestId && s.applied[f.requestId] ? { ...s.applied, [f.requestId]: { ...s.applied[f.requestId], undone: true } } : s.applied }));
  },

  clearFiltered: () => set({ filtered: null }),

  undoApplied(requestId) {
    const a = get().applied[requestId];
    if (!a || a.undone) return;
    setTabFilter(a.tabId, a.before, a.beforeTitle);
    set((s) => ({ applied: { ...s.applied, [requestId]: { ...a, undone: true } }, filtered: s.filtered?.requestId === requestId ? null : s.filtered }));
  },

  redoApplied(requestId) {
    const a = get().applied[requestId];
    if (!a?.undone || !useTabs.getState().tabs.some((t) => t.id === a.tabId)) return;
    setTabFilter(a.tabId, a.filter, null);
    set((s) => ({ applied: { ...s.applied, [requestId]: { ...a, undone: false } }, filtered: { ...a, requestId } }));
  },

  setPinned: (pinned) => set({ pinned }),
  setDrawerConnection: (drawerConnection) => set({ drawerConnection }),
  askAbout(text) {
    set({ quote: text });
    showPip();
  },
  clearQuote: () => set({ quote: null }),
  openWith(text) {
    set({ prefill: { text } });
    showPip();
  },
  typeOn: (text) => set((s) => ({ prefill: s.prefill ? { ...s.prefill, text: s.prefill.text + text } : { text, append: true } })),
  clearPrefill: () => set({ prefill: null }),
  askIn: (conversation, text) => set({ asking: { conversation, text } }),
  clearAsking: () => set({ asking: null }),
  answer: (workstream, seq) => set({ answering: { workstream, seq } }),
  dropAnswer: () => set({ answering: null }),
}));

// A choice to answer is made in the open pane. Closing it takes the choice back, so after reopening it, perhaps on rows
// selected meanwhile, a message is a new one until the person chooses to answer again.
usePrefs.subscribe((now, before) => {
  if (before.pipOpen && !now.pipOpen && usePip.getState().answering) usePip.getState().dropAnswer();
});

const sameFilter = (a: WorkFilter, b: WorkFilter) => JSON.stringify(a) === JSON.stringify(b);

/** Whether the note still describes the tab: the person may have changed the filter by hand since. */
export const isStillFiltered = (f: PipFiltered | null, tab: { id: string; filter: WorkFilter }): f is PipFiltered =>
  !!f && f.tabId === tab.id && sameFilter(f.filter, tab.filter);

/** What a card in the conversation should offer for a filter Pip applied, given the tabs as they are now. */
export function appliedState(a: { tabId: string; filter: WorkFilter; before: WorkFilter; undone: boolean }, tabs: readonly { id: string; filter: WorkFilter }[]): AppliedState {
  const tab = tabs.find((t) => t.id === a.tabId);
  if (!tab) return "gone";
  if (a.undone) return sameFilter(tab.filter, a.before) ? "undone" : "changed";
  return sameFilter(tab.filter, a.filter) ? "applied" : "changed";
}

/** Forgets what belonged to the previous account: filters Pip put on tabs and any pinned context. */
export function resetPip() {
  usePip.setState({ filtered: null, applied: {}, pinned: null, drawerConnection: null, quote: null, answering: null });
}
