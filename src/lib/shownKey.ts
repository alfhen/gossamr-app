import type { ItemRef } from "../types";

/** Whether `ref` is an item of a GitHub Project, whose key is its node id. */
export const isProjectRef = (ref: Pick<ItemRef, "connectionId">) => ref.connectionId.startsWith("ghproject:");

/** A key as every view shows it. A project item's key is its node id, whose start is the same for every item of a
 * project, so only its end is shown; `wholeKey` gives the rest for a tooltip. */
export const shownKey = (ref: ItemRef) => (isProjectRef(ref) ? `…${ref.key.slice(-6)}` : ref.key);

/** The whole key where `shownKey` cut it, for a tooltip; undefined where nothing was cut. */
export const wholeKey = (ref: ItemRef) => (isProjectRef(ref) ? ref.key : undefined);

/** A tooltip for a shown key: its title, with the whole key after it where `shownKey` cut it. */
export const keyTip = (ref: ItemRef, title?: string | null) => {
  const whole = wholeKey(ref);
  return whole && title ? `${title} · ${whole}` : (whole ?? title ?? undefined);
};
