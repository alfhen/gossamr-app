import { keyIntent } from "./keyMap";

/** An entry of a workstream's timeline, as the keyboard finds it. */
export const TIMELINE_ENTRY = "[data-timeline-entry]";

interface EntryLike {
  getAttribute(name: string): string | null;
  querySelector(selector: string): unknown;
}

/**
 * Where the keyboard stands on an entry: a draft's card (so its own keys, a approve, s skip, work there), a run's row, or
 * the entry itself for a turn or an audit line.
 */
export function timelineStop<T extends EntryLike>(entry: T): T {
  const kind = entry.getAttribute("data-kind");
  const inner = kind === "draft" ? entry.querySelector("article[data-draft]") : kind === "run" ? entry.querySelector("article[data-run-id]") : null;
  return (inner as T | null) ?? entry;
}

/**
 * What every entry carries to show the keyboard is on it: the ring (`outline-solid`, as `outline-none` alone leaves the
 * ring's style off) and a bottom scroll margin the height of the chips row under the timeline, so the last entry clears it.
 */
export const ENTRY_FOCUS = "outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ws-pip scroll-mb-14";

/** Focus landing on an entry's own box (an audit line, a turn) brings it into view; a card or a row inside one scrolls itself. */
export function revealEntry(ev: { target: unknown; currentTarget: { scrollIntoView?(o: { block: "nearest" }): void } }) {
  if (ev.target === ev.currentTarget) ev.currentTarget.scrollIntoView?.({ block: "nearest" });
}

export type TimelineKeyAction = { type: "move"; by: 1 | -1 } | { type: "open" };

interface KeyLike {
  key: string;
  target?: unknown;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
}

/**
 * The one key model (`keyMap.ts`) on the timeline, with the keyboard on an entry's stop (`onStop`; a key pressed on a
 * button or a field inside an entry is that one's): j and k (or the arrows) move to the entry after or before, Enter and
 * o open what it is about. A draft's card opens itself on Enter and o, and a run's row on Enter, so only o is left for the
 * timeline there; `runOpensItself` false is a run's card that has no Enter of its own (the Pip pane's), which the timeline
 * opens on Enter too.
 */
export function timelineKeyAction(ev: KeyLike, onStop: boolean, kind: string | null, runOpensItself = true): TimelineKeyAction | null {
  if (!onStop) return null;
  const intent = keyIntent(ev);
  if (intent === "next") return { type: "move", by: 1 };
  if (intent === "prev") return { type: "move", by: -1 };
  if (intent !== "open") return null;
  // A draft's card opens itself on Enter and o; a run's row on Enter.
  if (kind === "draft") return null;
  if (kind === "run" && ev.key === "Enter" && runOpensItself) return null;
  return { type: "open" };
}

/** The index j or k goes to from `at` among `count` entries: from none, j starts at the top and k at the bottom; at either end it stays. */
export function stepIndex(at: number, count: number, by: 1 | -1): number {
  if (!count) return -1;
  if (at < 0) return by > 0 ? 0 : count - 1;
  return Math.min(count - 1, Math.max(0, at + by));
}

interface Focusable {
  focus(): void;
  scrollIntoView?(arg?: ScrollIntoViewOptions): void;
}

interface Root {
  querySelectorAll(selector: string): ArrayLike<unknown>;
}

/**
 * ArrowUp from an empty input with no draft waiting goes to the newest entry of the timeline, so the keyboard can walk it
 * back with k. False where there is no timeline (General's conversation in the Pip pane).
 */
export function upToTimeline(ev: KeyLike & { preventDefault(): void }, value: string, root: Root): boolean {
  if (ev.key !== "ArrowUp" || value !== "" || ev.metaKey || ev.ctrlKey || ev.altKey || ev.shiftKey) return false;
  const entries = Array.from(root.querySelectorAll(TIMELINE_ENTRY)) as (EntryLike & Focusable)[];
  const last = entries[entries.length - 1];
  if (!last) return false;
  ev.preventDefault();
  const stop = timelineStop(last);
  stop.focus();
  stop.scrollIntoView?.({ block: "nearest" });
  return true;
}

/** How close to the end, in pixels, still counts as reading the newest entries. */
export const BOTTOM_SLACK = 24;

/** Whether a scroller sits at (or within a few pixels of) its end. */
export const nearBottom = (el: { scrollTop: number; scrollHeight: number; clientHeight: number }) => el.scrollHeight - el.scrollTop - el.clientHeight <= BOTTOM_SLACK;

/** The entry the person is reading, and how far below the scroller's top its top sits (negative once it has scrolled partly past it). */
export interface ReadingAnchor {
  key: string;
  offset: number;
}

/**
 * The index of the first of `count` entries, in document order, whose bottom (read by `bottomAt`) is below `top`; `count` when none is. Entries stack,
 * so bottoms only grow and a binary search reads about log2(count) of them instead of all.
 */
export function firstShowing(count: number, bottomAt: (i: number) => number, top: number): number {
  let lo = 0;
  let hi = count;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (bottomAt(mid) > top) hi = mid;
    else lo = mid + 1;
  }
  return lo;
}

/** The first entry still showing at the scroller's `top`: the first whose bottom is below it. Null for none. */
export function readingAnchor(top: number, entries: readonly { key: string; top: number; bottom: number }[]): ReadingAnchor | null {
  const entry = entries.find((e) => e.bottom > top);
  return entry ? { key: entry.key, offset: entry.top - top } : null;
}

/** The scroll position that puts the anchor's entry, now at `entryTop`, back where it was under the scroller's `top`. */
export const anchoredScrollTop = (scrollTop: number, anchor: ReadingAnchor, entryTop: number, top: number) => Math.max(0, scrollTop + (entryTop - top - anchor.offset));

type TurnLike = { requestId?: string; kind?: "user" | "wake"; status?: "queued" | "running" | "done" | "failed" };

/** How long after a key pressed in a field it still counts as typing there, when the field is empty. */
export const TYPED_MS = 3_000;
/** How long the end is still followed after one of the person's own turns ends, so what it adds as it ends (a failure's alert) shows. */
export const OWN_END_MS = 1_500;

const TEXT_INPUTS = new Set(["", "text", "search", "email", "url", "tel", "password", "number"]);

/** Whether `el` takes text: a text area, an input of a text kind, or anything editable. Unlike `isTypingTarget`, not a checkbox, radio or select. */
export function takesText(el: unknown): boolean {
  if (!el || typeof el !== "object") return false;
  const f = el as { tagName?: unknown; type?: unknown; isContentEditable?: unknown };
  if (f.isContentEditable === true) return true;
  const tag = typeof f.tagName === "string" ? f.tagName.toUpperCase() : "";
  return tag === "TEXTAREA" || (tag === "INPUT" && TEXT_INPUTS.has(typeof f.type === "string" ? f.type.toLowerCase() : ""));
}

/**
 * Whether the person is typing in `el`, the focused element: a text field that holds text, or one they pressed a key in
 * (`lastKey`) less than `TYPED_MS` ago. An empty box that only kept the keyboard after a send is not typing.
 */
export function typingIn(el: unknown, lastKey: { el: unknown; at: number } | null, now: number): boolean {
  if (!takesText(el)) return false;
  const f = el as { isContentEditable?: boolean; value?: unknown; textContent?: string | null };
  const text = f.isContentEditable ? f.textContent : f.value;
  return (typeof text === "string" && text !== "") || (!!lastKey && lastKey.el === el && now - lastKey.at < TYPED_MS);
}

const live = (t: TurnLike) => t.status === "queued" || t.status === "running";

/** Whether one of the person's own turns (not a wake) was queued or running in `before` and has ended, however, in `after`. */
export const ownTurnEnded = (before: readonly TurnLike[], after: readonly TurnLike[]): boolean => {
  const was = new Set(before.filter((t) => t.kind !== "wake" && live(t)).map((t) => t.requestId));
  return after.some((t) => t.kind !== "wake" && !live(t) && was.has(t.requestId));
};

/**
 * Whether the timeline keeps its place even at the end: while the person types (`typingIn`), what arrives on its own (a
 * run's question, the wake it starts) must not scroll the pane under them. Their own turn still follows, while Pip
 * answers it and as it ends (`ownEnded`, true for `OWN_END_MS` after).
 */
export const holdsPlace = (typing: boolean, turns: readonly TurnLike[], ownEnded = false): boolean => typing && !ownEnded && !turns.some((t) => t.kind !== "wake" && live(t));

/**
 * Whether the timeline should follow its end after a change: while the person is at the end and it is not `held`
 * (`holdsPlace`), and when they just sent something (a new turn of theirs, not one the supervisor woke), wherever they were reading.
 */
export function followsEnd(stuck: boolean, before: number, turns: readonly TurnLike[], held = false): boolean {
  const sent = turns.length > before && turns[turns.length - 1]?.kind !== "wake";
  return sent || (stuck && !held);
}
