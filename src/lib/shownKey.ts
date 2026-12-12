import type { ItemRef } from "../types";

/** Whether `ref` is an item of a GitHub Project, whose key is its node id. */
export const isProjectRef = (ref: Pick<ItemRef, "connectionId">) => ref.connectionId.startsWith("ghproject:");

/** A key as every view shows it. A project item's key is its node id, whose start is the same for every item of a
 * project, so only its end is shown; `wholeKey` gives the rest for a tooltip. */
export const shownKey = (ref: Pick<ItemRef, "connectionId" | "key">) => (isProjectRef(ref) ? `…${ref.key.slice(-6)}` : ref.key);

/** The whole key where `shownKey` cut it, for a tooltip; undefined where nothing was cut. */
export const wholeKey = (ref: Pick<ItemRef, "connectionId" | "key">) => (isProjectRef(ref) ? ref.key : undefined);

/** A tooltip for a shown key: its title, with the whole key after it where `shownKey` cut it. */
export const keyTip = (ref: Pick<ItemRef, "connectionId" | "key">, title?: string | null) => {
  const whole = wholeKey(ref);
  return whole && title ? `${title} · ${whole}` : (whole ?? title ?? undefined);
};

/** `shownKey` for a key alone, where its connection is not at hand: a project item's key is a node id, which starts `PVTI_`. */
export const shownKeyOf = (key: string) => (key.startsWith("PVTI_") ? `…${key.slice(-6)}` : key);

/** Whether `query` names a project item by the end of its key that `shownKeyOf` shows, "…abc123", "...abc123" or "abc123". At least
 * three characters, so a digit or two doesn't name every item. */
export const endsAsShown = (key: string, query: string) => {
  const end = query.trim().replace(/^(?:…|\.{3})/, "").toLowerCase();
  return key.startsWith("PVTI_") && end.length >= 3 && key.toLowerCase().endsWith(end);
};

/** `wholeKey` for a key alone: the whole key where `shownKeyOf` cut it, for a tooltip. */
export const wholeKeyOf = (key: string) => (key.startsWith("PVTI_") ? key : undefined);

/** A workstream's title as views show it: a leading project item key, which Gossamr puts before the item's title, cut as
 * `shownKeyOf` cuts it. Any other title is left as it is. */
export const shownTitleOf = (key: string | null, title: string) =>
  key && key.startsWith("PVTI_") && (title === key || title.startsWith(`${key} `)) ? `${shownKeyOf(key)}${title.slice(key.length)}` : title;
