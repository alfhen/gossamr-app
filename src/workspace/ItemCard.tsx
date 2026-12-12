import { useEffect, useRef, type DragEvent, type KeyboardEvent, type MouseEvent } from "react";
import { Cobweb } from "../components/Cobweb";
import { PipGlyph } from "../components/PipGlyph";
import { itemKey } from "../lib/filter";
import { pressed } from "../lib/keys";
import { witherClass, type WitherLevel } from "../lib/views";
import type { CodeSummary } from "../lib/devLinks";
import type { ItemRef, StatusDef, WorkItem, WorkPriority } from "../types";
import { daysQuiet } from "./boardLogic";
import { AgeChip, AttentionDot, Avatar, SiteChip, StatusPill } from "./CanvasBits";
import { PrBadge } from "./DevBits";
import { selectHow, showsAge } from "./canvasShared";
import { Button } from "../components/Button";
import { shownKey, wholeKey } from "../lib/shownKey";
import { ProjectTag } from "./ProjectBits";

export interface CardDraft {
  id: string;
  /** Where the draft moves the card, as the approve button names it. */
  to: string;
}

export interface ItemCardProps {
  item: WorkItem;
  /** The Jira account's name, once more than one is on. */
  site?: string | null;
  assignee: string;
  now: Date;
  wither: WitherLevel;
  blocked: boolean;
  needsMe: boolean;
  unread: boolean;
  draft: CardDraft | null;
  /** Other pending drafts on the item, such as comments, that aren't shown here. */
  moreDrafts: number;
  /** What the pull requests linked to the ticket add up to, once read. */
  code?: CodeSummary | null;
  selected: boolean;
  marked: boolean;
  menuOpen: boolean;
  moveTargets: StatusDef[];
  showStatus?: boolean;
  draggable?: boolean;
  onSelect(how: "one" | "toggle" | "range"): void;
  onMenu(open: boolean): void;
  onMove(to: StatusDef): void;
  onApprove(id: string): void;
  onSkip(id: string): void;
  onDragStart?(ev: DragEvent): void;
  onDragEnd?(): void;
}

const PRIORITY: Partial<Record<WorkPriority, { glyph: string; label: string; tone: string }>> = {
  highest: { glyph: "▲▲", label: "Highest priority", tone: "text-ws-blocked" },
  high: { glyph: "▲", label: "High priority", tone: "text-ws-blocked" },
  low: { glyph: "▽", label: "Low priority", tone: "text-ws-ink3" },
  lowest: { glyph: "▽▽", label: "Lowest priority", tone: "text-ws-ink3" },
};

export const cardId = (ref: ItemRef) => `card-${itemKey(ref)}`;

/** A ticket as a card on the board. */
export function ItemCard(p: ItemCardProps) {
  const { item } = p;
  const days = daysQuiet(item, p.now);
  const priority = item.priority ? PRIORITY[item.priority] : undefined;
  const shownLabels = item.labels.slice(0, 2);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!p.menuOpen) return;
    menuRef.current?.querySelector<HTMLElement>("button")?.focus();
    const away = (ev: Event) => {
      if (!menuRef.current?.parentElement?.contains(ev.target as Node)) p.onMenu(false);
    };
    document.addEventListener("mousedown", away);
    return () => document.removeEventListener("mousedown", away);
  }, [p.menuOpen]);

  const click = (ev: MouseEvent) => p.onSelect(selectHow(ev));

  const key = (ev: KeyboardEvent) => {
    if (ev.target !== ev.currentTarget) return;
    if (ev.key === "Enter" || ev.key === " ") {
      ev.preventDefault();
      p.onSelect(selectHow(ev));
    } else if (pressed(ev, "canvas", "menu")) {
      ev.preventDefault();
      p.onMenu(true);
    }
  };

  const menuKey = (ev: KeyboardEvent) => {
    if (ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      p.onMenu(false);
      document.getElementById(cardId(item.item))?.focus();
      return;
    }
    const step = ev.key === "ArrowDown" ? 1 : ev.key === "ArrowUp" ? -1 : 0;
    if (!step) return;
    ev.preventDefault();
    const buttons = [...(menuRef.current?.querySelectorAll<HTMLElement>("button") ?? [])];
    const at = buttons.indexOf(document.activeElement as HTMLElement);
    buttons[(at + step + buttons.length) % buttons.length]?.focus();
  };

  const tone = p.draft ? "ws-card-draft" : "";
  const wither = witherClass(p.wither);

  return (
    <article
      id={cardId(item.item)}
      tabIndex={0}
      aria-label={`${shownKey(item.item)} ${item.title}`}
      aria-current={p.selected ? "true" : undefined}
      data-marked={p.marked ? "true" : undefined}
      draggable={p.draggable ?? true}
      onDragStart={p.onDragStart}
      onDragEnd={p.onDragEnd}
      onClick={click}
      onKeyDown={key}
      className={`ws-card group relative cursor-grab rounded-[10px] border bg-ws-card px-2.5 py-2 shadow-[var(--silk-top)] outline-offset-2 ${tone} ${wither} ${
        p.marked ? "border-ws-pip ring-2 ring-ws-pip ws-card-pick" : p.selected ? "border-ws-accent ring-2 ring-ws-accent-soft ws-card-pick" : "border-ws-sep"
      }`}
    >
      <Cobweb level={p.wither} />
      <div className="flex min-w-0 items-center gap-1.5">
        <AttentionDot needsMe={p.needsMe} unread={p.unread} />
        <span title={wholeKey(item.item)} className="shrink-0 font-mono text-sm font-semibold text-ws-ink2">{shownKey(item.item)}</span>
        <ProjectTag project={item.project} className="shrink" />
        <SiteChip site={p.site} />
        {item.kind === "bug" && <span title="Bug" aria-label="Bug" className="text-[9px] text-ws-blocked">●</span>}
        {priority && (
          <span title={priority.label} role="img" aria-label={priority.label} className={`text-[10px] font-bold ${priority.tone}`}>
            {priority.glyph}
          </span>
        )}
        <Button variant="plain" size="sm" iconOnly className="ml-auto shrink-0 opacity-0 focus-visible:opacity-100 group-hover:opacity-100 group-focus-within:opacity-100" aria-haspopup="menu" aria-expanded={p.menuOpen} aria-label={`Actions for ${shownKey(item.item)}`} onClick={(ev) => { ev.stopPropagation(); p.onMenu(!p.menuOpen); }}>
          ⋯
        </Button>
      </div>
      <p className="my-1 font-medium [overflow-wrap:anywhere]">{item.title}</p>
      {item.labels.length > 0 && (
        <ul className="mb-1.5 flex flex-wrap gap-1" aria-label="Labels">
          {shownLabels.map((l) => (
            <li key={l} className="rounded-full bg-ws-sel px-1.5 text-xs text-ws-ink2">
              {l}
            </li>
          ))}
          {item.labels.length > shownLabels.length && <li className="text-xs text-ws-ink3">+{item.labels.length - shownLabels.length}</li>}
        </ul>
      )}
      <div className="flex items-center gap-1.5">
        <Avatar name={p.assignee} />
        {p.showStatus && <StatusPill status={item.status} />}
        {p.blocked && <span className="text-xs text-ws-blocked">⛓ blocked</span>}
        {p.moreDrafts > 0 && (
          <span className="text-xs text-ws-pip" title="Drafts waiting on this ticket">
            <PipGlyph /> {p.moreDrafts}
          </span>
        )}
        <PrBadge summary={p.code} />
        {showsAge(item, days) && <AgeChip days={days} className="ml-auto" />}
      </div>
      {p.draft && <DraftLine draft={p.draft} onApprove={p.onApprove} onSkip={p.onSkip} />}
      {p.marked && <span className="sr-only">Ticked for a bulk action</span>}
      {p.menuOpen && (
        <div
          ref={menuRef}
          role="menu"
          aria-label={`Actions for ${shownKey(item.item)}`}
          onKeyDown={menuKey}
          onClick={(ev) => ev.stopPropagation()}
          className="absolute right-1 top-7 z-20 min-w-44 ws-glass ws-glass-regular rounded-lg p-1 text-sm font-medium text-ws-ink"
        >
          {p.moveTargets.length === 0 && <p className="px-2 py-1 text-ws-ink">No moves from {item.status.name}</p>}
          {p.moveTargets.map((s) => (
            <MenuButton key={s.id} onClick={() => p.onMove(s)}>
              Move to {s.name}
            </MenuButton>
          ))}
          {p.draft && (
            <>
              <hr className="my-1 border-ws-sep" />
              <MenuButton onClick={() => p.onApprove(p.draft!.id)}>Approve → {p.draft.to}</MenuButton>
              <MenuButton onClick={() => p.onSkip(p.draft!.id)}>Skip the draft</MenuButton>
            </>
          )}
        </div>
      )}
    </article>
  );
}

function MenuButton({ onClick, children }: { onClick(): void; children: React.ReactNode }) {
  return (
    <button type="button" role="menuitem" onClick={onClick} className="block w-full rounded-md px-2 py-1 text-left ws-glass-item">
      {children}
    </button>
  );
}

export function DraftLine({ draft, onApprove, onSkip }: { draft: CardDraft; onApprove(id: string): void; onSkip(id: string): void }) {
  return (
    <div className="mt-1.5 flex items-center text-sm font-semibold text-ws-pip" onClick={(ev) => ev.stopPropagation()}>
      <span>→ {draft.to} (draft)</span>
      <span className="ml-auto flex gap-1">
        <Button variant="pip" size="sm" iconOnly aria-label={`Approve move to ${draft.to}`} title="Approve" onClick={() => onApprove(draft.id)}>
          ✓
        </Button>
        <Button variant="pip" size="sm" iconOnly aria-label={`Skip move to ${draft.to}`} title="Skip" onClick={() => onSkip(draft.id)}>
          ✕
        </Button>
      </span>
    </div>
  );
}

/** Where a pending move will land, shown in the target column until it is approved or skipped. */
export function GhostCard({ item, draft, onApprove, onSkip }: { item: WorkItem; draft: CardDraft; onApprove(id: string): void; onSkip(id: string): void }) {
  return (
    <article aria-label={`Draft: ${shownKey(item.item)} moves here`} className="rounded-[10px] border-[1.5px] border-dashed border-ws-pip bg-ws-pip-soft px-2.5 py-2">
      <div className="flex items-center gap-1.5">
        <span title={wholeKey(item.item)} className="font-mono text-sm font-semibold text-ws-ink2">{shownKey(item.item)}</span>
        <span className="ml-auto text-xs font-semibold text-ws-pip"><PipGlyph /> draft move</span>
      </div>
      <p className="my-1 truncate text-ws-ink2">{item.title}</p>
      <DraftLine draft={draft} onApprove={onApprove} onSkip={onSkip} />
    </article>
  );
}
