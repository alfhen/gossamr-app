import { describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { MockBackend } from "../backend/mock";
import type { Proposal, Run, WorkstreamView } from "../types";
import { HINTS, keyHint } from "./keyMap";
import { entryLabel, timelineDrafts, timelineRuns, withTicket } from "./Timeline";
import { ENTRY_FOCUS, TYPED_MS, anchoredScrollTop, followsEnd, holdsPlace, nearBottom, firstShowing, ownTurnEnded, takesText, typingIn, readingAnchor, revealEntry, stepIndex, timelineKeyAction, timelineStop, upToTimeline } from "./timelineKeys";
import { TimelineFilterBar } from "./TimelineFilterBar";

const press = (key: string, mods: { shiftKey?: boolean; metaKey?: boolean } = {}) => ({ key, ...mods });

describe("the timeline's keys", () => {
  it("j and k (and the arrows) move from an entry's stop, whatever the entry is", () => {
    for (const kind of ["said", "pip", "run", "draft", "audit"]) {
      expect(timelineKeyAction(press("j"), true, kind)).toEqual({ type: "move", by: 1 });
      expect(timelineKeyAction(press("ArrowDown"), true, kind)).toEqual({ type: "move", by: 1 });
      expect(timelineKeyAction(press("k"), true, kind)).toEqual({ type: "move", by: -1 });
      expect(timelineKeyAction(press("ArrowUp"), true, kind)).toEqual({ type: "move", by: -1 });
    }
  });

  it("Enter and o open a line; a run's row opens itself on Enter, and a draft's card takes both", () => {
    for (const kind of ["said", "pip", "audit"]) {
      expect(timelineKeyAction(press("Enter"), true, kind)).toEqual({ type: "open" });
      expect(timelineKeyAction(press("o"), true, kind)).toEqual({ type: "open" });
    }
    expect(timelineKeyAction(press("Enter"), true, "run")).toBeNull();
    expect(timelineKeyAction(press("o"), true, "run")).toEqual({ type: "open" });
    expect(timelineKeyAction(press("Enter"), true, "draft")).toBeNull();
    expect(timelineKeyAction(press("o"), true, "draft")).toBeNull();
  });

  it("opens the Pip pane's run card on Enter too, since the card has no Enter of its own", () => {
    expect(timelineKeyAction(press("Enter"), true, "run", false)).toEqual({ type: "open" });
    expect(timelineKeyAction(press("o"), true, "run", false)).toEqual({ type: "open" });
    // A draft's card keeps its own keys there too.
    expect(timelineKeyAction(press("Enter"), true, "draft", false)).toBeNull();
  });

  it("leaves a key pressed inside an entry (a button, a field) or with a modifier, and every other key, alone", () => {
    expect(timelineKeyAction(press("j"), false, "audit")).toBeNull();
    expect(timelineKeyAction(press("j", { shiftKey: true }), true, "audit")).toBeNull();
    expect(timelineKeyAction(press("o", { metaKey: true }), true, "audit")).toBeNull();
    for (const k of ["a", "d", "s", "e", "x", "Escape"]) expect(timelineKeyAction(press(k), true, "audit")).toBeNull();
  });

  it("steps within the list: from none j starts at the top and k at the bottom; at either end it stays", () => {
    expect(stepIndex(-1, 4, 1)).toBe(0);
    expect(stepIndex(-1, 4, -1)).toBe(3);
    expect(stepIndex(1, 4, 1)).toBe(2);
    expect(stepIndex(3, 4, 1)).toBe(3);
    expect(stepIndex(0, 4, -1)).toBe(0);
    expect(stepIndex(-1, 0, 1)).toBe(-1);
  });

  it("stands on a draft's card or a run's row, else on the entry itself", () => {
    const card = { id: "card" };
    const entry = (kind: string, inner: unknown) => ({ getAttribute: (n: string) => (n === "data-kind" ? kind : null), querySelector: vi.fn(() => inner) });
    expect(timelineStop(entry("draft", card) as never)).toBe(card);
    expect(timelineStop(entry("run", card) as never)).toBe(card);
    const audit = entry("audit", card);
    expect(timelineStop(audit as never)).toBe(audit);
    const bare = entry("draft", null);
    expect(timelineStop(bare as never)).toBe(bare);
  });

  it("ArrowUp from the empty input goes to the newest entry; never with text typed or no timeline", () => {
    const focus = vi.fn();
    const last = { getAttribute: () => "audit", querySelector: () => null, focus };
    const root = { querySelectorAll: () => [{ getAttribute: () => "audit", querySelector: () => null, focus: vi.fn() }, last] };
    const ev = { key: "ArrowUp", preventDefault: vi.fn() };
    expect(upToTimeline(ev, "", root)).toBe(true);
    expect(focus).toHaveBeenCalled();
    expect(ev.preventDefault).toHaveBeenCalled();
    expect(upToTimeline({ key: "ArrowUp", preventDefault: vi.fn() }, "typing", root)).toBe(false);
    expect(upToTimeline({ key: "ArrowUp", preventDefault: vi.fn() }, "", { querySelectorAll: () => [] })).toBe(false);
    expect(upToTimeline({ key: "k", preventDefault: vi.fn() }, "", root)).toBe(false);
  });

  it("names its keys in the footer from the one model", () => {
    expect(keyHint("timeline")).toBe("j k move through the timeline · ↵ o open");
    expect(HINTS.timeline).toHaveLength(2);
  });
});

describe("the filter bar", () => {
  it("presses the filter shown and names each, with counts when given", () => {
    const html = renderToStaticMarkup(createElement(TimelineFilterBar, { value: "runs", onChange: () => {}, counts: { all: 7, runs: 2, drafts: 3, decisions: 1 } }));
    expect(html).toContain('aria-label="Timeline filter"');
    expect(html).toMatch(/aria-pressed="true"[^>]*data-filter="runs"/);
    expect((html.match(/aria-pressed="false"/g) ?? []).length).toBe(3);
    for (const label of ["All", "Runs", "Drafts", "Decisions"]) expect(html).toMatch(new RegExp(`>${label} <span data-filter-count`));
    expect(html).toContain(">2<");
  });

  it("names the pane's filter its own, so it never reads as the main timeline's", () => {
    const html = renderToStaticMarkup(createElement(TimelineFilterBar, { value: "all", onChange: () => {}, label: "Filter" }));
    expect(html).toContain('aria-label="Filter"');
    expect(html).not.toContain("Timeline filter");
  });

});

describe("what a conversation's timeline holds", () => {
  const backend = new MockBackend();
  const runs = backend.runs.list();
  const view = (id: string, runIds: string[]): WorkstreamView => ({ workstream: { id, itemKey: "CA-401" }, runs: runIds }) as unknown as WorkstreamView;

  it("a workstream's own runs; in General, those in no workstream", () => {
    const own = { ...runs[0], id: "own", spec: { ...runs[0].spec, workstream: "ws-1" } } as Run;
    const linked = { ...runs[0], id: "linked", spec: { ...runs[0].spec, workstream: null } } as Run;
    const free = { ...runs[0], id: "free", spec: { ...runs[0].spec, workstream: null } } as Run;
    const other = { ...runs[0], id: "other", spec: { ...runs[0].spec, workstream: "ws-2" } } as Run;
    const all = [own, linked, free, other];
    expect(timelineRuns(all, view("ws-1", ["linked"])).map((r) => r.id)).toEqual(["own", "linked"]);
    expect(timelineRuns(all, null).map((r) => r.id)).toEqual(["linked", "free"]);
  });

  it("a workstream's drafts as its conversation shows them; in General, those in no workstream, Pip's answers here, and every one waiting", () => {
    const p = (id: string, state: Proposal["state"]["type"], origin: Proposal["origin"]) => ({ id, state: { type: state }, origin, intent: { type: "comment" } }) as unknown as Proposal;
    const loose = p("loose", "applied", { type: "board" });
    const mine = p("mine", "applied", { type: "chat", requestId: "q1", workstream: "ws-1" });
    const waiting = p("waiting", "pending", { type: "run", runId: "r1", shortId: null, workstream: "ws-1" });
    const elsewhere = p("elsewhere", "skipped", { type: "run", runId: "r1", shortId: null, workstream: "ws-1" });
    const all = [loose, mine, waiting, elsewhere];
    expect(timelineDrafts(all, true, new Set())).toEqual(all);
    expect(timelineDrafts(all, false, new Set(["q1"])).map((x) => x.id)).toEqual(["loose", "mine", "waiting"]);
    expect(timelineDrafts(all, false, new Set()).map((x) => x.id)).toEqual(["loose", "waiting"]);
  });
});

describe("following the timeline's end", () => {
  const el = (scrollTop: number) => ({ scrollTop, scrollHeight: 1000, clientHeight: 400 });
  it("counts within 24px of the end as at it", () => {
    expect(nearBottom(el(600))).toBe(true);
    expect(nearBottom(el(580))).toBe(true);
    expect(nearBottom(el(500))).toBe(false);
  });
  it("follows while at the end, keeps a reader's place, and follows the person's own send", () => {
    const user = { kind: "user" as const };
    const wake = { kind: "wake" as const };
    expect(followsEnd(true, 2, [user, user])).toBe(true);
    expect(followsEnd(false, 2, [user, user])).toBe(false);
    expect(followsEnd(false, 2, [user, user, wake])).toBe(false);
    expect(followsEnd(false, 2, [user, user, {}])).toBe(true);
    expect(followsEnd(false, 0, [user])).toBe(true);
  });
  it("holds its place at the end while the person types, unless Pip is answering a turn of theirs, one just ended, or they just sent one", () => {
    const done = { requestId: "a", kind: "user" as const, status: "done" as const };
    const waking = { requestId: "w", kind: "wake" as const, status: "running" as const };
    const running = { requestId: "b", kind: "user" as const, status: "running" as const };
    expect(holdsPlace(true, [done, waking])).toBe(true);
    expect(holdsPlace(false, [done, waking])).toBe(false);
    expect(holdsPlace(true, [done, running])).toBe(false);
    expect(holdsPlace(true, [done, { ...running, status: "queued" }])).toBe(false);
    expect(holdsPlace(true, [done, { ...running, status: "failed" }], true)).toBe(false);
    expect(followsEnd(true, 1, [done], true)).toBe(false);
    expect(followsEnd(true, 1, [done], false)).toBe(true);
    expect(followsEnd(true, 1, [done, waking], true)).toBe(false);
    expect(followsEnd(false, 1, [done, running], true)).toBe(true);
  });
  it("counts a turn of the person's as ended whether it was done or failed, and never a wake", () => {
    const running = { requestId: "b", kind: "user" as const, status: "running" as const };
    expect(ownTurnEnded([running], [{ ...running, status: "failed" }])).toBe(true);
    expect(ownTurnEnded([{ ...running, status: "queued" }], [{ ...running, status: "done" }])).toBe(true);
    expect(ownTurnEnded([running], [running])).toBe(false);
    expect(ownTurnEnded([{ ...running, kind: "wake" }], [{ ...running, kind: "wake", status: "done" }])).toBe(false);
    expect(ownTurnEnded([], [{ ...running, status: "done" }])).toBe(false);
  });
});

describe("what counts as typing", () => {
  const field = (tagName: string, value = "", type?: string) => ({ tagName, value, type });
  it("is a text field only: not a checkbox, radio, select or button", () => {
    expect(takesText(field("TEXTAREA", "", "textarea"))).toBe(true);
    expect(takesText(field("INPUT", "", "text"))).toBe(true);
    expect(takesText(field("INPUT"))).toBe(true);
    expect(takesText(field("INPUT", "", "search"))).toBe(true);
    expect(takesText({ tagName: "DIV", isContentEditable: true })).toBe(true);
    for (const type of ["checkbox", "radio", "button", "file"]) expect(takesText(field("INPUT", "on", type))).toBe(false);
    expect(takesText(field("SELECT", "a", "select-one"))).toBe(false);
    expect(takesText(null)).toBe(false);
  });
  it("is a field holding text, or an empty one a key was pressed in a moment ago", () => {
    const box = field("TEXTAREA", "", "textarea");
    expect(typingIn(field("TEXTAREA", "half", "textarea"), null, 0)).toBe(true);
    expect(typingIn(box, null, 0)).toBe(false);
    expect(typingIn(box, { el: box, at: 1_000 }, 1_000 + TYPED_MS - 1)).toBe(true);
    expect(typingIn(box, { el: box, at: 1_000 }, 1_000 + TYPED_MS)).toBe(false);
    expect(typingIn(box, { el: field("INPUT"), at: 1_000 }, 1_001)).toBe(false);
    expect(typingIn(field("INPUT", "on", "checkbox"), null, 0)).toBe(false);
  });
});

describe("an entry's focus ring and reveal", () => {
  it("draws the ring with a solid style and clears the chips row below", () => {
    expect(ENTRY_FOCUS).toContain("focus-visible:outline-solid");
    expect(ENTRY_FOCUS).toContain("scroll-mb-14");
  });

  it("scrolls an entry that took focus itself into view, and leaves a card or button inside it to scroll itself", () => {
    const scrollIntoView = vi.fn();
    const li = { scrollIntoView };
    revealEntry({ target: li, currentTarget: li });
    expect(scrollIntoView).toHaveBeenCalledWith({ block: "nearest" });
    scrollIntoView.mockClear();
    revealEntry({ target: {}, currentTarget: li });
    expect(scrollIntoView).not.toHaveBeenCalled();
  });
});

describe("keeping the entry being read in place", () => {
  const rows = [
    { key: "a", top: -300, bottom: -20 },
    { key: "b", top: -20, bottom: 180 },
    { key: "c", top: 180, bottom: 400 },
  ];

  it("anchors on the first entry still showing under the scroller's top, with its offset", () => {
    expect(readingAnchor(0, rows)).toEqual({ key: "b", offset: -20 });
    expect(readingAnchor(1000, rows)).toBeNull();
  });

  it("scrolls by however far that entry moved, so a card above collapsing does not carry the reader off", () => {
    const anchor = { key: "b", offset: -20 };
    // The entry above shrank by 150: b now sits at -170, so the scroller moves up by 150 to put it back.
    expect(anchoredScrollTop(500, anchor, -170, 0)).toBe(350);
    // Nothing moved: nothing to do.
    expect(anchoredScrollTop(500, anchor, -20, 0)).toBe(500);
    // Never past the top.
    expect(anchoredScrollTop(10, anchor, -170, 0)).toBe(0);
  });
});

describe("firstShowing", () => {
  const bottoms = [10, 20, 30, 40, 50];
  it("finds the first entry whose bottom is below the top, reading only a few", () => {
    const read = vi.fn((i: number) => bottoms[i]);
    expect(firstShowing(5, read, 25)).toBe(2);
    expect(read.mock.calls.length).toBeLessThan(5);
    expect(firstShowing(5, (i) => bottoms[i], -1)).toBe(0);
    expect(firstShowing(5, (i) => bottoms[i], 50)).toBe(5);
    expect(firstShowing(0, () => 0, 0)).toBe(0);
  });
});

describe("entryLabel", () => {
  const base = { kind: "audit", text: "Agent R1 started on CA-1" } as const;
  it("is the entry's sentence, and nothing for what is said in the conversation", () => {
    expect(entryLabel(base)).toBe("Agent R1 started on CA-1");
    expect(entryLabel({ ...base, kind: "said" })).toBeUndefined();
  });

  it("names the ticket, so a row read alone is not a bare sentence (G32)", () => {
    expect(entryLabel({ ...base, text: "You paused the workstream", ticketKey: "CA-1" })).toBe("CA-1: You paused the workstream");
    expect(entryLabel({ ...base, text: "You paused the workstream", ticketKey: null })).toBe("You paused the workstream");
    expect(withTicket("Agent R1 started on CA-1", "CA-1")).toBe("Agent R1 started on CA-1");
  });

  it("names a project item by its key's end, and not again where the sentence names it either way", () => {
    const id = "PVTI_lADOBx9kQs4AxYz7zgRm1abc123";
    expect(withTicket("You paused the workstream", id)).toBe("…abc123: You paused the workstream");
    expect(withTicket("Pip drafted a comment on …abc123", id)).toBe("Pip drafted a comment on …abc123");
    expect(withTicket(`Agent R1 started on ${id}`, id)).toBe(`Agent R1 started on ${id}`);
  });
});
