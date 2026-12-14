import { type ConnectionInfo, type Intent, type ItemRef, type PrLanding, type Proposal, type Run, type Wave, type WorkstreamView } from "../types";
import { leftUnfinished, looseEndsSaid, permissionRequest, unfinishedKey } from "../workspace/agentsLogic";
import { openPermissions, permissionWants, requestOrdinal, subjectLine } from "../workspace/permissionLogic";
import { failureHelp, resetSaid } from "../workspace/failureHelp";
import { DEFAULT_INSTANCE, instanceOf } from "../workspace/providerLogic";
import { docText } from "./docs";
import { heldNote, inWorkstreamPane, targetOf, workstreamOf } from "./proposals";
import { maskSecrets } from "./riskyText";
import { passesOn } from "./pipAsk";
import { shownKey, shownKeyOf } from "./shownKey";
import { pausedText } from "./workstreamPause";
import { roleLabel, stepOf } from "./roles";
import { runWorkstream } from "./workstreamStage";
import { WAVE_BASE_NOT_YET, waveGuarded } from "./waveBase";

/**
 * Needs you: the one place that says what waits on the person, and the only source of its count. It reads what the stores
 * pause (proposals, runs, workstreams with their pauses, and the failures the person dismissed) and decides
 * nothing. Every screen that counts or lists what needs the person counts these and lists these, as docs/product.md (Needs you) says.
 */

/** What the person is being asked to do: decide a direction, unblock something stuck, or approve a draft. */
export type NeedGroupKind = "decide" | "unblock" | "approve";

export type NeedKind =
  | "plan"
  | "description"
  | "permission"
  | "question"
  | "signIn"
  | "failure"
  | "unfinished"
  | "paused"
  | "draft"
  | "review"
  | "pipAsk"
  | "wave"
  | "waveCut"
  | "waveLand";

/** What the person can do about a need, as the keys and the pane's buttons name it. */
export type NeedActionId = "approve" | "dismiss" | "edit" | "retry" | "resume" | "stop" | "answer" | "reply" | "open";

export interface ActionSpec {
  id: NeedActionId;
  label: string;
}

/**
 * What a need brings into view in its workstream's detail: a draft's card, a run's card, or the workstream's own controls.
 */
export type NeedTarget = { type: "draft"; id: string } | { type: "run"; id: string } | { type: "workstream" } | { type: "wave"; id: string };

/** One thing waiting on the person. `workstreamId` null is General. */
export interface Need {
  /** Unique across the list: the kind of thing and its id. */
  key: string;
  group: NeedGroupKind;
  kind: NeedKind;
  workstreamId: string | null;
  /** The run it is about, for a need that is a run's. */
  runId?: string;
  /** The open permission request it is, for a run on the harness: one need per request. */
  requestId?: string;
  /** The ticket it is about, when it has one. */
  ticketKey?: string;
  /** "KEY · its title" when the title is known, else the key; null when it is about no ticket. */
  head: string | null;
  /** The title of the workstream it is in, less the ticket's key; absent for General. */
  workstreamTitle?: string;
  /** What it is, in a few words: "R1 asks a question", "Draft comment", "Paused". */
  title: string;
  /** One plain sentence: why the person is asked. */
  why: string;
  /** One plain sentence: what happens meanwhile. */
  ifYouWait: string;
  /** When it started waiting, as an ISO time. */
  at: string;
  primary: ActionSpec;
  secondary: ActionSpec[];
  target: NeedTarget;
  /** A pending comment, move or subtasks draft, which "Approve N safe drafts" may approve together with the others in its workstream. */
  batchable: boolean;
}

/** What the palette's entry for a need's workstream says, named for where it goes: a need outside any workstream opens No workstream's detail, or the run itself. */
export const openInWorkstreamLabel = (need: Pick<Need, "workstreamId" | "target">) =>
  need.workstreamId ? "Open in workstream" : need.target.type === "run" ? "Open the run" : "Open under No workstream";

export interface NeedsInput {
  /** The open workstreams; a closed one's waits go to General. */
  workstreams: readonly WorkstreamView[];
  runs: readonly Run[];
  proposals: readonly Proposal[];
  /** The runs whose failure (or stop, or unclear state) the person dismissed. They are the only way a failure goes without being dealt with. */
  dismissed: ReadonlySet<string>;
  /** When each paused workstream was last paused, by id, where that is known; otherwise its `createdAt` stands in. */
  pausedAt?: Readonly<Record<string, string>>;
  /** A ticket's title, when it is cached. */
  titleOf?(ref: TicketRef): string | null | undefined;
  /** The connections, so a draft for one that is off is left out of "Approve N safe drafts". */
  connections?: readonly ConnectionInfo[];
  /** Waves: one Pip proposed waits for you to start or decline it, and one cut short for you to resume it. */
  waves?: readonly Wave[];
}

/** One workstream's needs, or General's: what its row shows, and what expanding it lists. */
export interface NeedGroup {
  /** The workstream's id; null is General. */
  workstreamId: string | null;
  ticketKey: string | null;
  /** The ticket's title, or the workstream's; "General" for General. */
  title: string;
  /** The highest-ranked need. */
  top: Need;
  /** The others, in rank order. */
  rest: Need[];
  /** `top` and `rest`. */
  count: number;
  /** The batchable pending drafts, offered together as "Approve N" when there are two or more. */
  safeBatch: Need[];
}

export const GENERAL_TITLE = "General";

/** Where a group sorts: decide, then unblock, then approve. */
export const GROUP_RANK: Record<NeedGroupKind, number> = { decide: 0, unblock: 1, approve: 2 };

export const GROUP_LABEL: Record<NeedGroupKind, string> = { decide: "Decide", unblock: "Unblock", approve: "Approve" };

/**
 * The chip on one need's row: its group's name, except in Approve, where it is the verb of the need's main button, so the tag
 * and the button say the same thing: "Post" for a GitHub review ("Post review"). The group itself stays Approve.
 */
export const chipLabel = (need: Pick<Need, "group" | "kind"> & { primary?: Pick<ActionSpec, "label"> }): string => {
  if (need.group !== "approve") return GROUP_LABEL[need.group];
  const verb = need.primary?.label.split(" ")[0];
  return verb || (need.kind === "review" ? "Post" : GROUP_LABEL.approve);
};

/** Drafts that may be approved together: pending comments, moves and subtasks. A description rewrite is read in its diff first, so never. */
export const BATCHABLE: ReadonlySet<Intent["type"]> = new Set(["comment", "transition", "subtasks"]);

/** Whether `p` may be approved with the others in "Approve N safe drafts": a batchable kind. */
export const safeToBatch = (p: Proposal) => BATCHABLE.has(p.intent.type);

/**
 * The pending comments among `drafts` (in order) that say what an earlier one already says on the same ticket, as the same
 * words once spacing and case are set aside. Posting both would put one comment on the ticket twice, so a batch takes the
 * first and leaves these to be decided one by one.
 */
export function repeatedComments(drafts: readonly Proposal[]): Proposal[] {
  const seen = new Set<string>();
  return drafts.filter((p) => {
    // A superseded draft is not in the batch and its replacement is the one shown, so its text must not count as seen.
    if (p.state.type !== "pending" || p.supersededBy || p.intent.type !== "comment" || !safeToBatch(p)) return false;
    const words = (p.intent.body?.blocks ? docText(p.intent.body) : "").replace(/\s+/g, " ").trim().toLowerCase();
    if (!words) return false;
    const key = `${p.intent.item.connectionId}:${p.intent.item.externalId}\n${words}`;
    const again = seen.has(key);
    seen.add(key);
    return again;
  });
}

/** A left-out comment as the confirm names it: its title, then the first words of its text quoted, since comments on one ticket share a title. */
export function leftOutLabel(p: Proposal, title: string): string {
  const text = p.intent.type === "comment" && p.intent.body?.blocks ? docText(p.intent.body).replace(/\s+/g, " ").trim() : "";
  if (!text) return title;
  const words = [...text];
  return `${title} “${words.length > 40 ? `${words.slice(0, 40).join("").trimEnd()}…` : text}”`;
}

/** What the batch confirm says of a comment it left out because an earlier one has the same text. */
export const REPEATED_COMMENT_NOTE = "Same text as the comment above, left out";

/** What a sign-in need reads: the run, then this, with the name of the login the run is on. */
const signInText = (login: string) => `needs you to sign in to ${login}`;

/** Highest rank first: decide, unblock, approve; within a group oldest first, then by key. */
export function byRank(a: Pick<Need, "group" | "at" | "key">, b: Pick<Need, "group" | "at" | "key">): number {
  return GROUP_RANK[a.group] - GROUP_RANK[b.group] || Date.parse(a.at) - Date.parse(b.at) || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
}

/** The draft kinds that start or message an agent, which Pip does directly now: stored ones are history and never need the person. */
const AGENT_DRAFTS: ReadonlySet<Intent["type"]> = new Set(["startRun", "followUp", "runAnswer"]);

type Drafted = Exclude<Intent["type"], "startRun" | "followUp" | "runAnswer">;

const DRAFT_TEXT: Record<Drafted, string> = {
  comment: "Draft comment",
  transition: "Draft move",
  subtasks: "Draft subtasks",
  create: "Draft ticket",
  link: "Draft link",
  update: "Draft change",
  convert: "Draft issue",
  rewrite: "Draft rewrite",
  githubReview: "Draft review",
};

/** What a draft is, for "Pip drafted <this>." */
const DRAFT_WHAT: Record<Drafted, (key: string | undefined) => string> = {
  comment: (k) => (k ? `a comment on ${k}` : "a comment"),
  transition: (k) => (k ? `a move of ${k}` : "a move"),
  subtasks: (k) => (k ? `subtasks under ${k}` : "subtasks"),
  create: () => "a new ticket",
  link: (k) => (k ? `a link on ${k}` : "a link"),
  update: (k) => (k ? `a change to ${k}` : "a change"),
  convert: (k) => (k ? `an issue from ${k}` : "an issue"),
  rewrite: (k) => (k ? `a new description for ${k}` : "a new description"),
  githubReview: () => "a GitHub review",
};

/** The open workstream a draft belongs to: the one it was made in, else the first whose conversation shows it; null is General. */
function draftWorkstream(p: Proposal, open: readonly WorkstreamView[]): string | null {
  const made = workstreamOf(p);
  if (made && open.some((v) => v.workstream.id === made)) return made;
  return open.find((v) => inWorkstreamPane(p, v.workstream))?.workstream.id ?? null;
}

export { leftUnfinished, looseEndsSaid, unfinishedKey } from "../workspace/agentsLogic";

/** "R2" in its workstream, else the run's role. */
function runName(run: Run, ws: WorkstreamView | null): string {
  return ws?.labels.find(([id]) => id === run.id)?.[1] ?? `${roleLabel(run.spec.role)} agent`;
}

/** The title a workstream gives its ticket, which it took when it opened: "KEY title" less the key. */
const lessKey = (title: string, key: string | null) => (key && title.startsWith(`${key} `) ? title.slice(key.length).trim() : key && title === key ? "" : title);

/** A ticket's key and the connection it is on: two sites can have the same key. */
export type TicketRef = Pick<ItemRef, "connectionId" | "key">;

export const atTicket = (r: TicketRef) => `${r.connectionId}\n${r.key}`;

function workstreamTitles(workstreams: readonly WorkstreamView[]): Map<string, string> {
  const out = new Map<string, string>();
  for (const { workstream: w } of workstreams) {
    const rest = w.itemKey && w.title.startsWith(`${w.itemKey} `) ? w.title.slice(w.itemKey.length).trim() : "";
    const at = w.itemKey ? atTicket({ connectionId: w.connectionId, key: w.itemKey }) : null;
    if (at && rest && !out.has(at)) out.set(at, rest);
  }
  return out;
}

/**
 * A ticket's title from the snapshot of it a run carries ("KEY: title" on its first line, as the backend
 * writes it), for a ticket outside the watched projects that no cache holds; null when the snapshot doesn't say.
 */
export function titleFromTicketBlock(block: string | null | undefined, key: string): string | null {
  const first = block?.trimStart().split("\n", 1)[0] ?? "";
  return first.startsWith(`${key}: `) ? first.slice(key.length + 2).trim() || null : null;
}

/** The titles runs kept of their tickets, by connection and key: the last resort for a ticket's title. */
function snapshotTitles(runs: readonly Run[]): Map<string, string> {
  const out = new Map<string, string>();
  for (const r of runs) {
    const at = r.item ? atTicket(r.item) : null;
    const title = r.item && at && !out.has(at) ? titleFromTicketBlock(r.spec.ticketBlock, r.item.key) : null;
    if (at && title) out.set(at, title);
  }
  return out;
}

/** A draft that still waits for the person: pending, and not replaced by a newer one. */
const live = (p: Proposal) => p.state.type === "pending" && !p.supersededBy;

const clip = (text: string, max = 110) => {
  const flat = text.trim().replace(/\s+/g, " ");
  return flat.length > max ? `${flat.slice(0, max - 1).trimEnd()}…` : flat;
};

const action = (id: NeedActionId, label: string): ActionSpec => ({ id, label });

/** `text` as one clipped sentence with a final stop. */
const sentence = (text: string) => clip(text).replace(/[.!?…]+$/, "") + ".";

/** The draft intents whose card has an Edit. */
const EDITABLE: ReadonlySet<Intent["type"]> = new Set(["comment", "rewrite", "create", "subtasks", "githubReview"]);

/** A comment draft with no run behind it, told apart by its first words (a secret masked first): `Draft comment: “Thanks for the…”`. */
function commentTitle(body: Parameters<typeof docText>[0]): string {
  return commentTitleOf(docText(body));
}

/** `commentTitle` of text as it stands, and a Needs you row's title with the comment's words as edited: only a comment with no run behind it is titled by them. */
export const commentTitleOf = (text: string): string => {
  const words = maskSecrets(text).trim().split(/\s+/).filter(Boolean);
  return words.length ? `${DRAFT_TEXT.comment}: “${words.slice(0, COMMENT_WORDS).join(" ")}${words.length > COMMENT_WORDS ? "…" : ""}”` : DRAFT_TEXT.comment;
};
export const editedTitle = (title: string, text: string | undefined): string => (text !== undefined && title.startsWith(DRAFT_TEXT.comment) ? commentTitleOf(text) : title);
const COMMENT_WORDS = 6;


/**
 * The runs no newer run of the same role on the same ticket (or repository of the same connection, for one without a ticket) has followed, in any
 * state: a failure only asks for a decision while it is the last word on that work, so a retry that is
 * running or finished, or one that failed the same way again, leaves exactly one run to deal with.
 */
export function latestRuns(runs: readonly Pick<Run, "id" | "item" | "spec" | "queuedAt" | "connectionId">[]): Set<string> {
  const newest = new Map<string, Pick<Run, "id" | "queuedAt">>();
  for (const run of runs) {
    const key = `${run.item ? `${run.item.connectionId}\n${run.item.externalId}` : `${run.connectionId}\n${run.spec.repo}`}\n${stepOf(run.spec.role) ?? run.spec.role}`;
    const seen = newest.get(key);
    if (!seen || run.queuedAt > seen.queuedAt || (run.queuedAt === seen.queuedAt && run.id > seen.id)) newest.set(key, run);
  }
  return new Set([...newest.values()].map((r) => r.id));
}

/**
 * Everything waiting on the person across the open workstreams and General, highest rank first: a decision (a plan or
 * description to approve, a ticket the triage found not clear enough to plan), then what is stuck (a permission, a question,
 * a sign-in, a failure, a paused workstream, a question Pip asked), then drafts to approve (a
 * Jira draft, a GitHub review). Within a group, oldest first.
 *
 * A retired or superseded draft never shows. A failure is a need only
 * while it is the latest run of its role on its ticket (`latestRuns`), and stays until the person deals with it: Retry, a
 * fix, or a Dismiss (`dismissed`); looking at it clears nothing. A finished run is a state, not a need, unless it finished
 * with loose ends (blocked, commits not pushed, no report): that finish is one until the run works again or it is dismissed.
 */
export function needs({ workstreams, runs, proposals, dismissed, pausedAt, titleOf, connections = [], waves = [] }: NeedsInput): Need[] {
  const kept = workstreamTitles(workstreams);
  const snapped = snapshotTitles(runs);
  const titleFor = (ref: TicketRef | undefined) => (ref ? titleOf?.(ref)?.trim() || kept.get(atTicket(ref)) || snapped.get(atTicket(ref)) : undefined);
  const open = workstreams.filter((v) => v.workstream.closedAt === null);
  const byId = new Map(open.map((v) => [v.workstream.id, v]));
  /** What every need carries of where it is and which ticket it is about. */
  const where = (workstreamId: string | null, ref: TicketRef | null | undefined) => {
    const ws = workstreamId ? byId.get(workstreamId) : undefined;
    const ticket = ref ?? (ws?.workstream.itemKey ? { connectionId: ws.workstream.connectionId, key: ws.workstream.itemKey } : undefined);
    const ticketKey = ticket?.key;
    const title = titleFor(ticket);
    const own = ws ? lessKey(ws.workstream.title, ws.workstream.itemKey) : "";
    return {
      workstreamId,
      ...(ticketKey ? { ticketKey } : {}),
      head: ticket ? (title ? `${shownKey(ticket)} · ${title}` : shownKey(ticket)) : null,
      ...(ws ? { workstreamTitle: own || title || ws.workstream.title } : {}),
    };
  };
  const out: Need[] = [];
  const latest = latestRuns(runs);
  // A blocked wave's run is listed as the wave, whose Resume wave uses the pipeline's resume.
  const blockedWaves = new Set(waves.filter((w) => w.state === "blocked" && w.runId).map((w) => w.runId));

  const repeated = new Set(repeatedComments([...proposals].filter((p) => !heldNote(p, connections)).sort((a, b) => a.createdAt.localeCompare(b.createdAt) || (a.id < b.id ? -1 : 1))).map((p) => p.id));
  for (const p of proposals) {
    if (!live(p) || AGENT_DRAFTS.has(p.intent.type)) continue;
    const workstreamId = draftWorkstream(p, open);
    const ws = workstreamId ? byId.get(workstreamId) : undefined;
    const target = { type: "draft", id: p.id } as const;
    const ticket = targetOf(p.intent);
    const key = ticket ? shownKey(ticket) : undefined;
    const base = { key: `draft:${p.id}`, at: p.createdAt, target, ...where(workstreamId, ticket) };
    // A draft a run left says which run, so a review's comments can be told apart: "R5 review · comment".
    const from = p.origin.type === "run" ? p.origin.runId : null;
    const label = from && ws?.labels.find(([id]) => id === from)?.[1];
    const step = from ? runs.find((r) => r.id === from)?.spec.role : undefined;
    // "GitHub review", not "review": beside a Review run's stage it would read "Review · review".
    const intent = p.intent.type as Drafted;
    const what = intent === "githubReview" ? "GitHub review" : DRAFT_TEXT[intent].replace(/^Draft /, "");
    const title = label ? (step ? `${label} ${step} · ${what}` : `${label} ${what}`) : step ? `${roleLabel(step)} · ${what}` : p.intent.type === "comment" && !from ? commentTitle(p.intent.body) : DRAFT_TEXT[intent];
    const by = label ? (step ? `${label} ${step}` : label) : p.createdBy === "pip" ? "Pip" : p.createdBy === "agent" ? "An agent" : "You";
    const drafted = `${by} drafted ${DRAFT_WHAT[intent](key)}.`;
    const edit = EDITABLE.has(p.intent.type) ? [action("edit", "Edit")] : [];
    if (p.intent.type === "rewrite") {
      // A plan run's description update is how the plan is approved; any other rewrite is read in its diff first.
      const plan = from !== null && stepOf(runs.find((r) => r.id === from)?.spec.role ?? "") === "plan" && !!p.intent.body;
      // A Triage's description update stands where its comment did: a draft that waits for a go-ahead, read in its diff first
      // (never in a batch), and nothing the workstream waits on, so it does not outrank the question or the wait it sits beside.
      const triage = from !== null && stepOf(step ?? "") === "triage" && !!p.intent.body;
      out.push({
        ...base,
        group: triage ? "approve" : "decide",
        kind: plan ? "plan" : "description",
        title: plan ? "Approve the plan" : title,
        why: plan ? `${label ? "An agent" : by} wrote the plan${key ? ` for ${key}` : ""}${label ? ` (run ${label})` : ""}; approving its description update is how the plan is approved.` : drafted,
        ifYouWait: plan ? "Build doesn't start until the plan is approved." : "It stays here until you decide.",
        primary: action("approve", "Approve"),
        secondary: [...edit, action("dismiss", "Skip")],
        batchable: false,
      });
      continue;
    }
    const review = p.intent.type === "githubReview";
    out.push({
      ...base,
      group: "approve",
      kind: review ? "review" : "draft",
      title,
      why: drafted,
      ifYouWait: "It stays here until you decide.",
      primary: action("approve", review ? "Post review" : p.intent.type === "comment" ? "Post comment" : "Approve"),
      secondary: [...edit, action("dismiss", "Skip")],
      batchable: safeToBatch(p) && !repeated.has(p.id) && !heldNote(p, connections),
    });
  }

  for (const run of runs) {
    if (run.archivedAt) continue;
    const ws = runWorkstream(open, run);
    const name = runName(run, ws);
    const at = run.endedAt ?? run.lastProgressAt;
    const base = { key: `run:${run.id}`, runId: run.id, at, target: { type: "run", id: run.id } as const, ...where(ws?.workstream.id ?? null, run.item) };
    const stays = base.ticketKey ? `nothing else in ${shownKeyOf(base.ticketKey)} moves` : "nothing else it blocks moves";
    const asks = openPermissions(run);
    if (asks.length) {
      for (const ask of asks) {
        const wants = permissionWants(ask);
        out.push({
          ...base,
          key: `run:${run.id}:permission:${ask.id}`,
          requestId: ask.id,
          group: "unblock",
          kind: "permission",
          title: `${name} asks to ${wants}`,
          // Enough of the subject to tell two requests apart; the whole request is in the decision, beside its buttons.
          why: `${name} wants to ${wants}${ask.tool ? ` with ${ask.tool}` : ""}${ask.subject.trim() ? `: ${subjectLine(ask.subject)}` : "."}${requestOrdinal(run, ask.id) ? ` (${requestOrdinal(run, ask.id)})` : ""}`,
          ifYouWait: `The agent waits; ${stays}.`,
          primary: action("open", "Review"),
          secondary: [],
          batchable: false,
        });
      }
    } else if (run.state === "needsAnswer") {
      out.push({
        ...base,
        group: "unblock",
        kind: "question",
        // A refused signed commit is fixed in the signing app, not by the words of an answer.
        ...(run.waitsOnSigning
          ? {
              title: `${name} waits on your signing app`,
              why: `Your signing app (for example 1Password) refused ${name}'s commit. Unlock it or allow the request, then answer so the agent commits again.`,
            }
          : { title: `${name} asks a question`, why: `${name} asks: “${clip(run.needs?.trim() || "it is waiting for you", 90)}”` }),
        ifYouWait: `The run stays paused until you answer; ${stays}.`,
        primary: action("answer", "Answer"),
        secondary: [],
        batchable: false,
      });
    } else if (run.state === "needsPermission") {
      const ask = permissionRequest(run.needs);
      const command = ask?.command ?? "";
      const wants = !command ? `${name} asks permission.` : ask?.tool && ask.tool !== "Bash" ? `${name} wants to use ${ask.tool} on \`${clip(command, 90)}\`.` : `${name} wants to run \`${clip(command, 90)}\`.`;
      out.push({
        ...base,
        group: "unblock",
        kind: "permission",
        title: `${name} asks to run a command`,
        why: wants,
        ifYouWait: `The run stays paused; ${stays}.`,
        primary: action("open", "Open in Terminal"),
        secondary: [],
        batchable: false,
      });
    } else if (run.state === "systemBlocked") {
      const signIn = `${name} ${signInText(instanceOf(connections, run.runsOn?.instanceId ?? DEFAULT_INSTANCE).name)}`;
      out.push({
        ...base,
        group: "unblock",
        kind: "signIn",
        title: signIn,
        why: `${signIn}.`,
        ifYouWait: `The run stays blocked; ${stays}.`,
        primary: action("open", "Open Terminal to sign in"),
        secondary: [],
        batchable: false,
      });
    } else if (run.state === "failed" && !dismissed.has(run.id) && latest.has(run.id)) {
      const help = failureHelp(run, instanceOf(connections, run.runsOn?.instanceId ?? DEFAULT_INSTANCE));
      const limited = help?.kind === "usageLimit";
      out.push({
        ...base,
        group: "unblock",
        kind: "failure",
        title: limited ? `${name} hit the usage limit` : `${name} failed`,
        why: limited ? `${name} hit the usage limit, so it stopped. ${resetSaid(run)}` : `${name} failed: ${sentence(help?.summary ?? (run.error?.trim() || "no reason was recorded"))}`,
        ifYouWait: limited
          ? `Nothing carries on by itself; it stays here until you ${help.primary?.act === "carryOn" ? "carry on" : "start it again"} or dismiss it.`
          : "Nothing retries by itself; it stays here until you retry or dismiss it.",
        // A step that waits (Carry on before the limit resets) is only in the run, which says when it is ready.
        primary: help?.primary && !help.primary.waits ? action("open", help.primary.label) : help?.primary ? action("open", "Open the run") : help?.retry === false || run.harnessSession ? action("open", "Open the run") : action("retry", run.shortId ? "Open in Terminal" : "Retry"),
        secondary: [action("dismiss", "Dismiss")],
        batchable: false,
      });
    } else if (run.looseEnds && leftUnfinished(run, dismissed) && latest.has(run.id) && !blockedWaves.has(run.id)) {
      const ends = run.looseEnds;
      const unpushed = ends.unpushed ?? 0;
      out.push({
        ...base,
        group: "unblock",
        kind: "unfinished",
        title: ends.blocked ? `${name} finished blocked` : unpushed > 0 ? `${name} finished with ${unpushed === 1 ? "a commit" : `${unpushed} commits`} not pushed` : `${name} finished without its report`,
        why: `${name} finished, but ${looseEndsSaid(ends).join("; ")}.`,
        ifYouWait: "Nothing carries on by itself; it stays here until you message the agent or dismiss it.",
        primary: action("open", "Open the run"),
        secondary: [action("dismiss", "Dismiss")],
        batchable: false,
      });
    }
  }

  for (const v of open) {
    if (!v.pipAsk) continue;
    const id = v.workstream.id;
    // Pip passing on a run's question: while the run waits, its own need is the one entry, and answering it answers Pip's too.
    const ask = v.pipAsk;
    if (runs.some((r) => passesOn(ask, r.id) && !r.archivedAt && r.state === "needsAnswer" && runWorkstream(open, r)?.workstream.id === id)) continue;
    out.push({
      key: `pip-ask:${id}`,
      group: "decide",
      kind: "pipAsk",
      ...where(id, null),
      title: "Pip asks you",
      why: `Pip asks: “${clip(v.pipAsk.question, 140)}”`,
      ifYouWait: "Pip waits for your answer in the conversation.",
      at: v.pipAsk.at,
      primary: action("reply", "Answer in Pip"),
      secondary: [action("dismiss", "Dismiss")],
      target: { type: "workstream" },
      batchable: false,
    });
  }

  for (const v of open) {
    const reason = v.workstream.pausedReason;
    const paused = pausedText(reason);
    if (!reason || !paused) continue;
    const id = v.workstream.id;
    out.push({
      key: `paused:${id}`,
      group: "unblock",
      kind: "paused",
      ...where(id, null),
      title: paused,
      why: reason === "ceiling" ? "Pip was woken too often today, so Gossamr paused it." : "You paused it.",
      ifYouWait: "Pip isn't woken; its agents carry on.",
      at: pausedAt?.[id] ?? v.workstream.createdAt,
      primary: action("resume", "Resume"),
      secondary: [],
      target: { type: "workstream" },
      batchable: false,
    });
  }

  for (const w of waves) {
    // A wave on the host that landed only some of what it made ready leaves you the rest, until you dismiss it.
    const yours = w.landing.filter((l) => !l.merged);
    if (yours.length && !dismissed.has(landKey(w))) {
      const id = byId.has(w.workstream) ? w.workstream : null;
      const one = yours.length === 1 ? yours[0] : null;
      out.push({
        key: landKey(w),
        ...where(id, null),
        target: { type: "wave", id: w.id },
        group: "decide",
        kind: "waveLand",
        title: one ? `Merge ${one.number ? `#${one.number}` : one.pr} yourself` : `Merge ${yours.length} pull requests yourself`,
        why: clip(yours.map((l) => `${l.number ? `#${l.number}` : l.pr}: ${l.said.replace(/^You merge it: /, "")}`).join(" "), 300),
        ifYouWait: landWait(w, yours),
        at: w.decidedAt ?? w.proposedAt,
        primary: action("dismiss", "Dismiss"),
        secondary: [],
        batchable: false,
      });
    }
    // A wave on the host that failed and can still be resumed waits on you as a cut one does.
    const failed = w.state === "failed" && !!w.prep && w.resumable;
    if (w.state !== "proposed" && w.state !== "interrupted" && w.state !== "blocked" && !failed) continue;
    // A blocked wave on the host has ended: there is nothing to resume, and its card says what is left.
    if (w.state === "blocked" && w.prep) continue;
    const run = w.runId ? runs.find((r) => r.id === w.runId) : undefined;
    // A blocked wave you dismissed leaves Needs you for that finish, as a run's loose ends do; its next one shows again.
    if (w.state === "blocked" && run && dismissed.has(unfinishedKey(run))) continue;
    const id = byId.has(w.workstream) ? w.workstream : null;
    const what = `${w.entries.join(", ")} in ${w.repo}${w.base ? ` on ${w.base}` : ""}`;
    const base = { key: `wave:${w.id}`, ...where(id, null), target: { type: "wave", id: w.id } as const, secondary: [], batchable: false };
    out.push(
      w.state === "proposed"
        ? w.base
          ? // Start refuses a wave with a base, so it is offered only Decline.
            { ...base, group: "decide", kind: "wave", title: "Pip proposes a wave", why: `Build ${what}, up to open pull requests: ${clip(w.why, 140)}`, ifYouWait: `${WAVE_BASE_NOT_YET} It stays here until you decline it.`, at: w.proposedAt, primary: action("dismiss", "Decline") }
          : { ...base, group: "decide", kind: "wave", title: "Pip proposes a wave", why: `Build ${what}, up to open pull requests: ${clip(w.why, 140)}`, ifYouWait: `Nothing runs until you start it. It goes as far as open pull requests; Gossamr stops a merge or a push to ${waveGuarded(w.base)} it sees, and only branch protection makes that certain.`, at: w.proposedAt, primary: action("approve", "Start wave"), secondary: [action("dismiss", "Decline")] }
        : w.state === "blocked"
          ? { ...base, ...(run ? { runId: run.id } : {}), group: "unblock", kind: "waveCut", title: "A wave is blocked", why: `The wave building ${what} ${waveBlockedSaid(run)}`, ifYouWait: "Nothing is sent to it until you resume it; it stays here until you resume or dismiss it.", at: w.decidedAt ?? w.proposedAt, primary: action("resume", "Resume wave"), secondary: run ? [action("dismiss", "Dismiss")] : [] }
          : failed
            ? { ...base, group: "unblock", kind: "waveCut", title: "A wave failed", why: `The wave building ${what} failed.${w.said ? ` ${clip(w.said, 200)}` : ""}`, ifYouWait: `Nothing runs until you resume it. Resume runs its workflow again from what finished; Stop wave ends it for good.${waveUnsure(w)}${waveForget(w)}`, at: w.decidedAt ?? w.proposedAt, primary: action("resume", "Resume wave"), secondary: [action("stop", "Stop wave")] }
            : { ...base, group: "unblock", kind: "waveCut", title: "A wave was cut short", why: `The wave building ${what} stopped before it ended.${w.prep ? " Its agents may still be running." : ""}${w.said ? ` ${clip(w.said, 200)}` : ""}`, ifYouWait: waveCutWait(w), at: w.decidedAt ?? w.proposedAt, primary: action("resume", "Resume wave"), secondary: w.prep ? [action("stop", "Stop wave")] : [] },
    );
  }

  return out.sort(byRank);
}

/** The need of a wave's pull requests left to you; Dismiss keeps it out of Needs you. */
export const landKey = (w: Pick<Wave, "id">) => `land:${w.id}`;

/** Whether your own Merge is offered for `l`: not merged, and Gossamr kept the head the wave verified. */
export const mergeable = (l: PrLanding): l is PrLanding & { number: number; sha: string } => !l.merged && !!l.number && !!l.sha;

/** What waits on you for a wave's pull requests left to you: Merge here where it is offered, GitHub for the rest. */
function landWait(w: Wave, yours: readonly PrLanding[]): string {
  const here = yours.filter(mergeable);
  const counts = `only a merge here counts as you landing a wave in ${w.repo}`;
  if (!here.length) return `Gossamr merges none of them. Merge them on GitHub, which doesn't count as you landing a wave in ${w.repo}.`;
  if (here.length === yours.length) return `Gossamr merges none of them. Merge each here at the head the wave verified: ${counts}.`;
  return `Gossamr merges none of them. Merge ${here.map((l) => `#${l.number}`).join(", ")} here at the head the wave verified: ${counts}. Merge the rest on GitHub.`;
}

/** Why a blocked wave stopped, by its run's loose ends: a report that says blocked, or none. */
/** What waits on a cut wave's Resume: on the host, its agents' questions and the steps that may have written. */
function waveCutWait(w: Wave): string {
  if (!w.prep) return "Nothing is sent to it until you resume it.";
  return `Nothing watches or answers its agents until you resume it.${waveUnsure(w)}${waveForget(w)}`;
}

/** The steps that started and did not end, which may have written and which Resume runs again. */
function waveUnsure(w: Wave): string {
  return w.unsure.length ? ` These steps may have written to GitHub before it stopped: ${w.unsure.join(", ")}. Check them there first: Resume runs them again.` : "";
}

/** The steps a changed workflow no longer asks for, which Resume drops. */
function waveForget(w: Wave): string {
  return w.forget.length ? ` Its workflow changed and no longer asks for these steps that started: ${w.forget.join(", ")}. Resume goes on without them.` : "";
}

export function waveBlockedSaid(run: Pick<Run, "looseEnds"> | undefined): string {
  if (run?.looseEnds?.blocked) return "stopped on a blocker its agent reported. Clear it, then resume: its agent finishes the blocked entries.";
  if (run?.looseEnds?.unreported) return "ended without its agent's report. Resume to have it finish.";
  return "stopped on a blocker or without a report. Clear what stopped it, then resume it.";
}

/**
 * What the waves waiting in workstream `workstreamId` need, a line each by their plan ("Wave proposed: docs/plan.md"),
 * and a last line when something else waits there too. Empty when no wave waits.
 */
export function wavesWaitingSaid(list: readonly Pick<Need, "workstreamId" | "target">[], waves: readonly Pick<Wave, "id" | "plan" | "state">[], workstreamId: string | null): string[] {
  const byId = new Map(waves.map((w) => [w.id, w]));
  const here = list.filter((n) => n.workstreamId === workstreamId);
  const lines = here.flatMap((n) => {
    const wave = n.target.type === "wave" ? byId.get(n.target.id) : undefined;
    const said = wave && WAVE_WAITS[wave.state];
    return said ? [`${said}: ${wave.plan}`] : [];
  });
  return lines.length && here.length > lines.length ? [...lines, "Open it to see what else needs you."] : lines;
}

const WAVE_WAITS: Partial<Record<Wave["state"], string>> = { proposed: "Wave proposed", blocked: "Wave blocked", interrupted: "Wave cut short" };

/** How many of `list` wait in workstream `workstreamId`; null counts General's. */
export function needsIn(list: readonly Pick<Need, "workstreamId">[], workstreamId: string | null): number {
  return list.filter((n) => n.workstreamId === workstreamId).length;
}

/**
 * The needs by where they are: one group per workstream with any, and General's, the group whose top need ranks highest
 * first. A group's `top` is its highest-ranked need, `rest` the others in order, and `safeBatch` its batchable pending
 * drafts, which may be approved together.
 */
export function needGroups(list: readonly Need[]): NeedGroup[] {
  const by = new Map<string | null, Need[]>();
  for (const n of [...list].sort(byRank)) by.set(n.workstreamId, [...(by.get(n.workstreamId) ?? []), n]);
  const groups: NeedGroup[] = [];
  for (const [workstreamId, all] of by) {
    const [top, ...rest] = all;
    groups.push({
      workstreamId,
      ticketKey: workstreamId === null ? null : (top.ticketKey ?? null),
      title: workstreamId === null ? GENERAL_TITLE : (top.workstreamTitle ?? top.head ?? top.title),
      top,
      rest,
      count: all.length,
      safeBatch: all.filter((n) => n.batchable),
    });
  }
  return groups.sort((a, b) => byRank(a.top, b.top));
}

/**
 * Where the person's attention goes once the need `removed` is dealt with: the need that followed it in `previous` (the
 * keys as the list ordered them), else the top of the list that is left (the list wraps); null when none is left.
 */
export function needAfter<T extends Pick<Need, "key">>(previous: readonly string[], removed: string, current: readonly T[]): T | null {
  const now = new Map(current.map((n) => [n.key, n]));
  const at = previous.indexOf(removed);
  if (at >= 0) {
    for (let i = at + 1; i < previous.length; i++) if (now.has(previous[i])) return now.get(previous[i])!;
    const first = previous.find((k) => now.has(k));
    if (first !== undefined) return now.get(first)!;
  }
  return current[0] ?? null;
}

/**
 * The need to point the person at while they read `open`: the top-ranked need that ranks above it, came in after it was
 * opened (is not in `seen`, the keys when it opened) and is a Decide or an Unblock. Null when there is none.
 */
export function higherPriority<T extends Pick<Need, "key" | "group" | "at">>(list: readonly T[], open: string, seen: ReadonlySet<string>): T | null {
  const ranked = [...list].sort(byRank);
  const at = ranked.findIndex((n) => n.key === open);
  if (at < 0) return null;
  return ranked.slice(0, at).find((n) => !seen.has(n.key) && (n.group === "decide" || n.group === "unblock")) ?? null;
}
