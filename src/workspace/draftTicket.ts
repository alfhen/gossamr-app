import { docText } from "../lib/docs";
import { isProjectRef } from "../lib/shownKey";
import { containerKey, itemKey } from "../lib/filter";
import { liveMentions, type Mention } from "../lib/mentions";
import type { ContainerRef, ItemRef, Proposal, ProposalEdit, WorkBlock, WorkDoc, WorkItem, WorkItemKind } from "../types";
import type { PeekSectionId } from "./peekLogic";
import { useTabs } from "./tabsStore";

const PREFIX = "draft:";

/** What `useTabs().selected` holds while a draft ticket is open; it can't equal an item key, which has a connection id in front. */
export const draftKey = (proposalId: string) => `${PREFIX}${proposalId}`;

export const draftIdOf = (key: string | null): string | null => (key?.startsWith(PREFIX) ? key.slice(PREFIX.length) : null);

export const ITEM_KINDS: readonly WorkItemKind[] = ["task", "bug", "story", "epic"];

/** Selects a draft ticket, which opens it in the peek sheet. */
export function showDraft(proposalId: string) {
  const tabs = useTabs.getState();
  tabs.setRoute("workspace");
  tabs.select(draftKey(proposalId));
}

type Created = Extract<Proposal["intent"], { type: "create" }>;

export const isCreate = (p: Proposal | undefined): p is Proposal & { intent: Created } => p?.intent.type === "create";

/** A draft the sheet can still show: waiting, being created, or just created and about to hand over to the real ticket. */
export const showsAsDraftTicket = (p: Proposal | undefined): p is Proposal & { intent: Created } => isCreate(p) && ["pending", "applying", "applied"].includes(p.state.type);

/** The sections a draft ticket has; the rest have nothing to show for an item that doesn't exist yet. */
export function draftSections(): Record<PeekSectionId | "subtasks" | "drafts", boolean> {
  return { description: true, subtasks: false, links: false, development: false, comments: false, history: false, drafts: false };
}

/** The draft as an item, so the sheet's layout can be reused. It is never stored. */
export function draftItem(p: Proposal & { intent: Created }, updated = p.updatedAt): WorkItem {
  const { fields, container } = p.intent;
  const ref: ItemRef = { connectionId: container.connectionId, externalId: draftKey(p.id), key: "NEW" };
  return {
    item: ref,
    container,
    kind: fields.kind,
    title: fields.title,
    body: fields.body,
    status: { id: "", name: "New", category: "todo" },
    assignee: fields.assignee,
    reporter: null,
    priority: fields.priority,
    parent: fields.parent,
    labels: fields.labels,
    created: p.createdAt,
    updated,
    links: [],
    commentCount: 0,
    lastCommenter: null,
    extra: null,
  };
}

export interface DraftFields {
  title: string;
  body: string;
  mentions: Mention[];
  kind: WorkItemKind;
  container: ContainerRef;
  /** A GitHub Project's new item's repository; "" makes a draft issue. */
  repo: string;
}

/** The people a description mentions, so editing the text keeps them as mentions. */
export function docMentions(doc: WorkDoc): Mention[] {
  const found = new Map<string, Mention>();
  const visit = (block: WorkBlock) => {
    if (block.type === "paragraph" || block.type === "heading") {
      for (const i of block.content) if (i.type === "mention") found.set(i.person.accountId, { accountId: i.person.accountId, name: i.name });
    } else if (block.type === "list") block.items.forEach((item) => item.forEach(visit));
    else if (block.type === "quote" || block.type === "expand") block.content.forEach(visit);
  };
  doc.blocks.forEach(visit);
  return [...found.values()];
}

export function fieldsOf(p: Proposal & { intent: Created }): DraftFields {
  const { fields, container } = p.intent;
  return { title: fields.title, body: docText(fields.body), mentions: docMentions(fields.body), kind: fields.kind, container, repo: fields.repo ?? "" };
}

/** The edit that turns the draft into `next`, naming only what changed; null when nothing did. */
export function editFor(p: Proposal & { intent: Created }, next: DraftFields): ProposalEdit | null {
  const was = fieldsOf(p);
  const edit: Extract<ProposalEdit, { type: "create" }> = { type: "create" };
  const title = next.title.trim();
  if (title && title !== was.title.trim()) edit.title = next.title;
  if (next.body.trim() !== was.body.trim()) {
    edit.body = next.body;
    edit.mentions = liveMentions(next.body, next.mentions);
  }
  if (next.kind !== was.kind) edit.kind = next.kind;
  if (containerKey(next.container) !== containerKey(was.container)) edit.container = next.container;
  if (next.repo !== was.repo) edit.repo = next.repo;
  return Object.keys(edit).length > 1 ? edit : null;
}

/** Whether the real ticket of an applied draft is in the cache yet, by the key it was given. */
export const createdItemKey = (p: Proposal): string | null => (p.created[0] ? itemKey(p.created[0]) : null);

/** The pending new-ticket drafts newest first, as the Pip pane lists them, which is the order the sheet steps through them. */
export const waitingCreates = (proposals: Record<string, Proposal>): string[] =>
  Object.values(proposals)
    .filter((p) => isCreate(p) && p.state.type === "pending")
    .sort((a, b) => b.createdAt.localeCompare(a.createdAt) || b.id.localeCompare(a.id, undefined, { numeric: true }))
    .map((p) => p.id);

export interface DraftPlace {
  /** One-based. */
  position: number;
  total: number;
  prev: string | null;
  next: string | null;
}

/** Where `id` stands among the waiting drafts; null when it is not one of them. */
export function placeOf(ids: readonly string[], id: string): DraftPlace | null {
  const at = ids.indexOf(id);
  if (at < 0) return null;
  return { position: at + 1, total: ids.length, prev: ids[at - 1] ?? null, next: ids[at + 1] ?? null };
}

/** The draft to show once `id` is decided: the one after it, else the one before, else none. */
export const draftAfter = (ids: readonly string[], id: string): string | null => {
  const place = placeOf(ids, id);
  return place ? (place.next ?? place.prev) : null;
};

/** The one-line facts a new-ticket draft carries, such as `Task · Parent CA-114 · Priority high`. */
/** Where a GitHub Project's new item goes, said on every card that approves it; null for a Jira ticket. */
export function projectPlace(i: Created): string | null {
  if (!isProjectRef(i.container)) return null;
  return i.fields.repo ? `An issue in ${i.fields.repo}` : "A draft issue";
}

export function draftFacts(p: Proposal & { intent: Created }): string[] {
  const { fields, container } = p.intent;
  const place = projectPlace(p.intent);
  if (place) return [place, `in ${container.externalId}`];
  return [
    fields.kind[0].toUpperCase() + fields.kind.slice(1),
    ...(fields.parent ? [`Parent ${fields.parent.key}`] : []),
    ...(fields.priority ? [`Priority ${fields.priority}`] : []),
    `in ${container.externalId}`,
  ];
}

const COLLAPSE_LINES = 8;
const LINE_CHARS = 52;

/** Whether text runs past the lines a card shows before offering Show more. */
export function collapsible(text: string): boolean {
  const lines = text.split("\n").reduce((n, line) => n + Math.max(1, Math.ceil(line.length / LINE_CHARS)), 0);
  return lines > COLLAPSE_LINES;
}
