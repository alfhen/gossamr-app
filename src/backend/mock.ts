import { reviewText, SAMPLE_REVIEW_COMMENTS, SAMPLE_REVIEW_SUMMARY } from "./mockReviewDraft";
import PROVIDER_KINDS from "./providerKinds.json";
import WAVE_ROLES from "./waveRoles.json";
import type { ClearFilter, LandingMode, RepoLanding, Wave, WaveAction, WaveState } from "../types";
import { isTauri } from "@tauri-apps/api/core";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import type {
  ChangedFile,
  AssignedElsewhere,
  CacheChanged,
  CatalogPage,
  CodeRef,
  DevLinksChanged,
  FeedQuery,
  Footprint,
  Stray,
  WatchChange,
  WatchChanged,
  WatchState,
  ConnectionInfo,
  Comment,
  Intent,
  EventKind,
  InboxEvent,
  ItemRef,
  Person,
  Proposal,
  ProposalEdit,
  ProposalQuery,
  ProposalsChanged,
  ReviewComment,
  Run,
  RunQuery,
  RunsChanged,
  RunText,
  AgentSettings,
  HarnessAction,
  HarnessServer,
  ModelChoice,
  ModelDefaults,
  WaveRole,
  Snapshot,
  Status,
  Ticket,
  WorkFilter,
  WorkItem,
  WorkstreamUndo,
  WorkstreamsChanged,
} from "../types";
import { stepOf } from "../lib/roles";
import { fold } from "../lib/mentions";
import { nameProblem } from "../lib/connectionName";
import { GH_LOGIN_COMMAND } from "../lib/githubUrl";
import { landingFormProblem } from "../lib/landing";
import { WAVE_BASE_NOT_YET } from "../lib/waveBase";
import { docFromText, docText } from "../lib/docs";
import { ticketBlockText } from "./mockTicket";
import { bodyChange, docFromMarkdown, markdownOf } from "./mockMarkdown";
import { MOCK_CONNECTION, MockConnector, PEOPLE, itemRef } from "./mockConnector";
import { BETA_SITE } from "./mockBetaSite";
import { basisFieldsOf, heldNote, targetOf, workstreamOf } from "../lib/proposals";
import { workstreamConversation, workstreamOfConversation } from "../lib/conversations";
import { assemblePlan } from "./mockPlanSection";
import { withTriageSection } from "./mockTriageSection";
import { MockSupervisor } from "./mockSupervisor";
import { mockCancelTurns, mockCancelWakes, mockPipIdle, mockQueueWake } from "./mockPipQueue";
import { holdMockPip } from "./mockPip";
import { MockProposals } from "./mockProposals";
import { mockPipTurns } from "./mockPipTurns";
import { MockWorkstreams, lastDriftOf, type LastDrift } from "./mockWorkstreams";

/** One Jira account after the first, with its own sample site. */
interface SampleJiraAccount {
  instanceId: string;
  connector: MockConnector;
  status: AuthStatus;
  enabled: boolean;
  problem: JiraProblem | null;
}

export type JiraProblem = "refused" | "offline";

const isSampleJira = (connectionId: string) => /^mock\d*$/.test(connectionId);

/** The connection a draft is for. */
const draftConnection = (p: Proposal): string | null => (p.intent.type === "create" ? p.intent.container.connectionId : p.intent.type === "githubReview" ? p.intent.connectionId : targetOf(p.intent)?.connectionId ?? null);

const dismissKey = (connectionId: string, containerId: string) => `${connectionId}:${containerId}`;

/** Where the sample backend keeps the drafts Pip made in its conversations. */
const KEPT_DRAFTS = "gossamr-mock-pip-drafts";
import { MockRuns, STOPPABLE } from "./mockRuns";
import { MockModels, waveRoleProblem } from "./mockModels";
import { seedDrafts } from "./mockDrafts";
import { exposeMockClock, type MockOptions, type TicketEdit } from "./mockWatch";
import { GITHUB_CONNECTION, GITHUB_LOGIN, MockGithub } from "./mockGithub";
import { isJira } from "../workspace/domains";
import { jiraSnapshot, mockCloudId, mockJiraHost, mockJiraStatus } from "./mockProbes";
import { MockProviders } from "./mockProviders";
import { MockHarness } from "./mockHarness";
import type { Driver } from "../lib/models";
import type { AuthStatus, TokenSignIn } from "./auth";
import type { Backend, ReadScope } from "./types";
import { MockProject } from "./mockProject";

export type { MockOptions };

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();

const P = {
  me: { accountId: "me", name: "Alf Henderson" },
  sam: { accountId: "sam", name: "Sam Holt" },
  mette: { accountId: "mette", name: "Mette Lund" },
  jonas: { accountId: "jonas", name: "Jonas Berg" },
  priya: { accountId: "priya", name: "Priya Nair" },
} satisfies Record<string, Person>;

/** People who aren't on any sample ticket, so mention search has something to find. */
const EXTRA_PEOPLE: Person[] = [
  { accountId: "lars", name: "Lars Møller" },
  { accountId: "soren", name: "Søren Ødegård" },
  { accountId: "ida", name: "Ida Kjær" },
];

const S = {
  todo: { name: "To Do", category: "new" },
  prog: { name: "In Progress", category: "indeterminate" },
  review: { name: "In Review", category: "indeterminate" },
  blocked: { name: "Blocked", category: "indeterminate" },
  done: { name: "Done", category: "done" },
} satisfies Record<string, Status>;

let seq = 1000;
const id = () => String(++seq);
const comment = (author: Person, minutesAgo: number, body: string): Comment => ({
  id: id(),
  author,
  created: ago(minutesAgo),
  body,
});

function ticket(t: Partial<Ticket> & Pick<Ticket, "key" | "summary" | "type" | "status">): Ticket {
  return {
    priority: "Medium",
    assignee: null,
    reporter: null,
    parent: null,
    description: "",
    comments: [],
    changes: [],
    subtasks: [],
    children: [],
    dueDate: null,
    sprint: null,
    url: `https://example.atlassian.net/browse/${t.key}`,
    updated: ago(60 * 24),
    ...t,
  };
}

function sampleSnapshot(): Snapshot {
  const epic = { key: "CA-400", summary: "Campaign translation pipeline" };
  const tickets: Ticket[] = [
    ticket({
      ...epic,
      type: "Epic",
      status: S.prog,
      priority: "High",
      assignee: P.mette,
      reporter: P.mette,
      dueDate: "2026-10-17",
      description:
        "Translate and roll out campaigns to every store automatically, with a human approval step before anything is sent.",
      children: ["CA-405", "CA-409", "CA-412", "CA-418", "CA-420", "CA-421"],
      comments: [comment(P.mette, 60 * 50, "@Alf can you confirm the 17 Oct go-live works for the CRM side?")],
      changes: [{ field: "Due date", from: "10 Oct", to: "17 Oct", author: P.mette, at: ago(180) }],
      updated: ago(180),
    }),
    ticket({
      key: "CA-412",
      summary: "Split translation rollout into parallel workers",
      type: "Story",
      status: S.prog,
      priority: "High",
      assignee: P.me,
      reporter: P.mette,
      parent: epic,
      sprint: "CRM 41",
      description:
        "Large campaigns take over an hour to roll out because translations run one language at a time. Run languages in parallel workers so a 12-language campaign finishes in under 15 minutes.",
      subtasks: [
        { key: "CA-413", summary: "Worker pool config in Horizon", done: true },
        { key: "CA-414", summary: "Fan-out job per language", done: true },
      ],
      comments: [
        comment(P.jonas, 60 * 48, "Horizon has room for 8 more workers on the queue box."),
        comment(P.me, 60 * 20, "Parallel workers are in. 12 languages now take 11 minutes on staging."),
        comment(P.mette, 22, "Can we cap concurrency per store? The DKK account is small and I don't want it hitting limits."),
      ],
      changes: [{ field: "Sprint", from: "CRM 40", to: "CRM 41", author: P.mette, at: ago(25) }],
      updated: ago(22),
    }),
    ticket({
      key: "CA-418",
      summary: "Retry translation batches when Klaviyo rate-limits us",
      type: "Story",
      status: S.blocked,
      priority: "High",
      assignee: P.sam,
      reporter: P.me,
      parent: epic,
      sprint: "CRM 41",
      description:
        "Overnight rollouts fail when Klaviyo returns 429. Batches should back off and retry instead of failing the whole campaign.\n\nDone when a 429 on one batch never fails the rollout, and retries show up in the rollout status.",
      comments: [comment(P.sam, 4, "@Alf do we know the per-account rate limit on the euro store? Batches keep failing around 02:00.")],
      changes: [{ field: "Status", from: "In Progress", to: "Blocked", author: P.sam, at: ago(5) }],
      updated: ago(4),
    }),
    ticket({
      key: "CA-420",
      summary: "Rollout status shows stale state after a retry",
      type: "Bug",
      status: S.review,
      priority: "High",
      assignee: P.jonas,
      reporter: P.me,
      parent: epic,
      sprint: "CRM 41",
      description: "After a batch is retried, the rollout status endpoint keeps reporting the failed state until the next full refresh.",
      descriptionDoc: {
        type: "doc",
        content: [
          {
            type: "paragraph",
            content: [
              { type: "text", text: "After a batch is retried, " },
              { type: "text", text: "GET /rollouts/:id/status", marks: [{ type: "code" }] },
              { type: "text", text: " keeps reporting the " },
              { type: "text", text: "failed", marks: [{ type: "strong" }] },
              { type: "text", text: " state until the next full refresh. The status is read from a cached row:" },
            ],
          },
          {
            type: "codeBlock",
            attrs: { language: "php" },
            content: [{ type: "text", text: "$status = Rollout::query()\n    ->where('id', $id)\n    ->remember(300)\n    ->value('status');" }],
          },
          {
            type: "bulletList",
            content: [
              { type: "listItem", content: [{ type: "paragraph", content: [{ type: "text", text: "Retry the batch from the dashboard" }] }] },
              { type: "listItem", content: [{ type: "paragraph", content: [{ type: "text", text: "Status stays failed for up to 5 minutes" }] }] },
            ],
          },
          {
            type: "panel",
            attrs: { panelType: "warning" },
            content: [{ type: "paragraph", content: [{ type: "text", text: "Customers see this as a failed send and retry again." }] }],
          },
        ],
      },
      comments: [
        comment(P.me, 60 * 70, "Repro: retry batch 7 on the euro store and the status stays failed for about 5 minutes."),
        comment(P.jonas, 60 * 20, "Pushed a fix: retries now re-read state before reporting. PR is up."),
        comment(P.sam, 38, "Looks good. One question on the retry backoff: is 30s enough for the euro store?"),
      ],
      changes: [{ field: "Status", from: "In Progress", to: "In Review", author: P.jonas, at: ago(60) }],
      updated: ago(60),
    }),
    ticket({
      key: "CA-405",
      summary: "Alert when a rollout stalls for more than an hour",
      type: "Story",
      status: S.prog,
      assignee: P.me,
      reporter: P.mette,
      parent: epic,
      sprint: "CRM 41",
      description: "Post to #crm-alerts when a rollout makes no progress for an hour.",
      updated: ago(60 * 24 * 5),
    }),
    ticket({
      key: "CE-690",
      summary: "Update cookie banner copy for the NO store",
      type: "Task",
      status: S.todo,
      priority: "Low",
      assignee: P.me,
      reporter: P.priya,
      sprint: "CE 16",
      description: "Legal sent new wording for the Norwegian cookie banner.",
      comments: [comment(P.priya, 60 * 24 * 12, "@Alf legal is asking when this can go out, any update?")],
      updated: ago(60 * 24 * 12),
    }),
    ticket({
      key: "CA-409",
      summary: "Per-store translation settings",
      type: "Story",
      status: S.done,
      assignee: P.me,
      reporter: P.mette,
      parent: epic,
      sprint: "CRM 41",
      description: "Let each store choose which languages it rolls out.",
      resolved: ago(60 * 72),
      updated: ago(60 * 72),
    }),
    ticket({
      key: "CA-421",
      summary: "Dashboard for translation throughput",
      type: "Story",
      status: S.todo,
      priority: "Low",
      reporter: P.mette,
      parent: epic,
      sprint: "Backlog",
      description: "Show languages per hour, failures and retries per store.",
      assignee: P.me,
      updated: ago(60 * 24 * 7 + 60),
    }),
    ticket({
      key: "CE-731",
      summary: "Match app block copy with the web version",
      type: "Story",
      status: S.todo,
      assignee: P.me,
      reporter: P.priya,
      sprint: "CE 18",
      description: "Several app blocks still use old copy. Align the text with the web blocks listed in the content sheet.",
      comments: [comment(P.priya, 110, "Copy sheet is in the description. The checkout blocks matter most.")],
      changes: [{ field: "Assignee", from: "Unassigned", to: "Alf Henderson", author: P.priya, at: ago(120) }],
      updated: ago(120),
    }),
    ticket({
      key: "CE-705",
      summary: "Broken footer links on the DE store",
      type: "Bug",
      status: S.done,
      priority: "Low",
      assignee: P.priya,
      reporter: P.me,
      sprint: "CE 17",
      description: "Three footer links on the DE store return 404.",
      changes: [{ field: "Status", from: "In Review", to: "Done", author: P.priya, at: ago(60 * 26) }],
      updated: ago(60 * 26),
    }),
  ];

  const ev = (kind: EventKind, ticketKey: string, actor: Person, minutesAgo: number, text: string, unread: boolean): InboxEvent => ({
    id: id(),
    kind,
    ticketKey,
    actor,
    at: ago(minutesAgo),
    text,
    unread,
    doneAt: null,
    snoozedUntil: null,
  });

  return {
    me: P.me,
    site: "example.atlassian.net",
    tickets: Object.fromEntries(tickets.map((t) => [t.key, t])),
    events: [
      ev("mention", "CA-418", P.sam, 4, "@Alf do we know the per-account rate limit on the euro store? Batches keep failing around 02:00.", true),
      ev("comment", "CA-412", P.mette, 22, "Can we cap concurrency per store? The DKK account is small and I don't want it hitting limits.", true),
      ev("status", "CA-420", P.jonas, 60, "In Progress → In Review", true),
      ev("assigned", "CE-731", P.priya, 120, "Assigned to you", true),
      ev("field", "CA-400", P.mette, 180, "Due date 10 Oct → 17 Oct", false),
      ev("status", "CE-705", P.priya, 60 * 26, "In Review → Done", false),
      ev("comment", "CA-420", P.jonas, 60 * 20, "Pushed a fix: retries now re-read state before reporting. PR is up.", false),
      ev("comment", "CA-420", P.sam, 38, "Looks good. One question on the retry backoff: is 30s enough for the euro store?", true),
      ev("field", "CA-420", P.jonas, 52, "Priority Medium → High", true),
      ev("comment", "CE-731", P.priya, 110, "Copy sheet is in the description. The checkout blocks matter most.", true),
      { ...ev("mention", "CE-690", P.priya, 60 * 24 * 12, "@Alf legal is asking when this can go out, any update?", false), doneAt: ago(60 * 24 * 11) },
      { ...ev("mention", "CA-400", P.mette, 60 * 50, "@Alf can you confirm the 17 Oct go-live works for the CRM side?", false), doneAt: ago(60 * 49) },
    ],
    watching: ["CA-418", "CA-420", "CE-705", "CA-400"],
    lastSyncAt: new Date().toISOString(),
  };
}

const SIMULATED: [EventKind, string, keyof typeof P, string][] = [
  ["mention", "CE-731", "priya", "@Alf the design is final. The copy sheet is linked in the description, can you start this week?"],
  ["comment", "CA-420", "jonas", "Checks are green. Could you review when you have 10 minutes?"],
];

/** In-memory backend with sample data, used for `pnpm dev` in a browser and until a Jira site is connected. */
/** As `WAVE_ENDED` in wave_host.rs. */
const MOCK_WAVE_ENDED = "This wave's workflow ended. Ask Pip for a new wave for what is left.";

export class MockBackend implements Backend {
  readonly kind = "mock" as const;
  private snap = sampleSnapshot();
  private listeners = new Set<() => void>();
  private cacheListeners = new Set<(c: CacheChanged) => void>();
  private simulated = 0;

  /** The multi-project tracker behind the cache reads. */
  private primary: MockConnector;
  private readonly options: MockOptions;

  /** The first Jira connection's sample site. */
  get connector(): MockConnector {
    return this.primary;
  }

  private jiraToken: MockOptions["jiraToken"];
  private jiraAccount: AuthStatus;
  private jiraEnabled = true;
  /** GitHub alone: the sample Jira site is gone, so only GitHub and the projects added show. */
  private githubOnly = false;
  /** The Jira accounts after the first, in the order they were added; `?jira=2` starts with one. */
  private readonly accounts: SampleJiraAccount[] = [];
  private nextJira = 2;

  /** The sample GitHub connection: signed out until a sign-in command runs, unless `githubRepos` is set. */
  readonly github: MockGithub;

  /** `options.catalogSize` sets how many projects there are to choose from; the default is the four sample ones. */
  constructor(options: MockOptions = {}) {
    this.options = options;
    this.primary = new MockConnector(Date.now(), (c) => this.cacheListeners.forEach((l) => l(c)), options);
    this.watchOn(this.primary);
    this.github = new MockGithub(options.githubRepos ?? 14, Date.now(), options.githubRepos !== undefined, options.reviewAccess === "none" ? "none" : "sample");
    this.jiraToken = options.jiraToken;
    const several = options.jira === 2;
    this.jiraAccount = options.jiraToken || several ? mockJiraStatus("acme.atlassian.net", "alf@acme.com", "2027-10-30") : { site: null, me: null, email: null, expiresOn: null };
    if (several) this.addAccount(mockJiraStatus("beta.atlassian.net", "alf@beta.example", "2027-10-30"), true);
    if (options.githubOnly) this.useGithubOnly();
    if (options.githubProbe) this.github.setProbe(options.githubProbe);
    if (options.claudeProbe) this.providers.setDefaultProbe(options.claudeProbe);
    this.github.holdRecheck = options.githubRecheck === "hold";
    this.github.onProbeChanged = () => this.connectionsListeners.forEach((l) => l());
    this.runs = new MockRuns(this.proposals, options.runs);
    this.workstreams = new MockWorkstreams(
      () => this.runs.list(),
      (ref) => this.connectorFor(ref.connectionId)?.item(ref)?.title ?? null,
    );
    this.runs.workstreams = this.workstreams;
    this.runs.providers = this.providers;
    // Codex runs need their instance: a ready Codex whose version the harness was not tested on.
    if (options.runs?.seed === "codex") Object.assign(this.providers.add("codex", "Codex"), { probe: "ready", version: "0.180.0" });
    // Gemini runs need theirs: one login, your usual setup.
    if (options.runs?.seed === "gemini") Object.assign(this.providers.add("gemini", "Gemini"), { probe: "ready" });
    this.runs.choiceFor = (workstream) => (workstream ? this.workstreams.get(workstream)?.workstream.agentsModel : null) ?? this.models.get().agents;
    // A draft made, approved or skipped in a workstream goes in its audit, by whoever did it.
    this.proposals.hasConnection = (id) => this.connectorFor(id) !== undefined || this.projects.has(id);
    this.proposals.runRole = (id) => this.runs.get(id)?.spec.role ?? null;
    this.proposals.audit = (p, actor, action, detail, workstream) => void this.workstreams.record(workstream ?? workstreamOf(p), actor, action, { proposalId: p.id, ...(detail ? { detail } : {}) });
    this.workstreams.pendingDrafts = () => this.proposals.list({ states: ["pending"] });
    this.workstreams.moveRun = (id, workstream) => this.runs.setWorkstream(id, workstream);
    this.workstreams.moveDraft = (id, workstream) => this.proposals.setWorkstream(id, workstream);
    // A run that moved on may have moved its workstream's stage on.
    this.runs.onChanged(() => this.workstreams.changed());
    this.runs.ticketText = (ref) => {
      const c = this.connectorFor(ref.connectionId);
      const w = c?.item(ref);
      if (!c || !w) return null;
      return ticketBlockText({ item: w, comments: c.comments(ref), people: c.people, titleOf: (r) => c.item(r)?.title ?? null, code: this.github.code.devLinks(ref) });
    };
    this.runs.ticketDoc = (ref) => this.connectorFor(ref.connectionId)?.item(ref)?.body ?? null;
    // The sample Pip drafts from a finished report when the sample asks it to. The app does not: a real run waits for Pip.
    const sampleDrafts = typeof options.runs === "object" && !!options.runs?.planDescription;
    if (sampleDrafts) {
      this.runs.onFinished = (run) => this.draftFinished(run);
      for (const run of this.runs.list()) if (run.state === "done" && stepOf(run.spec.role) === "plan") this.draftFinished(run, false);
    }
    this.runs.pullRequest = (repo, number) => this.github.code.change(repo, number);
    this.runs.pullFiles = (repo, number) => this.github.code.pullFiles(repo, number);
    this.runs.codeConnectionFor = (repo) => (this.github.isWatched(repo) ? GITHUB_CONNECTION : null);
    // A draft pull request a build opened turns up on the code host, which ends its workstream's wait for it.
    this.runs.onPullRequest = (change) => this.github.code.addPullRequest(change);
    this.workstreams.prOf = (runId) => this.runs.pullRequestOf(runId);
    this.workstreams.ticketOf = (key) => this.connector.item(itemRef(key));
    // GitHub alone keeps a workstream with no ticket in GitHub's scope until a project is added, as the desktop does.
    this.workstreams.homeConnection = () => (this.githubOnly ? ([...this.projects.values()].find((p) => p.enabled)?.connectionId ?? GITHUB_CONNECTION) : MOCK_CONNECTION);
    if (options.waves === "landing") this.waves = [landedWave(this.workstreams.open(null, "Release 2").id)];
    // What the person just wrote is the workstream's basis now, so the supervisor doesn't take an approved write for a change.
    this.proposals.onWritten = (p) => {
      const ws = workstreamOf(p);
      if (ws) this.workstreams.rebase(ws, basisFieldsOf(p.intent));
    };
    this.supervisor = new MockSupervisor({
      runs: this.runs,
      workstreams: this.workstreams,
      proposals: this.proposals,
      wake: (ws, facts) => void mockQueueWake(ws, facts, this, options.pipPace),
      cancelWakes: mockCancelWakes,
    });
    exposeMockClock({
      draftReview: (runId, reviewedSha, summary, comments) => { this.draftReview(runId, reviewedSha, summary, comments); },
      runs: this.runs,
      workstreams: this.workstreams,
      proposals: this.proposals,
      pip: { hold: holdMockPip, idle: mockPipIdle },
      tickets: { edit: (item, change) => this.editTicket(item, change) },
      jira: { fail: (instanceId, problem) => this.failJira(instanceId, problem) },
      harness: { reach: () => this.harness.reach() },
      terminals: this.terminals,
      providers: { addClaude: (name, folder, state) => { this.providers.add("claude", name, folder).probe = state; this.connectionsListeners.forEach((l) => l()); } },
      revealedFolders: this.revealedFolders,
      github: { probe: (state) => this.github.setProbe(state), refuseToken: () => this.github.refuseToken(), writes: this.github.writes, movePullHead: (repo, number) => this.movePullHead(repo, number), tried: () => this.github.tried, loseNextAnswer: (kept) => this.github.loseNextAnswer(kept), finishRecheck: () => this.github.finishRecheck() },
    });
    // Drafts Pip made in a conversation live as long as the conversation does, as both live in the app's database.
    this.proposals.keep(KEPT_DRAFTS, (p) => p.origin.type === "chat" && mockPipTurns.has(p.origin.requestId));
  }

  private readonly connectionsListeners = new Set<() => void>();

  /** Drafts live in memory; `proposals.draft` stands in for the assistant. */
  readonly proposals = new MockProposals(async (intent, already) => {
    if (this.applyToConnector(intent, already)) return this.appliedToConnector;
    const project = this.projectOf(intent);
    if (project) {
      const made = project.apply(intent);
      this.cacheListeners.forEach((l) => l({ connectionId: project.connectionId }));
      return made;
    }
    switch (intent.type) {
      case "comment":
        await this.comment(intent.item.key, docText(intent.body));
        return [];
      case "transition": {
        const to = Object.keys(S).find((k) => k === intent.to || S[k as keyof typeof S].name === intent.to);
        await this.transition(intent.item.key, `${intent.item.key}:${to}`);
        return [];
      }
      case "subtasks": {
        const rest = intent.summaries.slice(already.length);
        const { created } = await this.createSubtasks(intent.parent.key, rest);
        return created.map((key) => ({ connectionId: "mock", externalId: key, key }));
      }
      case "create":
        return [this.writableConnector(intent.container.connectionId).createItem(intent.container, intent.fields)];
      default:
        throw new Error("the sample data can't apply that");
    }
  });

  /** Scripted agent runs, with `advance()` as their clock. */
  readonly runs: MockRuns;

  /** Wakes the scripted Pip in managed workstreams and starts their routine steps, on every change rather than a timer. */
  readonly supervisor: MockSupervisor;

  /** Workstreams, kept in this browser; their stages follow `runs`. */
  readonly workstreams: MockWorkstreams;

  async workstreamsOpen(item: ItemRef | null, title?: string) {
    return this.workstreams.open(item, title ?? null);
  }

  async workstreamsSetModel(id: string, choice: ModelChoice | null) {
    if (choice) this.models.checkAgents(choice);
    return this.workstreams.setModel(id, choice);
  }

  /** The connections whose workstreams are listed, as `Core::scopes` reads them: the trackers, then each GitHub account. */
  private get scopeIds(): Set<string> {
    const trackers = [...(this.githubOnly ? [] : [MOCK_CONNECTION]), ...this.accounts.map((a) => a.connector.connectionId), ...this.projects.keys()];
    return new Set([...trackers, ...(this.github.connected ? [GITHUB_CONNECTION] : [])]);
  }

  async workstreamsList(includeClosed = false) {
    const ids = this.scopeIds;
    return this.workstreams.list(includeClosed).filter((v) => ids.has(v.workstream.connectionId));
  }

  async workstreamsClose(id: string) {
    const closed = this.workstreams.close(id);
    mockCancelTurns((c) => c === workstreamConversation(id));
    return closed;
  }

  async workstreamsReopen(id: string) {
    return this.workstreams.reopen(id);
  }

  async workstreamsAdopt(id: string) {
    return this.workstreams.adopt(id);
  }

  async workstreamsEvents(id: string) {
    return this.workstreams.events(id);
  }

  /** Pauses a workstream and stops Pip's turns in its conversation, as `workstreams_set_state` with `pause` does; its runs carry on. */
  async workstreamsPause(id: string) {
    const paused = this.workstreams.pause(id, "person", "person");
    mockCancelTurns((c) => c === workstreamConversation(id));
    return paused;
  }

  async workstreamsResume(id: string) {
    return this.workstreams.resume(id);
  }

  async workstreamsDismissAsk(id: string) {
    return this.workstreams.clearAsk(id, "dismissed");
  }

  async workstreamsUndo(id: string, undo: WorkstreamUndo) {
    return this.workstreams.undo(id, undo);
  }

  /** Pauses the workstream, then stops each of its runs that can be stopped, as `stop_workstream` does. */
  async workstreamsStop(id: string) {
    const ws = this.workstreams.pause(id, "person", "person");
    mockCancelTurns((c) => c === workstreamConversation(id));
    const tally = { stopped: 0, failed: 0 };
    for (const run of this.runs.list().filter((r) => r.spec.workstream === ws.id && STOPPABLE.includes(r.state))) {
      try {
        this.runs.stop(run.id);
        tally.stopped += 1;
      } catch {
        tally.failed += 1;
      }
    }
    return tally;
  }

  onWorkstreamsChanged(listener: (c: WorkstreamsChanged) => void) {
    return this.workstreams.onChanged(listener);
  }

  /** The workstream whose conversation the question `requestId` was asked in, as the app reads it from the turn. */
  private workstreamOfRequest(requestId: string): string | null {
    return workstreamOfConversation(mockPipTurns.conversationOf(requestId));
  }

  /** The workstream a draft Pip makes while answering `requestId` belongs to: the conversation's, unless the draft is about another ticket than the workstream's, as `propose` decides. */
  private workstreamOfDraft(requestId: string, intent: Intent): string | null {
    const ws = this.workstreamOfRequest(requestId);
    const target = targetOf(intent);
    if (!ws || !target) return ws;
    return this.workstreams.get(ws)?.workstream.itemKey === target.key ? ws : null;
  }

  runsList(query?: RunQuery) {
    return Promise.resolve(this.runs.list(query));
  }

  async runsStop(id: string) {
    return this.runs.stop(id);
  }

  async runsSetModel(id: string, choice: ModelChoice) {
    this.models.checkAgents(choice);
    return this.runs.setModel(id, choice);
  }

  async runsAnswer(id: string, text: string, options?: { tookBack?: boolean }) {
    return this.runs.answer(id, text, "person", !!options?.tookBack);
  }

  async runsAnswerPermission(id: string, request: string, decision: "allow" | "deny"): Promise<Run> {
    return this.runs.answerPermission(id, request, decision);
  }

  async runsStopAll() {
    return this.runs.stopAll();
  }

  async runsAttach(id: string) {
    this.runs.attach(id);
  }

  async runsTakeOver(id: string) {
    this.runs.attach(id, true);
  }

  async runsResumeCommand(id: string) {
    return this.runs.resumeCommand(id);
  }

  async runsTakeBack(id: string) {
    return this.runs.takeBack(id);
  }

  async runsSignIn(id: string) {
    this.runs.signIn(id);
  }

  async runsOutcome(id: string) {
    return this.runs.outcome(id);
  }

  async runsEvents(id: string) {
    return this.runs.events(id);
  }

  async runsStartNow(id: string) {
    return this.runs.startNow(id);
  }

  async runsKeepRunning() {
    return this.runs.keepRunning();
  }

  async revealPath(path: string) {
    if (isTauri()) await revealItemInDir(path);
  }

  async runsRevealWorkFolder() {
    this.runs.workFolderReveals += 1;
  }

  async runsSettings() {
    return this.runs.settings();
  }

  async runsWorkFolderGit() {
    return this.runs.workFolderGit();
  }

  async setNeedsBadge(_count: number) {}

  async reduceTransparency() {
    return false;
  }

  onConnectionsChanged(listener: () => void) {
    this.connectionsListeners.add(listener);
    return () => void this.connectionsListeners.delete(listener);
  }

  onDisplayChanged(_listener: () => void) {
    return () => {};
  }

  async runsSetSettings(settings: AgentSettings) {
    return this.runs.setSettings(settings);
  }

  async runsCleanup(id: string) {
    return this.runs.cleanup(id);
  }

  async runsArchive(ids: string[]) {
    return this.runs.archive(ids);
  }

  async runsRestore(id: string) {
    this.runs.restore(id);
  }

  async runsClearPreview(filter: ClearFilter) {
    return this.runs.clearPreview(filter);
  }

  async runsClear(filter: ClearFilter) {
    return this.runs.archive(this.runs.clearPreview(filter).ids);
  }

  async runsWorktreeInfo(id: string) {
    return this.runs.worktreeInfo(id);
  }

  async runsDelete(id: string, removeWorktree: boolean) {
    return this.runs.deleteArchived(id, removeWorktree);
  }

  async runsRetryLaunch(id: string) {
    return this.runs.retryLaunch(id);
  }

  onRunsChanged(listener: (c: RunsChanged) => void) {
    return this.runs.onChanged(listener);
  }

  onRunText(listener: (live: RunText) => void) {
    return this.runs.onText(listener);
  }

  onOpenRun(listener: (runId: string) => void) {
    return this.runs.onOpen(listener);
  }

  proposalsList(query?: ProposalQuery): Promise<Proposal[]> {
    return Promise.resolve(this.proposals.list(query));
  }

  /** The project a draft writes to, for a draft on one of its items or a new item in it. */
  private projectOf(intent: Intent) {
    return this.projects.get(intent.type === "create" ? intent.container.connectionId : (targetOf(intent)?.connectionId ?? ""));
  }

  proposalsCreate(intent: Intent, label: string | null = null) {
    const refused = this.projectOf(intent)?.refusal(intent);
    if (refused) return Promise.reject(new Error(refused));
    return this.proposals.create(intent, label);
  }

  /** Stores a draft the way the assistant would, for the scripted Pip. */
  async pipDraft(intent: Intent, label: string | null, requestId: string) {
    const refused = this.projectOf(intent)?.refusal(intent);
    if (refused) throw new Error(refused);
    return this.proposals.draft(intent, label, requestId, this.workstreamOfDraft(requestId, intent));
  }

  /** Drafts a text edit the way propose_description_edit does: against the ticket as it reads now, with a sample revision. */
  async pipRewrite(item: ItemRef, part: "title" | "description", requestId: string) {
    const now = this.connectorFor(item.connectionId)?.item(item);
    if (!now) throw new Error(`${item.key} isn't in the sample data`);
    const from = markdownOf(now.body);
    const scope = "## Scope\n- In: what this ticket describes\n- Out: anything it doesn't name";
    const intent: Intent =
      part === "title"
        ? { type: "rewrite", item, title: { from: now.title, to: `${now.title} (scoped)` }, body: null, flattened: [] }
        : { type: "rewrite", item, title: null, body: bodyChange(now.body, from ? `${from}\n\n${scope}` : scope), flattened: [] };
    return this.proposals.draft(intent, null, requestId, this.workstreamOfDraft(requestId, intent));
  }

  pipRuns() {
    return this.runs.list();
  }

  pipConnectionOn(id: string) {
    return this.connectorFor(id) !== undefined;
  }

  pipDrafts() {
    return this.proposals.list({ states: ["pending"] });
  }

  /**
   * What the sample Pip leaves when `run` finishes: a plan or a thin triage updates the description, a review leaves
   * the sample review, and the For Jira note becomes a comment. `comment` is false for a plan already finished in the
   * sample, which leaves only its description.
   */
  private draftFinished(run: Run, comment = true) {
    if (!run.item) return;
    const step = stepOf(run.spec.role);
    const result = run.result ?? "";
    if (step === "plan") this.draftPlan(run);
    else if (step === "triage" && result.includes("Ready to plan: no")) {
      this.draftTriage(run, result);
      comment = false;
    } else if (step === "review") this.draftSampleReview(run);
    if (comment) this.draftNote(run, result);
  }

  private leftBy(run: Run) {
    return { type: "run" as const, runId: run.id, shortId: run.shortId ?? null, workstream: run.spec.workstream ?? null };
  }

  private keep(intent: Intent, run: Run) {
    const already = this.proposals.list({ states: ["pending"] }).some((p) => p.origin.type === "run" && p.origin.runId === run.id && p.intent.type === intent.type);
    if (already) return;
    try {
      this.proposals.fromRun(intent, run.shortId ? `From agent run ${run.shortId}` : "From an agent run", this.leftBy(run));
    } catch {
      // The description already reads as this plan, so there is nothing to update.
    }
  }

  private draftPlan(run: Run) {
    const body = run.item ? this.connectorFor(run.item.connectionId)?.item(run.item)?.body : null;
    if (!body) return;
    const made = assemblePlan(run, body, docFromMarkdown);
    if ("problem" in made || markdownOf(made.to) === markdownOf(body)) return;
    this.keep({ type: "rewrite", item: run.item!, title: null, body: bodyChange(body, markdownOf(made.to)), flattened: [] }, run);
  }

  private draftTriage(run: Run, result: string) {
    const body = run.item ? this.connectorFor(run.item.connectionId)?.item(run.item)?.body : null;
    if (!body) return;
    const note = result.split("\nFor Jira:\n")[1]?.trim() ?? "";
    const questions = (result.split("Open questions:\n")[1]?.split(/\n\n/)[0] ?? "").split("\n").filter((line) => line.startsWith("- ")).map((line) => line.slice(2).trim());
    const to = withTriageSection(body, note, questions);
    if (markdownOf(to) === markdownOf(body)) return;
    this.keep({ type: "rewrite", item: run.item!, title: null, body: bodyChange(body, markdownOf(to)), flattened: [] }, run);
  }

  private draftSampleReview(run: Run) {
    const { repo, pr, prSha } = run.spec;
    if (!run.item || !pr || !prSha || !this.github.isWatched(repo)) return;
    const files = this.github.code.change(repo, pr)?.sha === prSha ? this.github.code.pullFiles(repo, pr) : null;
    const text = reviewText(SAMPLE_REVIEW_SUMMARY, SAMPLE_REVIEW_COMMENTS, files);
    this.keep({ type: "githubReview", connectionId: GITHUB_CONNECTION, item: run.item, runId: run.id, repo, number: pr, commitSha: prSha, ...text }, run);
  }

  private draftNote(run: Run, result: string) {
    const note = result.split("\nFor Jira:\n")[1]?.trim();
    if (!note || !run.item) return;
    this.keep({ type: "comment", item: run.item, body: docFromText(note) }, run);
  }

  /** Revises a draft the way `revise_proposal` does, from the conversation `requestId` was asked in: a draft of a workstream only from that workstream's. */
  draftReview(runId: string, reviewedSha: string, summary: string, comments: ReviewComment[]) {
    const run = this.runs.get(runId);
    if (!run) throw new Error("that run no longer exists");
    if (!reviewedSha.trim() || !summary.trim()) throw new Error("a review needs its reviewed commit and summary");
    const { repo, pr } = run.spec;
    if (!pr || !this.github.isWatched(repo)) throw new Error("the review needs a watched pull request");
    const files = this.github.code.change(repo, pr)?.sha === reviewedSha ? this.github.code.pullFiles(repo, pr) : null;
    const text = reviewText(summary, comments, files);
    return this.proposals.draft({ type: "githubReview", connectionId: GITHUB_CONNECTION, item: run.item, runId, repo, number: pr, commitSha: reviewedSha, ...text }, "Review from Pip", undefined, run.spec.workstream ?? undefined);
  }

  async pipRevise(id: string, change: string | { body?: string; title?: string; description?: string; summaries?: string[]; comments?: ReviewComment[] }, requestId?: string) {
    const draft = this.proposals.get(id);
    // A review draft's new comments are checked against the pull request's diff at the commit reviewed, which only this
    // backend can read, and only while that commit is still the head, as `Core::diff_at`.
    const files = draft?.intent.type === "githubReview" ? this.reviewedFiles(draft.intent) : null;
    return this.proposals.pipRevise(id, change, requestId ? this.workstreamOfRequest(requestId) : null, files);
  }

  private reviewedFiles(review: Extract<Intent, { type: "githubReview" }>): ChangedFile[] | { unreadable: string } | null {
    if (this.github.offName) return { unreadable: `${this.github.offName} is off, so ${review.repo} isn't read.` };
    if (!this.github.isWatched(review.repo)) return { unreadable: `${review.repo} isn't one of the repositories you watch, so it isn't read.` };
    if (this.github.code.change(review.repo, review.number)?.sha !== review.commitSha) return { unreadable: `the pull request has moved on from ${review.commitSha.slice(0, 8)} since the review read it` };
    return this.github.code.pullFiles(review.repo, review.number);
  }

  pipWorkstreamItem(id: string): ItemRef | null {
    const key = this.workstreams.get(id)?.workstream.itemKey;
    return key ? itemRef(key) : null;
  }

  /** The last time workstream `id`'s ticket changed in Jira, until a wake after the one that follows it: Pip is told once. */
  pipWorkstreamDrift(id: string): LastDrift | null {
    if (!this.workstreams.get(id)) return null;
    const events = this.workstreams.events(id);
    const drift = lastDriftOf(events);
    if (!drift) return null;
    // One wake turn's lines share their time; the turn asking now has written its own already.
    const turns = new Set(events.filter((e) => e.actor === "supervisor" && e.action === "wake" && e.at >= drift.at).map((e) => e.at));
    return turns.size <= 1 ? drift : null;
  }

  pipOpenWorkstream(item: ItemRef | null, title: string) {
    return this.workstreams.open(item, item ? null : title, "pip").id;
  }

  pipStartAgent(workstream: string, role: string, brief: string | null, repo: string | null, pr: number | null, requestId: string) {
    return this.runs.pipStart({ workstream, role, brief, repo, pr, item: this.pipWorkstreamItem(workstream) }, requestId);
  }

  pipPullRequestOf(runId: string) {
    return this.runs.pullRequestOf(runId);
  }

  pipMessageAgent(runId: string, text: string) {
    return this.runs.messageAgent(runId, text);
  }

  pipStopAgent(runId: string) {
    return this.runs.stop(runId, "pip");
  }

  /** The person answered the question Pip asked in workstream `workstream` on audit line `asked`. */
  pipAskAnswered(workstream: string, asked: number) {
    return this.workstreams.clearAsk(workstream, "answered", asked);
  }

  /** Pip asks the person, as `ask_person`; `run` names the run in the workstream, waiting for an answer, whose question it passes on. */
  pipAskPerson(workstream: string, question: string, run: string | null = null) {
    if (run) {
      const asking = this.runs.get(run);
      if (!asking || asking.spec.workstream !== workstream) throw new Error(`there is no run ${run} in this workstream`);
      if (asking.state !== "needsAnswer") throw new Error(`run ${run} is ${asking.state}, not waiting for an answer`);
    }
    return this.workstreams.pipAsks(workstream, question, run);
  }

  pipDrafted(requestId: string) {
    return this.proposals.list().some((p) => p.origin.type === "chat" && p.origin.requestId === requestId);
  }

  async proposalsEdit(id: string, edit: ProposalEdit) {
    const current = this.proposals.list().find((p) => p.id === id);
    const project = current && this.projectOf(current.intent);
    if (project && edit.type === "create" && edit.repo && current.intent.type === "create") {
      const refused = project.refusal({ ...current.intent, fields: { ...current.intent.fields, repo: edit.repo } });
      if (refused) throw new Error(refused);
    }
    return this.proposals.edit(id, edit);
  }

  proposalsSkip(id: string) {
    return this.proposals.skip(id);
  }

  proposalsUnskip(id: string) {
    return this.proposals.unskip(id);
  }

  /**
   * Someone edits sample ticket `key` in Jira: its summary, description or status (an id or a name). The cache changes
   * at once (items-changed), and the workstreams tell their listeners, so the supervisor looks again, as a sync bringing
   * the edit would make it.
   */
  editTicket(item: string | ItemRef, change: TicketEdit) {
    const ref = typeof item === "string" ? itemRef(item) : item;
    this.watchTarget(ref.connectionId).edit(ref, { title: change.summary, body: change.description === undefined ? undefined : docFromText(change.description), status: change.statusId });
    this.workstreams.changed();
  }

  /** Turns a draft away while its connection is off, as the desktop app does. */
  private async refuseWhileOff(id: string) {
    const draft = this.proposals.list({}).find((d) => d.id === id);
    const held = draft && heldNote(draft, await this.connectionsList());
    if (held) throw new Error(held);
  }

  async proposalsApprove(id: string) {
    await this.refuseWhileOff(id);
    return this.proposals.approve(id);
  }

  async proposalsPostReview(id: string, revisions: number, postAnyway = false) {
    await this.refuseWhileOff(id);
    return this.proposals.postReview(
      id,
      revisions,
      async (p) => this.github.postReview(p.id, p.intent),
      async (p, sent) => this.github.postedReview(p.intent.repo, p.intent.number, sent.commitSha, sent.summary),
      postAnyway,
    );
  }

  /** Someone force-pushes pull request `number` of `repo`: its head is a new commit whose diff lacks the lines it showed, and the old one is gone from it, as `MockCode.movePullHead`. */
  movePullHead(repo: string, number: number) {
    const moved = this.github.code.movePullHead(repo, number);
    if (moved) {
      this.proposals.touch();
      this.cacheListeners.forEach((l) => l({ connectionId: GITHUB_CONNECTION }));
    }
    return moved;
  }

  onProposalsChanged(listener: (c: ProposalsChanged) => void) {
    return this.proposals.onChanged(listener);
  }

  /** The mock's own tickets, which the cache reads are built from. For tests. */
  async load() {
    return this.snap;
  }

  subscribe(listener: () => void) {
    this.listeners.add(listener);
    return () => void this.listeners.delete(listener);
  }

  private update(fn: (s: Snapshot) => void) {
    const next = structuredClone(this.snap);
    fn(next);
    this.snap = next;
    this.listeners.forEach((l) => l());
    this.cacheListeners.forEach((l) => l({ connectionId: "mock" }));
  }

  /** Puts sample drafts from the assistant on the connector's items. */
  seedSampleDrafts() {
    seedDrafts(this.proposals);
  }

  private appliedToConnector: ItemRef[] = [];

  private applyToConnector(intent: Intent, already: ItemRef[]): boolean {
    const target = targetOf(intent);
    if (!target || !isSampleJira(target.connectionId)) return false;
    const connector = this.writableConnector(target.connectionId);
    if (!connector.has(target)) {
      if (connector === this.connector) return false;
      throw new Error(`${target.key} isn't in the sample data`);
    }
    this.appliedToConnector = [];
    switch (intent.type) {
      case "comment":
        connector.comment(intent.item, docText(intent.body), intent.body);
        return true;
      case "transition":
        connector.transition(intent.item, intent.to);
        return true;
      case "subtasks":
        this.appliedToConnector = connector.createSubtasks(intent.parent, intent.summaries.slice(already.length));
        return true;
      case "link":
        connector.link(intent.from, intent.to, intent.kind);
        return true;
      case "rewrite": {
        const now = connector.item(intent.item)!;
        if ((intent.title && intent.title.from !== now.title) || (intent.body && intent.body.fromText !== markdownOf(now.body))) {
          throw new Error(`${intent.item.key} changed since this was drafted, so nothing was written. Skip this draft and ask Pip to draft it again from the current text.`);
        }
        connector.rewrite(intent.item, { title: intent.title?.to, body: intent.body?.to });
        return true;
      }
      default:
        throw new Error("the sample data can't apply that");
    }
  }

  /** Every Jira connection that is on, the first one first. */
  private get onConnectors(): MockConnector[] {
    return [...(this.jiraEnabled ? [this.connector] : []), ...this.accounts.filter((a) => a.enabled).map((a) => a.connector)];
  }

  /** The connection that is on and has this id. */
  private connectorFor(connectionId: string): MockConnector | undefined {
    return this.onConnectors.find((c) => c.connectionId === connectionId);
  }

  /** The connector a write goes to. A connection that is off or gone refuses, so a draft never lands on another account. */
  private writableConnector(connectionId: string): MockConnector {
    const connector = this.connectorFor(connectionId);
    if (!connector) throw new Error("That Jira connection is off or gone, so nothing was written.");
    return connector;
  }

  /** The connection a watch command names, off or on. Without an id it is the first, as the one-connection callers have it. */
  private watchTarget(connectionId?: string): MockConnector {
    if (connectionId === undefined) return this.connector;
    const found = [this.connector, ...this.accounts.map((a) => a.connector)].find((c) => c.connectionId === connectionId);
    if (!found) throw new Error("This connection is gone. Reopen Settings.");
    return found;
  }

  private readonly watchListeners = new Set<(c: WatchChanged) => void>();

  private watchOn(connector: MockConnector) {
    connector.onWatchChanged((c) => this.watchListeners.forEach((l) => l(c)));
  }

  async cacheSearch(filter: WorkFilter, opts: ReadScope = {}) {
    const projects = [...this.projects.values()].filter((p) => p.enabled).flatMap((p) => p.search(filter));
    return [...this.onConnectors.flatMap((c) => c.search(filter, opts.includeUnwatched)), ...projects].sort((a, b) => b.updated.localeCompare(a.updated));
  }

  async cacheItem(ref: ItemRef) {
    const project = this.projects.get(ref.connectionId);
    if (project) return project.enabled ? project.item(ref) : null;
    return this.connectorFor(ref.connectionId)?.cacheItem(ref) ?? null;
  }

  async peekItem(ref: ItemRef) {
    const project = this.projects.get(ref.connectionId);
    if (project) return project.item(ref);
    const connector = this.connectorFor(ref.connectionId);
    if (!connector) return null;
    return connector.peek(ref) ?? (connector === this.connector ? this.pastTicket(ref) : null);
  }

  /**
   * A ticket only a sample run names, such as CA-377 or DEVOPS-455, read the way a live peek reads one the cache doesn't
   * hold: a finished ticket in its project, titled from the run's branch name. Null for any key no run names.
   */
  private pastTicket(ref: ItemRef): WorkItem | null {
    const key = ref.key.toUpperCase();
    const run = this.runs.list().find((r) => r.item?.key.toUpperCase() === key);
    const container = this.connector.listContainers(true).find((c) => c.key === key.slice(0, key.lastIndexOf("-")));
    if (!run?.item || !container) return null;
    const words = run.spec.name.replace(/^[a-z][a-z0-9]*-\d+-/, "").replace(/-[0-9a-f]{4}$/, "").replace(/-/g, " ");
    const at = run.queuedAt;
    return {
      item: itemRef(key),
      container: container.ref,
      kind: "task",
      title: words ? words.charAt(0).toUpperCase() + words.slice(1) : key,
      body: { blocks: [] },
      status: container.workflow.statuses.find((s) => s.category === "done") ?? container.workflow.statuses[0],
      assignee: null,
      reporter: null,
      priority: null,
      parent: null,
      labels: [],
      created: at,
      updated: run.endedAt ?? at,
      links: [],
      commentCount: 0,
      lastCommenter: null,
      extra: null,
      unwatched: !this.connector.listContainers().some((c) => c.key === container.key),
    };
  }

  async cacheContainers(opts: ReadScope = {}) {
    return [...this.onConnectors.flatMap((c) => c.listContainers(opts.includeUnwatched)), ...[...this.projects.values()].filter((p) => p.enabled).map((p) => p.container)];
  }

  async watchGet(): Promise<WatchState[]> {
    const github = this.github.watchState();
    const jira = this.onConnectors.map((c) => c.watchState());
    return github ? [...jira, github] : jira;
  }

  async watchSetContainers(connectionId: string, changes: WatchChange[]) {
    if (connectionId === GITHUB_CONNECTION) return this.github.setWatched(changes);
    this.watchTarget(connectionId).setWatched(changes);
  }

  async watchCatalog(connectionId: string, query: string, cursor: string | null = null): Promise<CatalogPage> {
    if (connectionId === GITHUB_CONNECTION) return this.github.catalogPage(query, cursor);
    return this.watchTarget(connectionId).catalogPage(query, cursor);
  }

  async watchSuggestions(connectionId?: string): Promise<Footprint[]> {
    if (connectionId === GITHUB_CONNECTION) return this.github.footprint();
    return this.watchTarget(connectionId).footprint();
  }

  private dismissed = new Set<string>();

  async watchUnwatchedAssigned(connectionId?: string): Promise<Stray[]> {
    if (connectionId === GITHUB_CONNECTION) return [];
    return this.watchTarget(connectionId).strays().filter((s) => !this.dismissed.has(dismissKey(s.container.connectionId, s.container.externalId)));
  }

  async watchDismissAssigned(connectionId: string, containerId: string) {
    this.dismissed.add(dismissKey(connectionId, containerId));
  }

  onWatchChanged(listener: (c: WatchChanged) => void) {
    this.watchListeners.add(listener);
    const off = this.github.onWatchChanged(listener);
    return () => {
      this.watchListeners.delete(listener);
      off();
    };
  }

  /** The sample data has no background check to run, so nothing is ever announced. */
  onAssignedElsewhere(_listener: (found: AssignedElsewhere) => void) {
    return () => {};
  }

  async cacheEvents(ref: ItemRef) {
    return this.connectorFor(ref.connectionId)?.eventsFor(ref) ?? [];
  }

  /** The connections' feeds merged newest first by `(at, id)`, so the cursor needs nothing new. */
  async cacheFeed(query: FeedQuery) {
    const limit = Math.min(query.limit || 50, 200);
    const pages = this.onConnectors.filter((c) => !query.container || query.container.connectionId === c.connectionId).map((c) => c.feed(query));
    const merged = pages.flatMap((p) => p.entries).sort((a, b) => b.at.localeCompare(a.at) || b.id.localeCompare(a.id));
    const entries = merged.slice(0, limit);
    const last = entries[entries.length - 1];
    return { entries, next: (merged.length > limit || pages.some((p) => p.next)) && last ? { at: last.at, id: last.id } : null };
  }

  async cacheFeedUnread(kinds?: FeedQuery["kinds"]) {
    return this.onConnectors.reduce((n, c) => n + c.feedUnread(kinds), 0);
  }

  async cachePeople() {
    const seen = new Map<string, Person>();
    for (const p of this.onConnectors.flatMap((c) => c.people)) if (!seen.has(p.accountId)) seen.set(p.accountId, p);
    return [...seen.values()];
  }

  async cacheMe() {
    // As Core::cache_me: you on each tracker that is on, the projects' logins after the Jira accounts.
    const [first, ...rest] = this.onConnectors.map((c) => c.identity());
    const projects = [...this.projects.values()].filter((p) => p.enabled).map((p) => ({ displayName: p.login, accounts: [{ connectionId: p.connectionId, accountId: p.login.toLowerCase() }] }));
    const lead = first ?? projects[0];
    if (lead) return { ...lead, accounts: [...(first ? [first, ...rest] : []), ...projects].flatMap((i) => i.accounts) };
    return this.githubOnly ? { displayName: this.github.info().workspace, accounts: [] } : this.connector.identity();
  }

  async cacheComments(ref: ItemRef) {
    const project = this.projects.get(ref.connectionId);
    if (project) return project.commentsOf(ref);
    return this.connectorFor(ref.connectionId)?.comments(ref) ?? [];
  }

  async cacheTransitions(ref: ItemRef) {
    return this.connectorFor(ref.connectionId)?.moves(ref) ?? [];
  }

  /** The commands Terminal was opened on, oldest first. */
  readonly terminals: string[] = [];
  /** GitHub Projects added, by connection id. */
  private readonly projects = new Map<string, MockProject>();
  readonly revealedFolders: string[] = [];
  private readonly names = new Map<string, string>();
  /** The provider instances: the default Claude, until it is removed, and the ones added. */
  private readonly providers = new MockProviders();
  /** Set to show the placeholder row the real backend returns when the providers list can't be read. */
  providersProblem: string | null = null;
  private readonly models = new MockModels((instanceId) => this.providers.driverOf(instanceId));

  async providerKinds() {
    return structuredClone(PROVIDER_KINDS);
  }

  async providerModels(instanceId: string) {
    return this.models.list(instanceId);
  }

  async providerAddModel(instanceId: string, model: string) {
    const listed = this.models.add(instanceId, model);
    this.connectionsListeners.forEach((l) => l());
    return listed;
  }

  async modelDefaults() {
    return this.models.get();
  }

  async modelSetDefaults(defaults: ModelDefaults) {
    const saved = this.models.set(defaults);
    this.connectionsListeners.forEach((l) => l());
    return saved;
  }

  async waveRoles(): Promise<WaveRole[]> {
    const rows = this.providers.rows();
    return WAVE_ROLES.map((role) => {
      const choice = this.models.role(role);
      return { role, choice, problem: choice && waveRoleProblem(choice, rows) };
    });
  }

  async waveRolesSet(role: string, choice: ModelChoice | null) {
    this.models.setRole(role, choice);
    return this.waveRoles();
  }

  async providerAdd(driver: Driver, displayName: string, configDir?: string) {
    if (this.providersProblem) throw new Error("Gossamr can't read the providers in config.json, so it can't add one. Fix the file first.");
    const added = this.providers.add(driver, displayName, configDir);
    this.connectionsListeners.forEach((l) => l());
    return this.providers.rows().find((r) => r.instanceId === added.id)!;
  }

  async providerRevealFolder(instanceId: string) {
    this.revealedFolders.push(this.providers.folderToShow(instanceId));
  }

  async connectionOpenTerminal(instanceId: string) {
    if (this.providers.has(instanceId)) {
      if (this.providersProblem) throw new Error(this.providersProblem);
      this.terminals.push(this.providers.signIn(instanceId));
      return;
    }
    const row = (await this.connectionsList()).find((c) => c.instanceId === instanceId);
    const fix = row?.status?.fix;
    if (!fix) throw new Error("There's nothing to run for this connection. Check it again.");
    this.terminals.push(fix);
  }

  async connectionRename(instanceId: string, displayName: string) {
    const problem = nameProblem(displayName);
    if (problem) throw new Error(problem);
    if (!(await this.connectionsList()).some((c) => c.instanceId === instanceId)) throw new Error("This connection is gone. Reopen Settings.");
    this.names.set(instanceId, displayName.trim());
    this.connectionsListeners.forEach((l) => l());
  }

  async connectionSetEnabled(instanceId: string, enabled: boolean) {
    const target = (await this.connectionsList()).find((c) => c.instanceId === instanceId);
    if (!target) throw new Error("This connection is gone. Reopen Settings.");
    if (target.kind === "mock") throw new Error("The sample data is built in, so it can't be turned off.");
    if (target.kind === "provider") {
      this.providers.setEnabled(instanceId, enabled);
      this.connectionsListeners.forEach((l) => l());
      return;
    }
    const project = this.projects.get(target.id);
    if (project) {
      project.enabled = enabled;
      this.connectionsListeners.forEach((l) => l());
      this.cacheListeners.forEach((l) => l({ connectionId: target.id }));
      return;
    }
    if (target.kind === "jira") {
      const account = this.accounts.find((a) => a.instanceId === instanceId);
      if (account) account.enabled = enabled;
      else this.jiraEnabled = enabled;
      this.connectionsListeners.forEach((l) => l());
      this.cacheListeners.forEach((l) => l({ connectionId: target.id }));
      return;
    }
    const posting = this.proposals.list({ states: ["applying"] }).some((d) => d.intent.type === "githubReview" && d.intent.connectionId === target.id);
    if (!enabled && posting) throw new Error(`Gossamr is posting a draft for ${target.displayName} right now. Try again in a moment.`);
    this.github.setEnabled(enabled);
    this.connectionsListeners.forEach((l) => l());
  }

  async connectionRemove(instanceId: string) {
    const target = (await this.connectionsList()).find((c) => c.instanceId === instanceId);
    if (!target) throw new Error("This connection is gone. Reopen Settings.");
    if (target.kind === "mock") throw new Error("The sample data is built in, so it can't be removed.");
    if (target.kind === "githubProject") {
      this.retireDraftsOf(target.id, `${target.displayName} was removed.`, target.displayName);
      this.projects.delete(target.id);
      this.connectionsListeners.forEach((l) => l());
      this.cacheListeners.forEach((l) => l({ connectionId: target.id }));
      return;
    }
    const account = this.accounts.findIndex((a) => a.instanceId === instanceId);
    if (account >= 0) {
      this.retireDraftsOf(target.id, `${target.displayName} was removed.`, target.displayName);
      this.accounts.splice(account, 1);
      this.names.delete(instanceId);
      this.connectionsListeners.forEach((l) => l());
      this.cacheListeners.forEach((l) => l({ connectionId: target.id }));
      return;
    }
    if (target.kind === "jira") {
      this.jiraAccount = { site: null, me: null, email: null, expiresOn: null };
      this.jiraEnabled = true;
      this.names.delete(instanceId);
      this.connectionsListeners.forEach((l) => l());
      return;
    }
    if (target.kind === "provider") {
      const live = this.runs.liveOn(instanceId);
      if (live > 0) throw new Error(live === 1 ? "Stop its running agent first." : `Stop its ${live} running agents first.`);
      this.providers.remove(instanceId);
      this.models.forget(instanceId);
      this.names.delete(instanceId);
      this.connectionsListeners.forEach((l) => l());
      return;
    }
    const reason = `${target.displayName} was removed.`;
    const mine = this.proposals.list({ states: ["pending", "applying"] }).filter((d) => d.intent.type === "githubReview" && d.intent.connectionId === target.id);
    if (mine.some((d) => d.state.type === "applying")) throw new Error(`Gossamr is posting a draft for ${target.displayName} right now. Try again in a moment.`);
    for (const d of mine) this.proposals.retire(d.id, reason);
    this.names.delete(instanceId);
    this.github.disconnect(target.id);
    this.connectionsListeners.forEach((l) => l());
  }

  /** Closes the drafts made for connection `connectionId`, as the desktop app does when its account goes. */
  private retireDraftsOf(connectionId: string, reason: string, name: string) {
    const mine = this.proposals.list({ states: ["pending", "applying"] }).filter((d) => draftConnection(d) === connectionId);
    if (mine.some((d) => d.state.type === "applying")) throw new Error(`Gossamr is posting a draft for ${name} right now. Try again in a moment.`);
    for (const d of mine) this.proposals.retire(d.id, reason);
  }

  async connectionsList(refresh = false): Promise<ConnectionInfo[]> {
    let probed = false;
    if (refresh) {
      this.github.recheck();
      probed = this.providers.touch();
    }
    probed = this.providers.settle() || probed;
    if (probed) queueMicrotask(() => this.connectionsListeners.forEach((l) => l()));
    const refused = this.jiraToken === "refused";
    const site = this.jiraToken ? null : this.jiraAccount.site?.name ?? null;
    const status = this.jiraToken ? jiraSnapshot(refused ? "notSignedIn" : "expiresSoon", new Date().toISOString()) : site ? jiraSnapshot("ready", new Date().toISOString()) : null;
    const sample: ConnectionInfo = { id: MOCK_CONNECTION, instanceId: "jira", displayName: site ?? "Sample data", enabled: site ? this.jiraEnabled : true, kind: site ? "jira" : "mock", workspace: site ?? "Sample data", url: null, account: PEOPLE.me, lastSyncAt: this.snap.lastSyncAt, syncing: false, error: refused ? "Jira turned down your token. Make a new one to keep syncing" : null, transient: false, reauth: refused, status, rechecking: false };
    const named: AuthStatus[] = site ? [this.jiraAccount] : [];
    const accounts = this.accounts.map((a): ConnectionInfo => {
      const host = a.status.site?.name ?? "";
      const shared = named.some((n) => n.site?.name === host);
      named.push(a.status);
      const message = a.problem === "refused" ? "Jira turned down your token. Make a new one to keep syncing" : a.problem === "offline" ? `Can't reach ${host}. Gossamr tries again at the next sync.` : null;
      return { id: a.connector.connectionId, instanceId: a.instanceId, displayName: shared ? `${host} (${a.status.email})` : host, enabled: a.enabled, kind: "jira", workspace: host, url: a.status.site?.url ?? null, account: PEOPLE.me, lastSyncAt: this.snap.lastSyncAt, syncing: false, error: message, transient: a.problem === "offline", reauth: a.problem === "refused", status: jiraSnapshot(a.problem === "refused" ? "notSignedIn" : "ready", new Date().toISOString()), rechecking: false };
    });
    const claude = this.providers.rows();
    const unreadable: ConnectionInfo[] = this.providersProblem ? [{ ...sample, id: "providers", instanceId: "providers", displayName: "Models", enabled: false, kind: "provider", workspace: "", url: "", account: "", error: this.providersProblem, reauth: false, status: null }] : [];
    const projects = [...this.projects.values()].map((p) => p.info());
    const all = [...(this.githubOnly ? [] : [sample]), ...accounts, ...projects, ...(this.github.connected ? [this.github.info()] : []), ...claude, ...unreadable];
    return all.map((c) => ({ ...c, displayName: this.names.get(c.instanceId) ?? c.displayName }));
  }

  async devLinks(item: ItemRef) {
    return this.github.code.devLinks(item);
  }

  async devLinksLive(item: ItemRef) {
    return this.github.code.devLinksLive(item);
  }

  onDevLinksChanged(listener: (c: DevLinksChanged) => void) {
    return this.github.code.onDevLinksChanged(listener);
  }

  async codePullRequest(ref: CodeRef) {
    return this.github.code.pullRequest(ref);
  }

  async codePullDiff(_connectionId: string, repo: string, number: number) {
    this.requireWatched(repo);
    const change = this.github.code.change(repo, number);
    if (!change) throw new Error(`GitHub couldn't find pull request #${number} in ${repo}, or the token can't see it.`);
    const files = this.github.code.pullFiles(repo, number);
    if (!files) throw new Error(`GitHub couldn't find pull request #${number} in ${repo}, or the token can't see it.`);
    return { change: { ...change }, files };
  }

  async codeReviewAccess(_connectionId: string, repo: string) {
    this.requireWatched(repo);
    return this.github.reviewAccess(repo);
  }

  /** As `Core::require_watched`: a repository that isn't watched is never read, nor written to. */
  private requireWatched(repo: string) {
    if (this.github.offName) throw new Error(`${this.github.offName} is off, so ${repo} isn't read.`);
    if (!this.github.isWatched(repo)) throw new Error(`${repo} isn't one of the repositories you watch, so it isn't read.`);
  }

  /** As a first run on GitHub alone: connects gh's login and drops the sample Jira site. */
  useGithubOnly() {
    this.github.connect();
    this.githubOnly = true;
    this.jiraEnabled = false;
    this.connectionsListeners.forEach((l) => l());
    this.cacheListeners.forEach((l) => l({ connectionId: MOCK_CONNECTION }));
  }

  async githubConnect(login?: string) {
    return this.github.connect(login);
  }

  /** As `Core::add_github_project`: a sample project read with `read:project` alone, refused once it is there. */
  async githubProjectAdd(login: string, owner: string, number: number) {
    // A new issue goes in a repository the login's GitHub connection watches, as the desktop's `project_repos`.
    const project = new MockProject(login, owner, number, () => (login.toLowerCase() === GITHUB_LOGIN ? this.github.watchedRepos() : []));
    project.readOnly = this.options.projectScope === "read";
    if (this.projects.has(project.connectionId)) throw new Error(`You already have ${owner}/${number} as ${login}.`);
    this.projects.set(project.connectionId, project);
    this.connectionsListeners.forEach((l) => l());
    this.cacheListeners.forEach((l) => l({ connectionId: project.connectionId }));
    return project.connectionId;
  }

  async githubProjectField(connectionId: string, field: string | null) {
    const project = this.projects.get(connectionId);
    if (!project) throw new Error("That isn't a GitHub Project.");
    project.field = field?.trim() || null;
    this.connectionsListeners.forEach((l) => l());
  }

  private landing = new Map<string, RepoLanding[]>();
  /** Waves Pip proposed; the mock's Pip proposes none by itself, so tests add them. */
  waves: Wave[] = [];

  async wavesList() {
    return this.waves.map((w) => ({ ...w, entries: [...w.entries] }));
  }

  async wavesAct(id: string, action: WaveAction) {
    const wave = this.waves.find((w) => w.id === id);
    // As the desktop: a wave on the host is stopped or resumed by its host's state, and ended for good once stopped or done.
    if (action === "stop") {
      if (!wave?.prep) throw new Error("Stop this wave's agent from its run.");
      if (!(wave.state === "running" || wave.state === "interrupted" || (wave.state === "failed" && wave.resumable))) throw new Error(MOCK_WAVE_ENDED);
      Object.assign(wave, { state: "stopped", said: "You stopped this wave. A script step it had started runs to its end.", unsure: [], forget: [], resumable: false });
      return this.workstreams.changed();
    }
    if (action === "resume" && wave?.prep && !wave.resumable) throw new Error(MOCK_WAVE_ENDED);
    const from: readonly WaveState[] = action === "resume" ? ["interrupted", "blocked", ...(wave?.prep ? (["failed"] as const) : [])] : ["proposed"];
    if (!wave || !from.includes(wave.state)) throw new Error(action === "resume" ? "Only a wave that was cut short or is blocked can be resumed." : "This wave was already started or declined.");
    if (action === "start" && wave.base) throw new Error(WAVE_BASE_NOT_YET);
    if (action === "start") {
      const on = this.runs.choiceFor(wave.workstream)?.instanceId;
      const login = this.providers.rows().find((r) => r.instanceId === on);
      // As the desktop's refusal, kept on the wave so it says why.
      if (login && login.driver !== "claude") throw new Error((wave.said = `Waves run on Claude, and this workstream's agents run on ${login.displayName}. Pick a Claude login for this workstream's agents, then start the wave.`));
    }
    wave.state = action === "decline" ? "declined" : "running";
    wave.decidedAt ??= new Date().toISOString();
    // As the desktop's host: a prep chooses each entry's branch and the checks, shown before the first build.
    if (action === "start") {
      wave.prep = "wf-0000a001";
      wave.workflow = "wf-0000a002";
      wave.args = { prs: wave.entries.map((e, n) => ({ id: `W${n + 1}`, title: e, branch: `feat/${e.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "")}` })), checks: ["pnpm test"] };
      wave.said = null;
      const usual = { provider: "Claude", login: "Claude", session: null, runId: null, limitsNotEnforced: false };
      wave.calls = [
        { ...usual, run: wave.prep, key: "agent-1", kind: "agent", label: "Prepare the wave", role: null, ended: true },
        { ...usual, run: wave.workflow, key: "agent-1", kind: "agent", label: "Implement", role: "agent-pr-pipeline:implementer", ended: false },
      ];
    }
    if (action === "start") wave.resumable = false;
    if (action === "resume") Object.assign(wave, { unsure: [], forget: [], said: null, resumable: false });
    this.workstreams.changed();
  }

  /** As the desktop: merges only at the head the wave verified, and only that success records your landing in the repo. */
  async waveMerge(id: string, pr: string, sha: string) {
    const wave = this.waves.find((w) => w.id === id);
    const entry = wave?.landing.find((l) => l.pr === pr && !l.merged);
    if (!wave || !entry) throw new Error(`${pr} of this wave doesn't wait for your merge.`);
    if (!entry.number || !entry.sha) throw new Error(`Gossamr kept no verified head for ${pr}, so merge it on GitHub if you want it. That doesn't count as landing a wave here.`);
    if (entry.sha !== sha) throw new Error(`You confirmed ${sha}, which isn't the verified head ${entry.sha}.`);
    // As GitHub's squash merge: a new commit on the default branch, not the head.
    const commit = [...sha].reverse().join("");
    Object.assign(entry, { merged: true, said: `You merged it as ${commit.slice(0, 7)}.`, blocked: null });
    const key = wave.repo.toLowerCase();
    const rows = this.landing.get(GITHUB_CONNECTION) ?? [];
    const was = rows.find((r) => r.repo === key);
    const at = new Date().toISOString();
    this.landing.set(GITHUB_CONNECTION, [...rows.filter((r) => r.repo !== key), { repo: key, mode: was?.mode ?? "person", reviewBot: was?.reviewBot ?? null, personLandedAt: was?.personLandedAt ?? at }]);
    this.workstreams.changed();
    return { ...entry };
  }

  async landingSettings(connectionId: string) {
    return (this.landing.get(connectionId) ?? []).map((r) => ({ ...r }));
  }

  async setLandingSettings(connectionId: string, repo: string, mode: LandingMode, reviewBot: string | null) {
    const bot = reviewBot?.trim() || null;
    const problem = landingFormProblem(mode, bot ?? "");
    if (problem) throw new Error(problem);
    const key = repo.trim().toLowerCase();
    const rows = (this.landing.get(connectionId) ?? []).filter((r) => r.repo !== key);
    const was = this.landing.get(connectionId)?.find((r) => r.repo === key);
    this.landing.set(connectionId, [...rows, { repo: key, mode, reviewBot: bot, personLandedAt: was?.personLandedAt ?? null }]);
  }

  async githubAccounts() {
    return this.github.ghAccounts();
  }

  async githubOpenLogin() {
    this.terminals.push(GH_LOGIN_COMMAND);
  }

  onCacheChanged(listener: (c: CacheChanged) => void) {
    this.cacheListeners.add(listener);
    return () => void this.cacheListeners.delete(listener);
  }

  private event(s: Snapshot, eventId: string) {
    const e = s.events.find((x) => x.id === eventId);
    if (!e) throw new Error(`Unknown event ${eventId}`);
    return e;
  }

  async transition(key: string, transitionId: string) {
    const to = S[transitionId.split(":")[1] as keyof typeof S];
    if (!to) throw new Error(`Unknown transition ${transitionId}`);
    this.update((s) => {
      s.tickets[key].status = to;
      s.tickets[key].updated = new Date().toISOString();
    });
  }

  async comment(key: string, body: string) {
    this.update((s) => {
      s.tickets[key].comments.push({ id: id(), author: s.me, created: new Date().toISOString(), body, mentioned: [] });
    });
  }

  private async createSubtasks(key: string, summaries: string[]) {
    const project = key.split("-")[0];
    let next = Math.max(...Object.keys(this.snap.tickets).map((k) => Number(k.split("-")[1]) || 0), 0) + 1;
    const keys = summaries.map(() => `${project}-${next++}`);
    this.update((s) => {
      s.tickets[key].subtasks.push(...summaries.map((summary, i) => ({ key: keys[i], summary, done: false })));
    });
    return { created: keys, error: null };
  }

  async mentionable(_item: ItemRef, query: string) {
    const q = fold(query.trim());
    return [...Object.values(P), ...EXTRA_PEOPLE].filter((p) => {
      const name = fold(p.name);
      return name.startsWith(q) || name.split(" ").some((part) => part.startsWith(q));
    });
  }

  async setUnread(connectionId: string, eventId: string, unread: boolean) {
    if (this.connectorFor(connectionId)?.setRead(eventId, !unread)) return;
    this.update((s) => void (this.event(s, eventId).unread = unread));
  }

  async jiraStatus() {
    return this.jiraAccount;
  }

  async jiraCloudId(site: string) {
    const host = mockJiraHost(site);
    if (host.startsWith("slow")) await new Promise((r) => setTimeout(r, 300));
    return host.startsWith("unknown") ? null : mockCloudId(host);
  }

  async jiraConnect(input: TokenSignIn, instanceId?: string) {
    if (instanceId !== undefined && !isJira((await this.connectionsList()).find((c) => c.instanceId === instanceId)?.kind)) throw new Error("That isn't a Jira connection.");
    const host = mockJiraHost(input.site);
    if (input.token.trim() === "slow") await new Promise((r) => setTimeout(r, 2000));
    if (input.token.trim() === "bad") throw new Error("Jira didn't accept that email and token. Check both, and that the token has the three scopes.");
    if (input.cloudId && !host.startsWith("unknown") && input.cloudId !== mockCloudId(host)) throw new Error(`That cloud id isn't the one ${host} reports. Check the site.`);
    const email = input.email.trim();
    const status = mockJiraStatus(host, email, input.expiresOn, input.cloudId);
    const account = this.accounts.find((a) => a.instanceId === instanceId);
    const taken = [...(instanceId === "jira" ? [] : [this.jiraAccount]), ...this.accounts.filter((a) => a !== account).map((a) => a.status)];
    if (taken.some((s) => s.site?.name === host && s.email === email)) throw new Error("You already have this account. Use Make a new token on its row.");
    if (instanceId !== undefined && instanceId !== "jira" && !account) throw new Error("That isn't a Jira connection.");
    if (account) {
      if (account.status.site?.name !== host || account.status.email !== email) this.freshConnector(account);
      account.status = status;
      account.problem = null;
      this.connectionsListeners.forEach((l) => l());
      return status;
    }
    const name = input.name?.trim();
    if (name) {
      const problem = nameProblem(name);
      if (problem) throw new Error(problem);
    }
    if (instanceId === undefined && this.jiraAccount.site && !this.jiraToken) {
      const added = this.addAccount(status, false);
      if (name) this.names.set(added.instanceId, name);
      this.connectionsListeners.forEach((l) => l());
      this.cacheListeners.forEach((l) => l({ connectionId: added.connector.connectionId }));
      return status;
    }
    const was = this.jiraAccount.site;
    const changed = !!was && (was.name !== host || this.jiraAccount.email !== email);
    if (changed) this.retireDraftsOf(this.primary.connectionId, `${was.name} was replaced by another account.`, was.name);
    this.jiraAccount = status;
    this.jiraToken = undefined;
    if (name && instanceId === undefined) this.names.set("jira", name);
    if (changed) {
      this.primary = new MockConnector(Date.now(), (c) => this.cacheListeners.forEach((l) => l(c)), this.options);
      this.watchOn(this.primary);
      this.cacheListeners.forEach((l) => l({ connectionId: this.primary.connectionId }));
    }
    this.connectionsListeners.forEach((l) => l());
    return this.jiraAccount;
  }

  /** A different login on an account's row is another account: its tickets, watch list and drafts start over. */
  private freshConnector(account: SampleJiraAccount) {
    const old = account.connector;
    this.retireDraftsOf(old.connectionId, "That login was replaced by another account.", account.status.site?.name ?? "");
    account.connector = this.newAccountConnector(false);
    this.cacheListeners.forEach((l) => l({ connectionId: old.connectionId }));
    this.cacheListeners.forEach((l) => l({ connectionId: account.connector.connectionId }));
  }

  private newAccountConnector(watchAll: boolean): MockConnector {
    const n = this.nextJira++;
    const connector = new MockConnector(Date.now(), (c) => this.cacheListeners.forEach((l) => l(c)), {}, { ...BETA_SITE, connectionId: `mock${n}` });
    if (!watchAll) connector.watch.chosen = true;
    this.watchOn(connector);
    return connector;
  }

  /** A Jira account after the first. A new one starts with nothing watched. */
  private addAccount(status: AuthStatus, watchAll: boolean): SampleJiraAccount {
    const connector = this.newAccountConnector(watchAll);
    const account: SampleJiraAccount = { instanceId: `jira_${this.nextJira - 1}`, connector, status, enabled: true, problem: null };
    this.accounts.push(account);
    return account;
  }

  /** Has one account's sync fail the way the desktop app's would, or recover. */
  failJira(instanceId: string, problem: JiraProblem | null) {
    const account = this.accounts.find((a) => a.instanceId === instanceId);
    if (!account) throw new Error(`no Jira account ${instanceId}`);
    account.problem = problem;
    this.connectionsListeners.forEach((l) => l());
  }

  async syncNow() {
    // A sync finds the draft pull requests builds opened.
    this.runs.surfacePullRequests();
    const [kind, key, who, text] = SIMULATED[this.simulated++ % SIMULATED.length];
    this.update((s) => {
      const actor = P[who];
      s.events.push({
        id: id(),
        kind,
        ticketKey: key,
        actor,
        at: new Date().toISOString(),
        text,
        unread: true,
        doneAt: null,
        snoozedUntil: null,
      });
      s.tickets[key].comments.push({ id: id(), author: actor, created: new Date().toISOString(), body: text });
      s.lastSyncAt = new Date().toISOString();
    });
  }

  async openUrl(url: string) {
    if (isTauri()) await openUrl(url);
    else window.open(url, "_blank", "noopener");
  }

  private harnessMock: MockHarness | null = null;

  private get harness() {
    return (this.harnessMock ??= new MockHarness(this.options.harness));
  }

  async harnessStatus(action?: HarnessAction) {
    return this.harness.act(action);
  }

  async harnessHome(server: HarnessServer | null, token?: string) {
    return this.harness.home(server, token);
  }

  onHarnessChanged(listener: () => void) {
    return this.harness.onChanged(listener);
  }
}

/** A wave on the host that ended: one pull request merged, one left to you with its verified head, one Gossamr couldn't check. */
function landedWave(workstream: string): Wave {
  const at = new Date(Date.now() - 40 * 60_000).toISOString();
  return {
    id: "w-landed",
    connectionId: "mock",
    workstream,
    repo: "acme/webshop",
    plan: "docs/plan.md",
    entries: ["H1. Cart", "H2. Pay", "H3. Receipts"],
    base: null,
    why: "The three entries are planned and independent.",
    state: "done",
    runId: null,
    proposedAt: at,
    decidedAt: at,
    prep: "wf-0000b001",
    workflow: "wf-0000b002",
    args: null,
    said: null,
    unsure: [],
    forget: [],
    resumable: false,
    calls: [],
    landing: [
      { pr: "H1", number: 41, merged: true, said: "Merged as 5a5a5a5.", sha: null, blocked: null },
      { pr: "H2", number: 42, merged: false, said: "You merge it: CI is green doesn't hold: e2e failed.", sha: "c0ffee0000000000000000000000000000000042", blocked: "CI is green" },
      { pr: "H3", number: 43, merged: false, said: "You merge it: the wave didn't check it for landing.", sha: null, blocked: null },
    ],
  };
}
