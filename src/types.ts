
export type StatusCategory = "new" | "indeterminate" | "done";

export interface Status {
  name: string;
  category: StatusCategory;
}

export interface Person {
  accountId: string;
  name: string;
  avatarUrl?: string | null;
}

/** A node of a Jira document (Atlassian Document Format). */
export interface AdfNode {
  type: string;
  text?: string;
  attrs?: Record<string, unknown>;
  marks?: AdfMark[];
  content?: AdfNode[];
}

export interface AdfMark {
  type: string;
  attrs?: Record<string, unknown>;
}

export interface Attachment {
  id: string;
  filename: string;
  mimeType: string;
  size: number;
}

export interface Comment {
  id: string;
  author: Person;
  created: string;
  body: string;
  /** People @mentioned in the comment, with the name as it appears in `body`. */
  mentioned?: { accountId: string; name: string }[];
  /** The body as Jira's document, when known; `body` is its plain text. */
  doc?: AdfNode | null;
}

export interface FieldChange {
  field: string;
  from: string | null;
  to: string | null;
  author: Person;
  at: string;
}

export interface SubtaskRef {
  key: string;
  summary: string;
  done: boolean;
}

export interface Ticket {
  key: string;
  summary: string;
  type: string;
  status: Status;
  priority: string | null;
  assignee: Person | null;
  reporter: Person | null;
  parent: { key: string; summary: string } | null;
  description: string;
  descriptionDoc?: AdfNode | null;
  comments: Comment[];
  attachments?: Attachment[];
  /** Changes made by other people since the user last opened the ticket. */
  changes: FieldChange[];
  subtasks: SubtaskRef[];
  /** Keys of issues in this epic; empty for non-epics. */
  children: string[];
  dueDate: string | null;
  /** When the ticket was resolved, if it is and that's known. */
  resolved?: string | null;
  sprint: string | null;
  url: string;
  updated: string;
}

export type EventKind = "mention" | "comment" | "status" | "assigned" | "field";

export interface InboxEvent {
  id: string;
  kind: EventKind;
  ticketKey: string;
  actor: Person;
  at: string;
  text: string;
  unread: boolean;
  doneAt: string | null;
  snoozedUntil: string | null;
}

export interface Transition {
  id: string;
  name: string;
  to: Status;
}

export interface Snapshot {
  me: Person;
  site: string;
  tickets: Record<string, Ticket>;
  events: InboxEvent[];
  watching: string[];
  lastSyncAt: string | null;
  /** The last sync's error message, cleared by the next successful sync. */
  syncError?: string | null;
}

/* Connector-neutral model, mirroring src-tauri/src/domain. Names carry a `Work` prefix where they would clash with
   the Jira-shaped types above or with DOM globals. */

export interface ItemRef {
  connectionId: string;
  externalId: string;
  /** For display only; identity is `connectionId` plus `externalId`. */
  key: string;
}

export interface ContainerRef {
  connectionId: string;
  externalId: string;
}

export interface PersonRef {
  connectionId: string;
  accountId: string;
}

export type WorkCategory = "todo" | "active" | "done";

export interface StatusDef {
  id: string;
  name: string;
  category: WorkCategory;
}

export type Transitions = { kind: "any" } | { kind: "graph"; moves: { from: string; to: string }[] };

export interface Workflow {
  statuses: StatusDef[];
  /** Jira only reveals moves per issue, so its graph is empty; ask `transitions` for a real ticket. */
  transitions: Transitions;
}

export interface WorkContainer {
  ref: ContainerRef;
  key: string;
  name: string;
  workflow: Workflow;
}

export type WorkMark = "bold" | "italic" | "strike" | "code";

export type WorkInline =
  | { type: "text"; text: string; marks: WorkMark[] }
  | { type: "link"; href: string; text: string }
  | { type: "mention"; person: PersonRef; name: string }
  | { type: "lineBreak" };

export type WorkBlock =
  | { type: "paragraph"; content: WorkInline[] }
  | { type: "heading"; level: number; content: WorkInline[] }
  | { type: "list"; ordered: boolean; items: WorkBlock[][] }
  | { type: "quote"; content: WorkBlock[] }
  | { type: "code"; language: string | null; text: string }
  | { type: "rule" }
  /** A collapsible section (Jira's expand): readers see the title, agents get the content in full. */
  | { type: "expand"; title: string; content: WorkBlock[] };

export interface WorkDoc {
  blocks: WorkBlock[];
}

export type WorkItemKind = "task" | "bug" | "story" | "epic";
export type WorkPriority = "lowest" | "low" | "medium" | "high" | "highest";

export interface WorkLink {
  /** `from` blocks, relates to or duplicates `to`. */
  from: ItemRef;
  to: ItemRef;
  kind: "blocks" | "relates" | "duplicates" | "implementedBy";
}

/** A cached item. The tracker's raw payload stays in the backend, so it is always null here. */
export interface WorkItem {
  item: ItemRef;
  container: ContainerRef;
  kind: WorkItemKind;
  title: string;
  body: WorkDoc;
  status: StatusDef;
  assignee: PersonRef | null;
  reporter: PersonRef | null;
  priority: WorkPriority | null;
  parent: ItemRef | null;
  labels: string[];
  created: string;
  updated: string;
  links: WorkLink[];
  commentCount: number;
  lastCommenter: PersonRef | null;
  extra: null;
  /** Set on an item read live from a container that isn't watched. It isn't stored, so it is read-only. */
  unwatched?: boolean;
  /** Set on an item of a GitHub Project. */
  project?: ProjectItem;
}

/** A GitHub Project item's content. A redacted one is in a repository the login can't see. */
export type ProjectContent = "draftIssue" | "issue" | "pullRequest" | "redacted";

export interface ProjectItem {
  content: ProjectContent;
  /** `owner/repo#number` once the item is an issue or a pull request: shown beside the key, never the key. */
  reference: string | null;
  url: string | null;
  /** The issue's or pull request's own state on GitHub: open, closed, merged or draft. */
  state: string | null;
  archived: boolean;
  /** The item's other field values, as the project names them. */
  fields: [string, string][];
}

/** The query language for views and search. The backend narrows in SQL and then applies it exactly. */
/** What the person can see when they ask Pip. A page that doesn't know an item's connection sends an empty `connectionId`. */
export interface ScreenContext {
  view: string | null;
  item: ItemRef | null;
  filter: WorkFilter | null;
  selection: ItemRef[];
  /** The agent run open in the run sheet. */
  run?: string | null;
  /** How many agents wait on the person. */
  runsWaiting?: number;
  /** The runs the Agents view lists, by state, such as "1 needs you · 2 running". */
  runsSummary?: string;
}

export type WorkFilter =
  | { type: "needsMe" }
  | { type: "mine" }
  | { type: "unassigned" }
  | { type: "blocked" }
  | { type: "open" }
  | { type: "assignee"; person: PersonRef }
  | { type: "status"; name: string }
  | { type: "category"; category: WorkCategory }
  | { type: "stale"; days: number }
  | { type: "container"; container: ContainerRef }
  | { type: "parent"; item: ItemRef }
  | { type: "label"; label: string }
  | { type: "text"; text: string }
  | { type: "items"; items: ItemRef[] }
  /** Client-only: the backend has no code links in its filter, so this is applied over the cached links and never sent to it. */
  | { type: "code"; check: CodeFilterKind }
  /** Client-only, like `code`: the items of one Jira connection. Never sent to the backend. */
  | { type: "connection"; connectionId: string }
  | { type: "and"; filters: WorkFilter[] };

/** `has`/`none`: a linked pull request or not. `open` includes drafts. `failing` looks at open and draft ones. */
export type CodeFilterKind = "has" | "none" | "open" | "merged" | "failing";

export interface WorkEvent {
  id: string;
  connectionId: string;
  at: string;
  kind:
    | "commentAdded"
    | "statusChanged"
    | "assigned"
    | "itemCreated"
    | "prOpened"
    | "prMerged"
    | "checkFailed"
    | "reviewRequested"
    | "prClosed"
    | "prReadyForReview"
    | "reviewSubmitted"
    | "prMentioned"
    | "fieldChanged";
  subject: { type: "item"; item: ItemRef } | { type: "codeChange"; repo: string; number: number };
  actor: PersonRef | null;
  payload: unknown;
}

export interface FeedCursor {
  at: string;
  id: string;
  /** Breaks a tie between the same event on two connections. Sent back as received. */
  connectionId?: string;
}

/** What a feed shows, mirroring src-tauri/src/domain/event.rs. No kinds means every kind. */
export interface FeedQuery {
  kinds?: WorkEvent["kind"][];
  mentionsOnly?: boolean;
  unreadOnly?: boolean;
  container?: ContainerRef | null;
  /** Also entries about items in containers that aren't watched. */
  includeUnwatched?: boolean;
  before?: FeedCursor | null;
  limit?: number;
}

/** One event about an item, with the state the person has given it. */
export interface FeedEntry {
  id: string;
  connectionId: string;
  at: string;
  kind: WorkEvent["kind"];
  item: ItemRef;
  /** Null once the item has left the cache. */
  itemTitle: string | null;
  actor: PersonRef | null;
  actorName: string | null;
  text: string;
  mention: boolean;
  unread: boolean;
  done: boolean;
}

export interface FeedPage {
  entries: FeedEntry[];
  /** Present when more entries follow. */
  next: FeedCursor | null;
}

/** The `cache` topic of the `changed` event, when a sync or a write changed what the cache holds. */
export interface CacheChanged {
  connectionId: string;
}

/** A write drafted for approval, mirroring src-tauri/src/domain/proposal.rs. Only an approval applies it. */
export type Intent =
  | { type: "comment"; item: ItemRef; body: WorkDoc }
  | { type: "transition"; item: ItemRef; to: string }
  | { type: "create"; container: ContainerRef; fields: NewWorkItem; link: WorkLink | null }
  | { type: "update"; item: ItemRef; patch: WorkPatch }
  | { type: "link"; from: ItemRef; to: ItemRef; kind: WorkLink["kind"] }
  | { type: "subtasks"; parent: ItemRef; summaries: string[] }
  /** Turns a GitHub Project's draft issue into an issue in `repo` (`owner/name`); the item keeps its key. */
  | { type: "convert"; item: ItemRef; repo: string }
  /** A new title and/or description, each with the text it was drafted against; an approval refuses when the ticket no longer reads that way. */
  | { type: "rewrite"; item: ItemRef; title: TitleChange | null; body: BodyChange | null; /** What the old description holds that this turns into plain text, such as `tables`. */ flattened: string[] }
  /** History only: Pip starts agents directly now. Stored drafts of it still read; none can be made or applied. */
  | { type: "startRun"; connectionId: string; item: ItemRef | null; spec: RunSpec }
  /** History only: Pip messages agents directly now. */
  | { type: "followUp"; connectionId: string; runId: string; shortId?: string | null; item: ItemRef | null; message: string; reason: string }
  /** History only: Pip messages agents directly now. */
  | { type: "runAnswer"; connectionId: string; runId: string; shortId: string | null; item: ItemRef | null; message: string; question: string | null }
  /** Never applied with `proposalsApprove`: a plain comment review of pull request `number` in `repo` at `commitSha`, built by Gossamr from a Review run's findings. `connectionId` is the code host's; `item` is the run's ticket, for grouping only. */
  | { type: "githubReview"; connectionId: string; item: ItemRef | null; runId: string; repo: string; number: number; commitSha: string; summary: string; comments: ReviewComment[] };

/** Which side of a diff a review comment sits on, spelled as GitHub spells it: the old file's lines or the new file's. */
export type DiffSide = "LEFT" | "RIGHT";

/** One inline comment of a review draft, at a line of the pull request's diff. */
export interface ReviewComment {
  path: string;
  line: number;
  side: DiffSide;
  body: string;
}

/** Whether the token may post a review on a repository, and when not, why, in a sentence for the person. */
export interface ReviewAccess {
  canPost: boolean;
  reason: string | null;
}

/** The review an approved `githubReview` draft became on the host. */
export interface PostedReview {
  id: number;
  url: string;
  at: string;
}

/**
 * A review sent to GitHub without learning whether it went through, as `MaybePosted` in `domain/proposal.rs`: kept apart
 * from `error`, so an edit doesn't clear it, until GitHub is seen to have it or the person posts anyway.
 */
export interface MaybePosted {
  at: string;
  /** The commit and summary it was sent with, by which it is looked for on the pull request. */
  commitSha: string;
  summary: string;
  /** When Gossamr last looked for it and didn't find it, or couldn't look; then the person may post anyway. */
  checkedAt?: string | null;
}

export interface TitleChange {
  from: string;
  to: string;
}

/** A description as it read when drafted and as it would read; the Markdown forms are written by the backend. */
export interface BodyChange {
  from: WorkDoc;
  to: WorkDoc;
  fromText: string;
  toText: string;
}

export interface NewWorkItem {
  title: string;
  body: WorkDoc;
  kind: WorkItemKind;
  assignee: PersonRef | null;
  parent: ItemRef | null;
  priority: WorkPriority | null;
  labels: string[];
  /** The repository (`owner/name`) a GitHub Project's new item is an issue in; absent makes a draft issue. */
  repo?: string | null;
}

/** Triage fields; null leaves a field alone. */
export interface WorkPatch {
  assignee: PersonRef | null;
  parent: ItemRef | null;
  priority: WorkPriority | null;
}

export type ProposalOrigin =
  /** Drafted by Pip while answering `requestId`, in a workstream's conversation when `workstream` is set. */
  | { type: "chat"; requestId: string; workstream?: string | null }
  | { type: "board" }
  /** Made from an agent run's result; the text is the agent's. `workstream` is the run's own. */
  | { type: "run"; runId: string; shortId: string | null; workstream?: string | null };

/** Who drafted a proposal. `agent` is a run's result made into a draft; drafts stored before it existed say `user`. */
export type ProposalMaker = "user" | "pip" | "agent";

export type ProposalState =
  | { type: "pending" }
  | { type: "applying" }
  | { type: "applied" }
  | { type: "skipped" }
  | { type: "retired"; reason: string };

export type ProposalStateKind = ProposalState["type"];

export interface ProposalBasis {
  item: ItemRef;
  statusId: string;
  commentCount: number;
  assignee: PersonRef | null;
  parent: ItemRef | null;
  priority: WorkPriority | null;
}

export interface ProposalRevision {
  at: string;
  note: string;
  intent: Intent;
}

export interface Proposal {
  id: string;
  createdAt: string;
  updatedAt: string;
  origin: ProposalOrigin;
  createdBy: ProposalMaker;
  intent: Intent;
  /** What the approve button says when the intent doesn't (a transition's name). */
  label: string | null;
  basis: ProposalBasis | null;
  state: ProposalState;
  revisions: ProposalRevision[];
  /** Items an attempt created before it stopped; for subtasks, entry `i` belongs to summary `i`. */
  created: ItemRef[];
  /** Why the last attempt to apply it failed. */
  error: string | null;
  /** The run an approved `startRun` became. */
  run: string | null;
  /** The newer draft of the same kind that replaced this one in its workstream. */
  supersededBy?: string | null;
  /** The review an approved `githubReview` posted. */
  posted?: PostedReview | null;
  /** A post of a `githubReview` whose outcome isn't known; its next post looks for it on GitHub first. */
  maybePosted?: MaybePosted | null;
}

/** Which proposals to list. Every field that is set must match. */
export interface ProposalQuery {
  states?: ProposalStateKind[];
  item?: ItemRef;
  connectionId?: string;
  /** Drafts made in this workstream, or that would start a run in it. */
  workstream?: string;
}

/** A person's edit to a draft, in the terms the editor works in. */
export type ProposalEdit =
  | { type: "comment"; body: string; mentions: { accountId: string; name: string }[]; /** A comment being answered, quoted after the first paragraph. */ quote?: string }
  | { type: "subtasks"; summaries: string[] }
  /** A rewrite's new title and description as Markdown; the ones left out stay as they are. */
  | { type: "rewrite"; title?: string; body?: string }
  /** A new item's fields; the ones left out stay as they are. */
  | { type: "create"; title?: string; body?: string; mentions?: { accountId: string; name: string }[]; kind?: WorkItemKind; container?: ContainerRef; /** A project's new item's repository; "" makes it a draft issue. */ repo?: string }
  /** A review draft's summary and comments, as the person rewords and drops them; the ones left out stay as they are. A person's edit never moves a comment or adds one. */
  | { type: "githubReview"; summary?: string; comments?: ReviewComment[] };

/** The `proposals` topic of the `changed` event, when a draft was created, edited, applied, revised or retired. */
export interface ProposalsChanged {
  connectionId: string;
}

/** What Pip asks an agent to do, as stored. Mirrors src-tauri/src/domain/run.rs. */
export interface RunSpec {
  /** A short free label such as planner, builder or reviewer. */
  role: string;
  /** `owner/name`. */
  repo: string;
  clonePath: string;
  base: string;
  /** The worktree folder; with `worktree-` in front it is also the branch. */
  name: string;
  /** Pip's brief for the agent. */
  brief: string;
  /** The key of the ticket the run is about. */
  ticket?: string | null;
  /** The Jira site the ticket is on, named beside the key in the agent's prompt. */
  site?: string | null;
  /** Snapshot of the ticket made by the backend, never taken from a model. */
  ticketBlock?: string | null;
  /** The pull request the run checks out. */
  pr?: number | null;
  /** The pull request's head commit when the run was started. */
  prSha?: string | null;
  /** Whether the prompt tells the agent about Gossamr's tools. Every launch offers them. */
  report?: boolean;
  /** The workstream the run belongs to. Never part of the prompt. */
  workstream?: string | null;
}

/** What a permission request asks for, as the harness names it. `other`: a kind this build can't read. */
export type PermissionKind = "command" | "file_change" | "permissions" | "tool" | "other";

/** A permission request of a run on the harness, as the harness sent it: masked there, never cut. An allow allows all of `input`, so offer Allow only where every field of `input` is on screen. */
export interface PermissionRequest {
  /** The harness's id, which an answer names. */
  id: string;
  kind: PermissionKind;
  /** The tool's name: `Bash`, `Edit`, an MCP tool. */
  tool: string;
  /** A heading for it: the whole command, path, pattern, address or query it asks for, else its whole input as JSON. It is not the request: an allow allows all of `input`. */
  subject: string;
  /** The whole request, masked as the harness sent it; text where the harness cut it. The page must show all of it. */
  input: unknown;
  /** The harness masked part of it as a secret (`<redacted>` in place of each), so you can't see all of what an allow runs. */
  masked?: boolean;
  /** It can only be denied: the harness cut it, it is masked, its kind is one Gossamr can't read, Gossamr no longer has it whole, or it holds an integer JavaScript can't hold exactly (beyond ±(2^53 − 1)). */
  denyOnly?: boolean;
  /** Why the harness takes only a deny of it, in its words after "It ": a Codex file change that asks for a folder for the rest of the session, or names changes it never showed. */
  why?: string;
}

export type RunState = "queued" | "launching" | "working" | "needsAnswer" | "needsPermission" | "systemBlocked" | "done" | "failed" | "stopped" | "unknown";

/**
 * Why a run failed, for the failures the person can fix. `Run.error` has the full text. `signingNeedsYou`: a commit the
 * person's signing agent refused ended the run. `interrupted`: an agent an earlier release started was stopped when
 * Gossamr moved its runs to the harness; its worktree stays, and Clean up removes it. `untrustedFolder` and `modeRefused`
 * are only on runs an earlier release stored: they get no help, and a retry starts them on the harness. `usageLimit`: the
 * login's usage limit refused a turn; `resetsAt` is when the provider said it resets (ISO 8601), null when it didn't say.
 */
export type RunFailure =
  | { type: "untrustedFolder"; path: string }
  | { type: "notSignedIn" }
  | { type: "claudeMissing" }
  | { type: "modeRefused"; mode: "auto" | "bypass" }
  | { type: "noClone" }
  | { type: "outsideWorkFolder"; path: string }
  | { type: "cloneOccupied"; path: string }
  | { type: "capReached" }
  | { type: "signingNeedsYou" }
  | { type: "usageLimit"; resetsAt: string | null }
  | { type: "versionNotSupported"; version: string | null }
  | { type: "interrupted" }
  | { type: "other" };

/** What a run's turn left undone when it ended as done, from its report and its worktree. */
export interface LooseEnds {
  /** Its last report said blocked. */
  blocked?: boolean;
  /** It has given no report. */
  unreported?: boolean;
  /** Commits in its worktree that no remote branch has. */
  unpushed?: number;
}

export interface Run {
  id: string;
  /** The draft an older run was approved from; empty for a run Pip started. */
  proposalId: string;
  connectionId: string;
  item: ItemRef | null;
  spec: RunSpec;
  /** What the person read when approving. */
  digest: string;
  expectedWorktree: string;
  /** Whether its clone is in Gossamr's work folder, `~/Gossamr/agents`. False for a run an earlier release set up in the person's own clone. Read as true when absent. */
  inWorkFolder?: boolean;
  /** The harness session the run is, once it opened one. */
  harnessSession?: string;
  /** Who settles its agent's permission prompts, as Gossamr last asked the harness: at the start and with each message, answer and resume since. */
  agentPermissions?: AgentPermissions;
  /** The mode its timeline last said while it worked or waited on you. */
  announcedPermissions?: AgentPermissions;
  /** The harness took your answer to its open question, and it has not reached the agent yet; `lastDetail` says so in words. */
  answerWaits?: boolean;
  /** It asks a question while a commit your signing app refused is not yet made: unlocking that app, not the answer's words, unblocks it. */
  waitsOnSigning?: boolean;
  /** Its session was handed over to Terminal: a message to it needs you to say you took it back (`runsAnswer`'s `tookBack`). */
  handedOver?: boolean;
  /** Resume here took it back from Terminal, and it waits at rest for your message (`runsAnswer` sends it). */
  resumedHere?: boolean;
  /** Its agent's permission requests that are still open, oldest first. Each is answered once, with `runsAnswerPermission`. */
  permissions?: PermissionRequest[];
  /** What its last turn left undone though it ended as done: absent while it works, or when it left nothing. */
  looseEnds?: LooseEnds;
  /** Since when its finish's wake waits for work it started in the background. */
  backgroundHeld?: string;
  /** The address and signing key git commits with in the run's clone, read when the run was last made ready. */
  commitEmail?: string | null;
  signingKey?: string | null;
  state: RunState;
  shortId: string | null;
  sessionId: string | null;
  /** The question, or the exact command awaiting permission. */
  needs: string | null;
  /** The question is held in the agent's `ask` call, so the answer goes straight to it. */
  asking?: boolean;
  /** The answer Claude proposes to its own question, when it offers one. */
  suggestedReply?: string | null;
  /** An answer that was stopped on its way: the run is stopped, and this is what it was to be woken with. */
  unsentAnswer?: string | null;
  lastDetail: string | null;
  tokens: number | null;
  branch: string | null;
  /** The agent's final answer when `resultComplete`, else only `summary`. */
  result: string | null;
  /** Claude's own one-line summary of the run. */
  summary?: string | null;
  /** Whether `result` is the whole final answer. Absent in sample data, which is always complete. */
  resultComplete?: boolean;
  error: string | null;
  /** Set with `error` when a launch fails, and for a run on the harness whose session ended in one of these. */
  failure?: RunFailure | null;
  queuedAt: string;
  launchedAt: string | null;
  lastProgressAt: string;
  endedAt: string | null;
  /** Set once a clean-up removed the worktree; the run stays for its result. */
  worktreeRemovedAt?: string | null;
  /** The clean-up left the run's sessions in its login's folder, as it does for a run an earlier release started. */
  sessionsLeft?: boolean;
  /** Set when the person archived the run: it is out of Agents and Needs you, and kept until deleted. */
  archivedAt?: string | null;
  continuedAt?: string | null;
  /** How many times the agent has been given the job: 1 for the first, one more for each follow-up sent back. */
  passes?: number;
  /** Sessions this run left behind when it carried on under a new id. */
  earlierSessions?: { shortId: string; sessionId?: string | null; removed?: boolean }[];
  /** The ticket made from this run's draft once the person approved it. */
  createdItem?: ItemRef | null;
  /** Set while an approved run stays queued only because the most agents allowed are running; it starts by itself once a slot frees. */
  slotWaitSince?: string | null;
  /** The instance and model it launches on, frozen at launch; absent on a run stored before this existed, which takes the Settings default then. */
  runsOn?: ModelChoice | null;
  /** Why a queued run isn't launching though a slot is free: its instance or model can't run it yet. */
  waitReason?: string | null;
  /** Why a queued run waits: the agents running against Agents running at once, runs approved before it, its clone being made, or another agent's start. */
  queueReason?: string | null;
  /** Who started it; absent in sample data and in runs stored before Pip started agents, which are the person's. */
  createdBy?: ProposalMaker;
  /** The Pip turn that started it, when Pip did. */
  origin?: ProposalOrigin | null;
}

/** Why a message to a run handed over to Terminal waits on you, as `HANDED_OVER_ASK` in `runs/message.rs`. */
export const HANDED_OVER_ASK = "It was handed over to Terminal. Say whether you took it back there before Gossamr resumes it.";

/** A run Resume here took back from Terminal, as `RESUMED_HERE` in `runs/consumer.rs`. */
export const RESUMED_HERE = "Resumed here. Message the agent to go on.";

/** Why the resume command waits while the harness's agent goes, as `AGENT_STOPPING` in `runs/on_harness.rs`. */
export const AGENT_STOPPING = "Its agent is still stopping.";

/** Why Resume here and the resume command refuse a run, as `NOT_HANDED_OVER` in `runs/on_harness.rs`. */
export const NOT_HANDED_OVER = "It isn't handed over to Terminal.";

/** Why Clean up leaves a run handed over to Terminal while its worktree is there, as `HANDED_OVER_CLEANUP` in `runs/cleanup.rs`. */
export const HANDED_OVER_CLEANUP = "Handed over to Terminal, which works in its worktree. Quit it there and press Resume here, or remove the worktree yourself once you are done there, then Clean up.";

/** Said wherever a result is only the one-line summary Claude keeps, so nobody takes it for the whole answer. */
export const SUMMARY_ONLY = "Gossamr could only read a one-line summary of the run, not its full answer. Open the session to see the rest.";

/** The part of a run's result meant for Jira. Without a `For Jira:` section it is the whole answer, shortened. */
export interface JiraNote {
  text: string;
  fromMarker: boolean;
}

/** The one ticket an investigation with no ticket proposes in its `New ticket:` section. */
export interface TicketProposal {
  title: string;
  kind: WorkItemKind;
  body: string;
}

/** How a run's result was read: from its report through the tool, its `For Jira:` section, the whole answer, or only the summary. */
export type ResultSource = "structured" | "whole" | "summaryOnly";

/** What came of offering a run the report tool. */
export interface ReportView {
  /** The session was given the tool when it launched. */
  offered: boolean;
  /** What the agent said about how it ended, when its report is the one in use. */
  status: "done" | "blocked" | null;
  revision: number;
  calls: number;
  rejections: number;
  /** A report exists but was made before the person answered or carried on, so the written answer is used. */
  stale: boolean;
  /** The tool stopped taking calls for this run: too many, or too many refused. */
  locked: boolean;
  firstAt: string | null;
  lastAt: string | null;
}

/** What the run sheet shows about a result: the note, the other tickets it names, and the change the run produced. */
export interface RunOutcome {
  note: string | null;
  change: CodeChange | null;
  summaryOnly: boolean;
  source: ResultSource | null;
  report: ReportView | null;
}

/** A review's conclusion: `blocking` when it found something that has to be fixed before the change is ready. */
export type ReviewVerdict = "pass" | "blocking";

export type ReviewSeverity = "blocking" | "should-fix" | "nit";

/** One thing a review found, and the file and line, command or acceptance point it rests on. The words are the agent's. */
export interface ReviewFinding {
  severity: ReviewSeverity;
  text: string;
  where: string | null;
}

/** A review's verdict as the sheet and card show it. Only the verdict and the counts are meant to be acted on. */
export interface ReviewView {
  verdict: ReviewVerdict;
  blocking: number;
  shouldFix: number;
  nits: number;
  findings: ReviewFinding[];
  /** Reported through the tool, or read from the `Verdict:` line of the written answer. */
  source: "structured" | "written";
}

/** The whole plan of a Plan run drafted as a comment, and whether it had to be cut to fit a Jira comment. */
export interface PlanComment {
  proposal: Proposal;
  cut: boolean;
  total: number;
}

/** One line of what the agent did, kept for the run sheet's timeline. */
export interface RunEvent {
  runId: string;
  seq: number;
  at: string;
  kind: string;
  text: string;
  /** Longer text behind the line, shown on request. */
  detail: string | null;
}

/** Which runs to list. Every field that is set must match. */
export interface RunQuery {
  states?: RunState[];
  item?: ItemRef;
  connectionId?: string;
  /** Runs linked to this workstream. */
  workstream?: string;
  /** Runs on this provider instance; a run with no choice is on the default instance. */
  runsOn?: string;
}

/**
 * Mirrors `WorkstreamUndo` in src-tauri/src/inbox/workstreams.rs. What the person's Undo takes back: "Bring them here"
 * (the runs and drafts it moved, which go back to General).
 */
export type WorkstreamUndo = { type: "adopt"; runs: string[]; drafts: string[] };

/** Runs and pending drafts on a workstream's ticket that belong to no workstream (they sit under General), by id; also what bringing them in moved. As `Adoptable` in src-tauri/src/inbox/workstreams.rs. */
export interface Adoptable {
  runs: string[];
  drafts: string[];
}

/** What a ticket looked like when its workstream opened, to notice it drifting. */
export interface WorkstreamBasis {
  statusId: string;
  assignee: PersonRef | null;
  /** A basis kept before summaries were has none, and isn't compared on its summary until taken again. */
  summaryDigest?: string | null;
  descriptionDigest: string;
  /** The fields a draft the person approved has just written, not compared until taken again from the ticket. */
  changing?: string[];
}

/**
 * Why a workstream is paused, as `pausedReason` stores it: the person paused it, or Gossamr did for waking Pip too often
 * in a day (`ceiling`). A paused workstream gets no wakes until the person resumes it. A stored reason this version
 * doesn't know reads as `person`.
 */
export type PauseReason = "person" | "ceiling";

/** Where a workstream is, derived from its runs and never stored. */
export type WorkstreamStage = "intake" | "investigate" | "triage" | "plan" | "build" | "review" | "verify" | "done";

/** One piece of work (usually a ticket) that the person, Pip and the runs linked to it carry from intake to done. */
export interface Workstream {
  id: string;
  connectionId: string;
  /** The ticket it is about; a ticketless workstream has none. */
  itemKey: string | null;
  repo: string | null;
  title: string;
  /** The Pip session its conversation resumes. */
  pipSession: string | null;
  /** The provider instance that session lives in; absent for one from before instances, which is the default's. */
  pipInstance?: string | null;
  /** Why it is paused, while it is. */
  pausedReason: PauseReason | null;
  /** Pip's own notes, at most 2 KB. */
  notes: string | null;
  createdAt: string;
  closedAt: string | null;
  /** The ticket as it was when the workstream opened; null for a ticketless one. */
  basis: WorkstreamBasis | null;
  /** What agents queued here run on; absent means the Settings default. */
  agentsModel?: ModelChoice | null;
}

/** The fields of a workstream's basis, as `BASIS_SUMMARY`, `BASIS_DESCRIPTION` and `BASIS_STATUS` name them. */
export const BASIS_FIELDS = ["summary", "description", "status"] as const;
export type BasisField = (typeof BASIS_FIELDS)[number];

/** A workstream with the stage its runs give it, their ids (newest first) and short names (`[runId, "R1"]`, oldest first). */
export interface WorkstreamView {
  workstream: Workstream;
  stage: WorkstreamStage;
  runs: string[];
  labels: [string, string][];
  /** The newest finished build that published a pull request a sync hasn't found yet, while no review was queued after it. */
  waitingForPr?: string | null;
  /** Runs and pending drafts on the ticket that are in no workstream, while the workstream is open: the view offers to bring them here (`workstreamsAdopt`), never moves them on its own. As `adoptable` in src-tauri/src/inbox/workstreams.rs. */
  adoptable?: Adoptable | null;
  /** The question Pip asked the person (`ask_person`), while neither answered (a message sent as its answer) nor dismissed. */
  pipAsk?: PipQuestion | null;
}

/** A question Pip asked the person, and when. */
export interface PipQuestion {
  question: string;
  at: string;
  /** The `seq` of its `pip_asked` audit line: what an answer names, since `at` is kept to the second. */
  seq: number;
  /** The run whose question Pip passed on with it (`ask_person`'s `run`); absent for any other question. */
  run?: string | null;
}

/** Who did something recorded in a workstream's audit. */
export type WorkstreamActor = "person" | "pip" | "supervisor" | "run";

/** One line of a workstream's append-only audit. Text is never kept, only its digest or length. */
export interface WorkstreamEvent {
  workstreamId: string;
  seq: number;
  at: string;
  actor: WorkstreamActor;
  /** e.g. `opened`, `closed`, `notes_set`, `agent_started`, `agent_message_queued`, `run_resumed`, `run_stopped`, `run_answered`, `run_retried`, `pip_asked`, `pip_ask_cleared`, `paused`, `resumed`. */
  action: string;
  runId: string | null;
  proposalId: string | null;
  digest: string | null;
  detail: string | null;
}

/** The `workstreams` topic of the `changed` event, when a workstream was opened, closed or changed. */
export interface WorkstreamsChanged {
  connectionId: string;
}

/** The `runs` topic of the `changed` event. */
export interface RunsChanged {
  connectionId: string;
}

/**
 * The `liveText` topic of the `changed` event: what a working run's agent has written of its current block so far,
 * masked. It is never stored. An empty `text` says the block ended: its row, read next, replaces it.
 */
export interface RunText {
  runId: string;
  text: string;
}

/** How the harness beside the app stands (`harness_status`). */
export interface HarnessStatus {
  state: "starting" | "running" | "stopped" | "failed";
  /** The running harness's build. */
  build: string | null;
  /** The build that came with Gossamr. */
  bundledBuild: string | null;
  /** The running harness is another build of the same protocol, so a restart updates it. */
  update: boolean;
  /** What the person should know, already worded for them. */
  message: string | null;
  /** A debug build started with `GOSSAMR_MOCK_SCRIPT`: agents run on that mock script, not on Claude. */
  mock?: boolean;
  /** Agents run on the harness on this server, reached over SSH, not on this Mac. */
  server?: HarnessServer;
}

/** Your own server's harness, as `harness_home` takes it. Mirrors `sidecar::server::Server`. */
export interface HarnessServer {
  /** What `ssh` connects to: a host, user@host, or a name from your SSH config. */
  host: string;
  /** The harness's socket on the server, as `harness serve` prints it. */
  socket: string;
}

export type HarnessAction = "start" | "restart" | "stop";

/** What the person controls about runs. */
export interface AgentSettings {
  maxRuns: number;
  terminal: "terminal" | "iTerm";
  /** Which system notifications about runs to show; a backend that sent none has "workstream". */
  notifications?: NoticeMode;
  /** Who settles a Claude agent's permission prompts first; a backend that sent none has "auto". */
  permissions?: AgentPermissions;
}

/** "auto": Claude Code's auto mode decides which steps are safe and runs them, a push or a reset among them. "ask": you're asked about each step. */
export type AgentPermissions = "auto" | "ask";

/** Who git commits as in `~/Gossamr/agents`, and whether the person's git settings choose that by folder. */
export interface WorkFolderGit {
  /** The address in their global git settings; null when there is none. */
  globalEmail: string | null;
  /** The address git commits with inside the newest clone of each owner; empty until Gossamr has made a clone. */
  owners: { owner: string; commitEmail: string | null }[];
  /** Their git settings choose an address by folder, and no clone in the work folder gets any but the global one. */
  includeIf: boolean;
}

/** Which provider instance and model a piece of work runs on. `model` is an id from `Backend.providerModels`; `effort` is one of low, medium, high, xhigh or max. */
export interface ModelChoice {
  instanceId: string;
  model: string;
  effort?: string;
}

/** A model an instance offers. "default" passes no `--model`. */
export interface ModelOption {
  id: string;
  label: string;
}

/** A row of the harness's provider table, as `provider_kinds` sends it. Mirrors `ProviderKind` in inbox/providers.rs. */
export interface ProviderKind {
  id: string;
  label: string;
  binary: string;
  beta: boolean;
  runsPip: boolean;
  /** A deny ends the agent's turn, so Deny says so. */
  denyEndsTurn: boolean;
  /** Its CLI can resume a session in Terminal, so a run on it can be handed over. */
  resumesInTerminal: boolean;
  signIn: string;
  signOut: string | null;
  /** Claude's `/login`: signed in from inside a session, in the run's own folder. */
  signInInSession: string | null;
  /** Its CLI can say whether a login is signed in. agy can't, so a run is what finds it signed out. */
  checksSignIn: boolean;
  installUrl: string;
  installHint: string;
  /** Null where the CLI has one login and no folder of its own. */
  folder: { variable: string; name: string } | null;
  /** The built-in list, "Default" first. */
  models: ModelOption[];
  /** The end of "Agents run on <instance> …". */
  agents: string;
}

/** A role of a wave, as Settings shows it. Mirrors `WaveRole` in model_choice.rs. `choice` is null for the wave's own login; `problem` says why the role couldn't run where it is set now. */
export interface WaveRole {
  role: string;
  choice: ModelChoice | null;
  problem: string | null;
}

/** What Pip and new agents use when nothing narrower says. A default is `null` after its instance was removed. */
export interface ModelDefaults {
  pip: ModelChoice | null;
  agents: ModelChoice | null;
}

/** System notices for each new thing in Needs you ("workstream", the stored name), or none. */
export type NoticeMode = "workstream" | "off";

/** What a clean-up did: the worktree was removed, or kept for a reason in git's or the harness's own words. */
export type CleanupResult = { type: "removed" } | { type: "refused"; message: string };

/** Which finished runs "Clear finished" archives. `keep` is the runs the page lists in Needs you. */
export interface ClearFilter {
  olderThanDays: number | null;
  states: RunState[];
  keep: string[];
}

/** What a filter selects: the ids, how many per state, and how many it left out and why. */
export interface ClearPreview {
  ids: string[];
  byState: Record<string, number>;
  kept: { draft: number; needsYou: number };
}

/** What deleting an archived run could remove beyond Gossamr's records: its worktree folder, only inside ~/Gossamr/agents. */
export interface WorktreeInfo {
  path: string;
  removable: boolean;
  reason: string | null;
  bytes: number | null;
}

/** Deleted, or Claude refused to remove the worktree (its own words) and nothing was deleted. */
export type DeleteResult = { type: "deleted" } | { type: "refused"; message: string };

/** A comment on a work item, mirroring the domain model. */
export interface WorkComment {
  id: string;
  author: PersonRef;
  body: WorkDoc;
  created: string;
  mentions: PersonRef[];
}

/** The signed-in person across connections. */
export interface WorkIdentity {
  displayName: string;
  accounts: PersonRef[];
}

/** A move open to one item right now, as the tracker offers it. */
export interface WorkMove {
  name: string;
  to: StatusDef;
}

/** How a connection stands, from the last probe of its instance (`src-tauri/src/probe.rs`). */
export type ProbeState = "ready" | "expiresSoon" | "notSignedIn" | "notFound" | "error" | "off";

export interface ProbeSnapshot {
  /** The command line tool the connection signs in through is there. */
  installed: boolean;
  version: string | null;
  state: ProbeState;
  account: string | null;
  /** For GitHub, the login gh has active on the host: the account agents clone and push as. */
  activeLogin: string | null;
  message: string;
  /** What the detail pane says when it needs more than the list's one line. */
  detail: string | null;
  /** The command that fixes it. */
  fix: string | null;
  /** Login variables the shell sets that this provider's own folder overrides. Names only. */
  ignored?: string[];
  /** A word of warning beside the state, as for a Codex version Gossamr was not tested on. */
  warning?: string;
  checkedAt: string;
}

/** A signed-in connection and how its sync is going. */
export interface ConnectionInfo {
  id: string;
  /** The Settings row this connection belongs to: `jira`, `github`, `github_2`. Stays when the account behind it changes. */
  instanceId: string;
  displayName: string;
  enabled: boolean;
  kind: "jira" | "github" | "githubProject" | "mock" | "provider";
  /** Which CLI a provider row runs, by its id in the provider table. Absent on the others. An id the table doesn't have is an entry of config.json this build can't run; its row is off and its `error` says so. */
  driver?: string;
  /** The folder a provider's login is kept in, as typed. Absent when it uses its CLI's own default. */
  configDir?: string;
  /** The site or organisation; for GitHub, the account's login. */
  workspace: string;
  url: string | null;
  /** The person's name on it. */
  account: string;
  lastSyncAt: string | null;
  syncing: boolean;
  error: string | null;
  /** The error is a network failure the next sync retries; it shows on the row but doesn't raise a toast. */
  transient: boolean;
  /** Jira turned down the API token; a new one is the only way this connection syncs. */
  reauth: boolean;
  /** What the last probe found; null until the first one finishes, and for the sample connection. */
  status: ProbeSnapshot | null;
  /** It was turned back on and its first sync hasn't finished, so its waiting drafts can't be approved yet. */
  rechecking: boolean;
  /** Why its drafts can't be approved yet, as for a GitHub Project read without the `project` scope. */
  held?: string;
  /** The field a GitHub Project's columns come from, when you picked one instead of Status. */
  field?: string;
  /** The repositories a GitHub Project's new issue can go in: those its login's GitHub connection watches. */
  repos?: string[];
}

/**
 * What a connection follows, mirroring src-tauri/src/domain/watch.rs: a list of containers. Only watched containers are
 * synced, listed, counted and visible to Pip. Until the person has chosen their list, every container is watched.
 */
export type WatchSource = "manual" | "footprint" | "auto";

/** A catalog this small is watched whole without asking. */
export const AUTO_WATCH_EVERYTHING_MAX = 12;

/** One watched container. */
export interface WatchRow {
  container: ContainerRef;
  pinned: boolean;
  source: WatchSource;
  addedAt: string;
  /** The tracker refused it (deleted, or no access); what is cached stays visible. */
  inaccessible: boolean;
  key: string;
  name: string;
  /** Items of it in the local cache. */
  cachedItems: number;
}

export interface WatchState {
  connectionId: string;
  /** The person has picked their list; until then every container is watched. */
  chosen: boolean;
  /** Nothing is chosen and the catalog is too big to watch whole, so the picker must be shown. */
  needsChoice: boolean;
  /** Containers seen when the catalog was last probed; 13 means "more than 12". */
  catalogSize: number | null;
  watches: WatchRow[];
}

/** One edit to a container's watch; fields left out keep their value. `watched: false` removes it from the list. */
export interface WatchChange {
  containerId: string;
  watched?: boolean;
  pinned?: boolean;
  source?: WatchSource;
}

/**
 * A container in the catalog. For a GitHub repository the key is `owner/name`, the name is the repository's own
 * name and `kind` is the person's permission on it (`admin`, `maintain`, `push`, `triage` or `pull`).
 */
export interface ContainerSummary {
  ref: ContainerRef;
  key: string;
  name: string;
  kind: string | null;
  archived: boolean;
  lastActive: string | null;
  itemHint: number | null;
}

export interface CatalogEntry extends ContainerSummary {
  watched: boolean;
}

export interface CatalogPage {
  containers: CatalogEntry[];
  /** Pass back as the cursor for the next page. */
  next: string | null;
  /** The tracker couldn't be reached; this is what was listed before. */
  offline: boolean;
}

/** How much the person has been involved in one container in the last 90 days. */
export interface Footprint {
  container: ContainerRef;
  key: string;
  name: string;
  assigned: number;
  reported: number;
  watching: number;
  /** Null when the tracker can't count them. */
  commented: number | null;
  mentioned: number | null;
  lastTouch: string | null;
}

/** Open items assigned to the person in a container they don't watch. Suggesting it never watches it. */
export interface Stray {
  container: ContainerRef;
  containerName: string;
  keys: string[];
}

export interface WatchChanged {
  connectionId: string;
}

export interface AssignedElsewhere {
  connectionId: string;
  strays: Stray[];
}

/** One login `gh` holds on github.com. `usable` is false only when GitHub refused its token. */
export interface GhAccount {
  login: string;
  active: boolean;
  usable: boolean;
}

/** The logins `gh` holds. `message` and `fix` say what is missing when the list is empty. */
export interface GhAccounts {
  installed: boolean;
  accounts: GhAccount[];
  message: string | null;
  fix: string | null;
}

// ---- Code hosting (GitHub), mirroring src-tauri/src/domain/code.rs ----

export type CodeChangeKind = "pullRequest" | "branch" | "commit";

/** Only pull requests move through every state. A branch is `open` while it exists; a commit on the default branch is `merged`. */
export type CodeChangeState = "draft" | "open" | "merged" | "closed";

export type CheckState = "none" | "pending" | "passing" | "failing";

export type ReviewState = "none" | "requested" | "approved" | "changesRequested" | "commented";

/** A pull request, a branch or a commit. */
export interface CodeChange {
  connectionId: string;
  /** `pr:acme/webshop#12`, `branch:acme/webshop:ca-208-gateway` or `commit:acme/webshop@<sha>`. */
  externalId: string;
  kind: CodeChangeKind;
  /** `owner/name`. */
  repo: string;
  number: number | null;
  /** A pull request's title, a branch's name, or a commit's first line. */
  title: string;
  /** The head branch of a pull request, the name of a branch, or the branch a commit was read from. */
  headRef: string;
  baseRef: string | null;
  /** The repository a pull request's head branch lives in: another one for a fork. Unknown for older cached rows. */
  headRepo?: string | null;
  state: CodeChangeState;
  mergedAt: string | null;
  createdAt: string | null;
  updatedAt: string;
  author: PersonRef | null;
  reviewers: PersonRef[];
  checks: CheckState;
  review: ReviewState;
  url: string;
  sha: string | null;
  additions: number | null;
  deletions: number | null;
  changedFiles: number | null;
  /** A pull request's description or the rest of a commit message, cut at 2000 characters. */
  body: string;
  /** Work item keys found in the branch, title, body or message. */
  linkedKeys: string[];
}

/** Where in a change a work item's key was found. */
export type LinkSource = "branch" | "title" | "commit" | "body";

/** A work item and the code change that carries it out. Strongest (`confidence`) first. */
export interface DevLink {
  item: ItemRef;
  change: CodeChange;
  provenance: LinkSource;
  /** 0.95 branch, 0.9 title, 0.85 commit message, 0.6 description. */
  confidence: number;
  /** Another site has an item with the same key, so the change may belong to that one instead. */
  ambiguous: boolean;
}

/** A pull request with the files it changes, for review draft hunks. Mirrors `codehost::PullDiff`. */
export interface PullDiff {
  change: CodeChange;
  files: ChangedFile[];
}

export interface ChangedFile {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  /** Cut short at 4000 characters (100,000 for a review draft's diff); absent for binary files and very large diffs. */
  patch: string | null;
  /** `patch` was cut short, so lines past its end aren't shown and can't take a review comment. */
  truncated?: boolean;
}

export interface CommitInfo {
  sha: string;
  message: string;
  author: string | null;
  at: string;
  url: string;
}

export interface ReviewInfo {
  id: string;
  reviewer: PersonRef;
  state: ReviewState;
  at: string | null;
}

export interface PullRequestDetail {
  change: CodeChange;
  files: ChangedFile[];
  /** More files changed than were listed. */
  filesTruncated: boolean;
  /** The latest 30, oldest first. */
  commits: CommitInfo[];
  reviews: ReviewInfo[];
}

/** Names a pull request to read in full. */
export interface CodeRef {
  connectionId: string;
  repo: string;
  number: number;
}

/** The `devLinks` topic of the `changed` event, when a sync or a live search changed which work items are linked to code. */
export interface DevLinksChanged {
  connectionId: string;
}

/** Who merges a wave's pull requests in a repo: you ("person"), or Gossamr when all five landing conditions hold. */
export type LandingMode = "person" | "allFive";

/** A wave: agent-pr-pipeline's wave workflow on plan entries of a repo, up to open pull requests. Pip proposes; only you start one. */
export type WaveState = "proposed" | "declined" | "running" | "interrupted" | "stopped" | "blocked" | "done" | "failed";
export type WaveAction = "start" | "decline" | "resume" | "stop";

export interface Wave {
  id: string;
  connectionId: string;
  workstream: string;
  repo: string;
  plan: string;
  entries: string[];
  /** The branch the wave builds on and opens its pull requests against; null for the repo's default branch. */
  base: string | null;
  /** Why Pip proposed it, in Pip's words. */
  why: string;
  state: WaveState;
  runId: string | null;
  proposedAt: string;
  decidedAt: string | null;
  /** On the harness's workflow host: its prep's run, then its workflow's. Both are null for a wave started as one agent. */
  prep: string | null;
  workflow: string | null;
  /** What the prep chose for the pipeline, once Gossamr checked it: shown before the first build. */
  args: WaveArgs | null;
  /** Why it was refused, failed or stopped. */
  said: string | null;
  /** Steps its host left unfinished, which may have written to GitHub. Resume runs them again. */
  unsure: string[];
  /** Calls that started but its changed workflow no longer asks for. Resume goes on without them. */
  forget: string[];
  /** Whether Resume wave can pick it up: a wave on the host that hasn't ended for good and whose host isn't running. */
  resumable: boolean;
  /** Each call of its prep and its workflow, from their journals, in the order they started. */
  calls: WaveCall[];
  /** How each pull request it made ready landed, in a repo set to "merge when all five hold", or why you merge it. */
  landing: PrLanding[];
}

/** A call of a wave on the host. Mirrors `WaveCall` in domain/wave_host.rs. */
export interface WaveCall {
  /** The prep's or the workflow's run. */
  run: string;
  key: string;
  /** `agent`, or a step that runs no agent. */
  kind: string;
  label: string | null;
  role: string | null;
  /** The provider's label, and the login as Settings names it. */
  provider: string | null;
  login: string | null;
  session: string | null;
  runId: string | null;
  /** Its provider can't hold it to its role's tools. */
  limitsNotEnforced: boolean;
  ended: boolean;
}

/** A pull request a wave made ready: merged by Gossamr, or left to you and why. */
export interface PrLanding {
  /** The plan entry's id. */
  pr: string;
  number: number | null;
  merged: boolean;
  said: string;
  /** The head the wave verified, kept for your own Merge: the only commit it merges at. Null when none was kept. */
  sha: string | null;
  /** The landing condition that didn't hold, when one didn't: what your Merge goes past. */
  blocked: string | null;
}

export interface WaveArgs {
  prs?: { id: string; title: string; branch: string }[];
  checks?: string[];
}

/** A repo's landing settings. Waves wait for you there until `personLandedAt` is set. */
export interface RepoLanding {
  repo: string;
  mode: LandingMode;
  reviewBot: string | null;
  personLandedAt: string | null;
}
