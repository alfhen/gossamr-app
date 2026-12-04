import { useEffect, useMemo, useState } from "react";
import { itemKey } from "../lib/filter";
import { targetOf } from "../lib/proposals";
import type { StatusDef, WorkItem, Workflow } from "../types";
import { draftCounts, knownMoves, nameOf, workflowOfItem, useWorkspace } from "../workspaceStore";
import { approvableTransitions, blockedKeys, bulkMoves, bulkTargets, draftStatus, movesAreOpaque, pendingMoves, targetsFor, witherOf } from "./boardLogic";
import { useCanvasOrder } from "./browse";
import { useDev, VISIBLE_LIMIT } from "./devStore";
import { useSiteOf } from "./hooks";
import { useAttention } from "./CanvasBits";
import type { ItemCardProps } from "./ItemCard";
import { useTabs } from "./tabsStore";
import { useNow } from "./useNow";
import { shownKey } from "../lib/shownKey";

/** Cards age by whole days, so an open board only needs to look at the clock again each hour. */
const HOUR_MS = 3_600_000;

export interface Notice {
  tone: "info" | "error";
  text: string;
}

const messageOf = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** What approving a batch of drafts came to: how many went through, and each one that didn't, by id, with its reason. */
export interface ApprovedEach {
  ok: number;
  failed: { id: string; error: string }[];
}

/** Approves the drafts `ids` one at a time, in order, through `approve`; a draft that comes back with an error is counted as failed and the rest go on. */
export async function approveEach(ids: readonly string[], approve: (id: string) => Promise<{ error?: string | null }>): Promise<ApprovedEach> {
  const failed: ApprovedEach["failed"] = [];
  for (const id of ids) {
    const done = await approve(id);
    if (done.error) failed.push({ id, error: done.error });
  }
  return { ok: ids.length - failed.length, failed };
}

/** The board's cards: what a card shows, what its actions do, and the bulk actions. */
export function useCards(items: readonly WorkItem[], order: readonly string[]) {
  const allItems = useWorkspace((s) => s.items);
  const containers = useWorkspace((s) => s.containers);
  const proposals = useWorkspace((s) => s.proposals);
  const moves = useWorkspace((s) => s.moves);
  const names = useWorkspace((s) => s.names);
  const selected = useTabs((s) => s.selected);
  const code = useDev((s) => s.index);
  useEffect(() => {
    useDev.getState().ensure(items.slice(0, VISIBLE_LIMIT).map((i) => i.item));
  }, [items]);
  const ticked = useTabs((s) => s.marked);
  useCanvasOrder(order);
  const attention = useAttention();
  const marked = useMemo(() => ticked.filter((k) => order.includes(k)), [ticked, order]);
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [confirming, setConfirming] = useState(false);

  useEffect(() => () => useTabs.getState().clearMarks(), []);

  const tick = useNow(HOUR_MS);
  const now = useMemo(() => new Date(), [items, tick]);
  const blocked = useMemo(() => blockedKeys(Object.values(allItems)), [allItems]);
  const pending = useMemo(() => pendingMoves(proposals), [proposals]);
  const counts = useMemo(() => draftCounts({ proposals }), [proposals]);
  const workflowOf = (i: WorkItem): Workflow | null => workflowOfItem({ containers }, i);

  const say = (text: string, tone: Notice["tone"] = "info") => setNotice({ tone, text });
  const attempt = async (job: () => Promise<void>) => {
    try {
      await job();
    } catch (e) {
      say(messageOf(e), "error");
    }
  };

  const move = (item: WorkItem, to: StatusDef) =>
    attempt(async () => {
      setMenuFor(null);
      await useWorkspace.getState().draftTransition(item.item, to);
      useTabs.getState().select(itemKey(item.item));
      say(`Drafted ${shownKey(item.item)} → ${to.name}.`);
    });

  const decide = (id: string, what: "approve" | "skip") =>
    attempt(async () => {
      setMenuFor(null);
      const done = await useWorkspace.getState()[what](id);
      if (done.error) say(done.error, "error");
      else say(what === "approve" ? "Approved." : "Skipped the draft.");
    });

  const siteOf = useSiteOf();

  const cardProps = (item: WorkItem): ItemCardProps => {
    const key = itemKey(item.item);
    const wf = workflowOf(item);
    const p = pending.get(key);
    const to = p && (draftStatus(p, wf)?.name ?? p.label ?? (p.intent.type === "transition" ? p.intent.to : ""));
    return {
      item,
      site: siteOf(item.item),
      assignee: nameOf({ names }, item.assignee),
      now,
      wither: witherOf(item, now),
      blocked: blocked.has(key),
      ...attention.marks(item),
      draft: p ? { id: p.id, to: to! } : null,
      moreDrafts: (counts[key] ?? 0) - (p ? 1 : 0),
      code: code.get(key) ?? null,
      selected: selected === key,
      marked: marked.includes(key),
      menuOpen: menuFor === key,
      moveTargets: wf ? targetsFor(wf, item, knownMoves({ moves }, item)) : [],
      onSelect: (how) => (how === "one" ? useTabs.getState().select(key) : useTabs.getState().mark(key, how, order)),
      onMenu: (open) => {
        setMenuFor(open ? key : null);
        if (open && wf && movesAreOpaque(wf)) void useWorkspace.getState().loadMoves(item);
      },
      onMove: (s) => void move(item, s),
      onApprove: (id) => void decide(id, "approve"),
      onSkip: (id) => void decide(id, "skip"),
    };
  };

  const markedItems = useMemo(() => marked.flatMap((k) => allItems[k] ?? []), [marked, allItems]);
  const approvable = useMemo(
    () =>
      approvableTransitions(pending, marked).flatMap((p) => {
        const target = targetOf(p.intent);
        const item = target && allItems[itemKey(target)];
        if (!item) return [];
        return [{ id: p.id, key: item.item.key, from: item.status.name, to: draftStatus(p, workflowOf(item))?.name ?? p.label ?? "" }];
      }),
    [pending, marked, allItems, containers],
  );

  const bulk = {
    marked,
    approvable,
    confirming,
    targets: bulkTargets(markedItems, workflowOf),
    move: (name: string) =>
      attempt(async () => {
        const { moves, skipped } = bulkMoves(markedItems, workflowOf, name);
        for (const m of moves) await useWorkspace.getState().draftTransition(m.item.item, m.to);
        const drafted = `Drafted ${moves.length} move${moves.length === 1 ? "" : "s"} to ${name}.`;
        say(skipped.length ? `${drafted} ${skipped.length} can't get there: ${skipped.map((i) => shownKey(i.item)).join(", ")}.` : drafted, skipped.length ? "error" : "info");
      }),
    ask: () => setConfirming(true),
    cancel: () => setConfirming(false),
    approve: () =>
      attempt(async () => {
        setConfirming(false);
        const done = await approveEach(
          approvable.map((a) => a.id),
          (id) => useWorkspace.getState().approve(id),
        );
        const keyOf = new Map(approvable.map((a) => [a.id, a.key]));
        const failed = done.failed.map((f) => `${keyOf.get(f.id)}: ${f.error}`);
        const ok = done.ok;
        say(failed.length ? `Approved ${ok}. Failed: ${failed.join("; ")}` : `Approved ${ok} move${ok === 1 ? "" : "s"}.`, failed.length ? "error" : "info");
      }),
    clear: () => {
      setConfirming(false);
      useTabs.getState().clearMarks();
    },
  };

  return { cardProps, code, attention, now, pending, blocked, counts, workflowOf, notice, dismissNotice: () => setNotice(null), say, bulk };
}
