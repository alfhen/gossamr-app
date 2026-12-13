import type { AuthStatus, TokenSignIn } from "./auth";
import type { Driver } from "../lib/models";
import type { ClearFilter, ClearPreview, DeleteResult, LandingMode, PrLanding, RepoLanding, Wave, WaveAction, WorktreeInfo } from "../types";
import type {
  Adoptable,
  AssignedElsewhere,
  CacheChanged,
  CatalogPage,
  Intent,
  ItemRef,
  Person,
  Proposal,
  ProposalEdit,
  ProposalQuery,
  ProposalsChanged,
  Run,
  RunEvent,
  RunQuery,
  RunOutcome,
  RunsChanged,
  RunText,
  AgentSettings,
  HarnessAction,
  HarnessServer,
  HarnessStatus,
  WorkFolderGit,
  ModelChoice,
  ModelDefaults,
  WaveRole,
  ModelOption,
  ProviderKind,
  CleanupResult,
  PullDiff,
  CodeRef,
  ConnectionInfo,
  DevLink,
  DevLinksChanged,
  FeedPage,
  FeedQuery,
  Footprint,
  GhAccounts,
  PullRequestDetail,
  ReviewAccess,
  Stray,
  WatchChange,
  WatchChanged,
  WatchState,
  WorkComment,
  WorkContainer,
  WorkIdentity,
  WorkMove,
  WorkEvent,
  WorkFilter,
  WorkItem,
  Workstream,
  WorkstreamEvent,
  WorkstreamUndo,
  WorkstreamView,
  WorkstreamsChanged,
} from "../types";

/** Reads are limited to watched containers; this lifts that for views that must reach everything, like jumping to a key. */
export interface ReadScope {
  includeUnwatched?: boolean;
}

export interface Backend {
  readonly kind: "mock" | "jira";
  /** Called whenever local or remote state changes, with nothing to read from it: views re-read through the cache calls. Returns an unsubscribe function. */
  subscribe(listener: () => void): () => void;
  /** People who can see the item and match the query, for @mention suggestions. An empty `externalId` asks about the connection alone, as a new ticket does. */
  mentionable(item: ItemRef, query: string): Promise<Person[]>;
  /** Marks one event of connection `connectionId` read or unread. Event ids are per site. */
  setUnread(connectionId: string, eventId: string, unread: boolean): Promise<void>;
  /** Items in the local cache of every Jira connection that is on that match the filter, newest first. Works offline. Only watched containers unless `includeUnwatched`. */
  cacheSearch(filter: WorkFilter, opts?: ReadScope): Promise<WorkItem[]>;
  /** A watched item from the cache. Any other is read live and flagged `unwatched`, without being stored; null when it can't be read. */
  cacheItem(ref: ItemRef): Promise<WorkItem | null>;
  /** Reads an item live, never from the cache and never storing it, flagged `unwatched` when its container isn't watched. Null when it doesn't exist or can't be seen. */
  peekItem(ref: ItemRef): Promise<WorkItem | null>;
  /** Watched containers only, unless `includeUnwatched`. */
  cacheContainers(opts?: ReadScope): Promise<WorkContainer[]>;
  /** People the cache has seen, so views can name an assignee. */
  cachePeople(): Promise<Person[]>;
  /** The signed-in person, so views can tell which items are theirs. */
  cacheMe(): Promise<WorkIdentity>;
  /**
   * An item's comments, oldest first. Without `refresh` they come from the cache; with it, from the tracker, falling
   * back to the cache when it can't be reached.
   */
  cacheComments(ref: ItemRef, refresh: boolean): Promise<WorkComment[]>;
  /** The moves open to one item right now. A tracker that reveals workflows per item is the only place to ask. */
  cacheTransitions(ref: ItemRef): Promise<WorkMove[]>;
  /** The signed-in connections with their sync state and what the last probe found. With `refresh`, every instance is probed first. */
  connectionsList(refresh?: boolean): Promise<ConnectionInfo[]>;
  /** Opens Terminal on the fix the last probe of instance `instanceId` found. The command is the one Gossamr holds for it, never a string from the page. */
  connectionOpenTerminal(instanceId: string): Promise<void>;
  /** Shows a provider instance's config folder in Finder. Refused for one on its usual setup. */
  providerRevealFolder(instanceId: string): Promise<void>;
  /** Adds a provider instance after Rust checks the folder, makes the folder when it is missing, and asks the new instance how it stands in the background. Returns its row. */
  providerAdd(driver: Driver, displayName: string, configDir?: string): Promise<ConnectionInfo>;
  /** Saves the name Settings shows for instance `instanceId`. */
  connectionRename(instanceId: string, displayName: string): Promise<void>;
  /** Turns instance `instanceId` on or off, then probes it. Its cache, token and drafts stay. Turning off refuses while one of its drafts is being posted. */
  connectionSetEnabled(instanceId: string, enabled: boolean): Promise<void>;
  /** Removes instance `instanceId`: its cache and the token Gossamr stored go, drafts that target it are closed with a reason, and its id is never used again. Refuses while one of its drafts is being posted. */
  connectionRemove(instanceId: string): Promise<void>;
  /** Connects the account `gh` holds for `login`, or its active account with none. Gossamr reads `gh`'s token as it needs it and keeps none. */
  githubConnect(login?: string): Promise<ConnectionInfo>;
  /** Adds `owner`'s GitHub Project `number`, read as `login` with the token `gh` holds, once a first read works. Resolves to its connection id. Nothing is written to GitHub. */
  githubProjectAdd(login: string, owner: string, number: number): Promise<string>;
  /** Picks the single-select field a project's columns come from, from its next sync; null goes back to Status. */
  githubProjectField(connectionId: string, field: string | null): Promise<void>;
  /** Each repo's landing settings for a GitHub connection. Repos with none are "I merge". */
  landingSettings(connectionId: string): Promise<RepoLanding[]>;
  /** Every account's waves, newest first; re-read when workstreams change. */
  wavesList(): Promise<Wave[]>;
  /** You start or decline a wave Pip proposed, or resume one that was cut short. Pip has no way to start one. */
  wavesAct(id: string, action: WaveAction): Promise<void>;
  /** Your own Merge of wave `id`'s pull request `pr` at `sha`, the head the wave verified, which you confirmed. Only its success records that you have landed a wave in the repo. Pip and agents have no way to call it. */
  waveMerge(id: string, pr: string, sha: string): Promise<PrLanding>;
  /** Sets who merges in `repo` and the review bot whose approval counts. Writes nothing to GitHub. */
  setLandingSettings(connectionId: string, repo: string, mode: LandingMode, reviewBot: string | null): Promise<void>;
  /** The logins `gh` holds on github.com, asked of `gh` each time. */
  githubAccounts(): Promise<GhAccounts>;
  /** Opens Terminal on `gh auth login`. */
  githubOpenLogin(): Promise<void>;
  /** The pull requests, branches and commits that name a work item, from the cache. Instant; only watched repositories. Strongest first. */
  devLinks(item: ItemRef): Promise<DevLink[]>;
  /** Searches the watched repositories for the item's key, caches what it finds and returns the links. Slower; for when a person opens the item. */
  devLinksLive(item: ItemRef): Promise<DevLink[]>;
  /** Called when a sync or a live search changed which work items are linked to code. Returns an unsubscribe function. */
  onDevLinksChanged(listener: (change: DevLinksChanged) => void): () => void;
  /** A pull request with its files, recent commits and reviews. Watched repositories only. */
  codePullRequest(ref: CodeRef): Promise<PullRequestDetail>;
  /** A pull request in a watched repository with the files it changes and their patches, for review draft hunks. Reads only. */
  codePullDiff(connectionId: string, repo: string, number: number): Promise<PullDiff>;
  /** Whether the token may post a review on a watched repository, and why not when it can't. Reads only. */
  codeReviewAccess(connectionId: string, repo: string): Promise<ReviewAccess>;
  /** Events recorded for an item, newest first. */
  cacheEvents(ref: ItemRef): Promise<WorkEvent[]>;
  /** Events across every item, newest first, one page at a time. Reading state (`unread`) is the inbox's, so `setUnread` marks an entry read. */
  cacheFeed(query: FeedQuery): Promise<FeedPage>;
  /** How many feed entries are unread, of `kinds` (every kind when none are given), as `cacheFeed` counts them. */
  cacheFeedUnread(kinds?: FeedQuery["kinds"]): Promise<number>;
  /** Called when a sync or a write changed the cache, so views over it can re-read. Returns an unsubscribe function. */
  onCacheChanged(listener: (change: CacheChanged) => void): () => void;
  /** Drafted writes, newest first. They survive a restart. */
  proposalsList(query?: ProposalQuery): Promise<Proposal[]>;
  /** Drafts a write the person made by hand, such as dropping a card on a column. Nothing is written until it is approved. */
  proposalsCreate(intent: Intent, label?: string | null): Promise<Proposal>;
  /** Replaces a pending draft's payload. */
  proposalsEdit(id: string, edit: ProposalEdit): Promise<Proposal>;
  proposalsSkip(id: string): Promise<Proposal>;
  /** The person's Undo of a skip: a draft skipped a moment ago (within about a minute) is pending again, as it was. Refused for an older skip or a draft in any other state. */
  proposalsUnskip(id: string): Promise<Proposal>;
  /**
   * Applies a pending draft; nothing else writes on the assistant's behalf. A failed attempt resolves with the draft
   * back to pending and `error` set, and subtasks it did create remembered so a retry doesn't repeat them.
   */
  proposalsApprove(id: string): Promise<Proposal>;
  /**
   * Posts a pending `githubReview` draft to GitHub as one comment review: the only write to GitHub, and only the
   * person's approval calls it. A refusal resolves with the draft back to pending and `error` set; GitHub finding its
   * lines outdated sets `REVIEW_OUTDATED_NOTE`.
   */
  /**
   * `revisions` is how many revisions the draft had as the person saw it: one revised since is refused (`REVIEW_CHANGED`).
   * A draft with `maybePosted` set is looked for on GitHub rather than sent; `postAnyway`, the person's explicit choice once
   * it wasn't found, sends it.
   */
  proposalsPostReview(id: string, revisions: number, postAnyway?: boolean): Promise<Proposal>;
  /** Called when drafts changed, including by a sync revising or retiring them. Returns an unsubscribe function. */
  onProposalsChanged(listener: (change: ProposalsChanged) => void): () => void;
  /** Background agent runs, newest first. */
  runsList(query?: RunQuery): Promise<Run[]>;
  /** Stops a working run; rejects until it is working. */
  runsStop(id: string): Promise<Run>;
  /** Changes the instance and model a run launches on, while it is still queued; rejects once it has started or for a choice the instance does not list. */
  runsSetModel(id: string, choice: ModelChoice): Promise<Run>;
  /**
   * Answers a run that is asking a question: hands the answer to the agent waiting in its ask call, or stops its session and
   * wakes it when its turn ended. Also sends again an answer that was stopped on its way. `tookBack`: for a run handed over
   * to Terminal, you say you took it back there, so Gossamr may resume it. Without it such a run is refused with
   * `HANDED_OVER_ASK`.
   */
  runsAnswer(id: string, text: string, options?: { tookBack?: boolean }): Promise<Run>;
  /**
   * Allows or denies one open permission request of a run on the harness, once, and for that request alone. Rejects, in
   * the app's words, an answer to a request that is not open on the run (answered, withdrawn, or another run's), to a run
   * that is stopped or handed over, and an allow of a request that is `denyOnly`.
   */
  runsAnswerPermission(id: string, request: string, decision: "allow" | "deny"): Promise<Run>;
  /** Stops every active run, across accounts, and the runs waiting for a slot (`waiting`); nothing starts in the slots it frees. */
  runsStopAll(): Promise<{ stopped: number; failed: number; waiting: number }>;
  /** Opens Terminal on the run's session, handed over to it. */
  runsAttach(id: string): Promise<void>;
  /** Take over in Terminal, from a permission request Gossamr can only deny: hands the run over, cutting the turn that waits on it. */
  runsTakeOver(id: string): Promise<void>;
  /** The provider's own resume of a run handed over to Terminal, as one line to type there. Rejects with `NOT_HANDED_OVER` for any other run. */
  runsResumeCommand(id: string): Promise<string>;
  /** Resume here: you took a run handed over to Terminal back, so the harness takes its session back and starts it again. */
  runsTakeBack(id: string): Promise<Run>;
  /** Opens Terminal in the run's clone running its CLI, so the person can sign in. Rejects unless the run failed because its login isn't signed in. */
  runsSignIn(id: string): Promise<void>;
  runsEvents(id: string): Promise<RunEvent[]>;
  /** The part of the result meant for Jira, the tickets it names, and the pull request or branch the run produced. */
  runsOutcome(id: string): Promise<RunOutcome>;
  /** Starts a run that is still queued, as after a restart. */
  runsStartNow(id: string): Promise<Run>;
  /** How many agents carry on if the app quits or the person signs out. */
  runsKeepRunning(): Promise<number>;
  revealPath(path: string): Promise<void>;
  /** Shows `~/Gossamr/agents` in Finder, making it if it is missing. The page names no folder. */
  runsRevealWorkFolder(): Promise<void>;
  runsSettings(): Promise<AgentSettings>;
  /** Who git commits as in `~/Gossamr/agents`; null when git can't be asked. Apart from the settings because it runs git. */
  runsWorkFolderGit(): Promise<WorkFolderGit | null>;
  /** The harness's provider table: each CLI's name, sign-in, install page, built-in models and whether Pip runs on it. */
  providerKinds(): Promise<ProviderKind[]>;
  /** The models provider instance `instanceId` offers: the driver's own, then the ones added to it. */
  providerModels(instanceId: string): Promise<ModelOption[]>;
  /** Adds a model id to the instance's list and returns the list. An id that breaks the id rule is refused. */
  providerAddModel(instanceId: string, model: string): Promise<ModelOption[]>;
  /** What Pip and new agents use when nothing narrower says. */
  modelDefaults(): Promise<ModelDefaults>;
  /** Saves the defaults, each checked as a run's choice would be, and returns what was saved. A `null` clears one. */
  modelSetDefaults(defaults: ModelDefaults): Promise<ModelDefaults>;
  /** Each wave role's login, model and effort, for Settings. Waves don't read them yet. */
  waveRoles(): Promise<WaveRole[]>;
  /** Saves one role's choice, checked as an agent's would be, with an effort from the fixed list. `null` puts the role back on the wave's own login. */
  waveRolesSet(role: string, choice: ModelChoice | null): Promise<WaveRole[]>;
  /** Sets the Dock badge from the same Needs you list the page shows. */
  setNeedsBadge(count: number): Promise<void>;
  /** Whether macOS Reduce transparency is on, which WebKit doesn't report to the page. */
  reduceTransparency(): Promise<boolean>;
  onDisplayChanged(listener: () => void): () => void;
  /** Calls `listener` when a probe found something new about a connection; re-read `connectionsList`. */
  onConnectionsChanged(listener: () => void): () => void;
  /** Saves the limits, clamped by the backend, and returns what was saved. */
  runsSetSettings(settings: AgentSettings): Promise<AgentSettings>;
  /** Removes a finished run's worktree. Never forces: unpushed work is refused, in the harness's or git's words. */
  runsCleanup(id: string): Promise<CleanupResult>;
  /** Archives runs that are over; returns the ids archived. A run still going is refused. */
  runsArchive(ids: string[]): Promise<string[]>;
  runsRestore(id: string): Promise<void>;
  /** Which runs `filter` would archive, and how many it keeps out for a draft or Needs you. */
  runsClearPreview(filter: ClearFilter): Promise<ClearPreview>;
  /** Archives what the preview shows, worked out again now. Returns the ids archived. */
  runsClear(filter: ClearFilter): Promise<string[]>;
  /** The worktree folder deleting this archived run could remove, and its size. */
  runsWorktreeInfo(id: string): Promise<WorktreeInfo>;
  /** Deletes an archived run's records, and its worktree inside ~/Gossamr/agents when asked. */
  runsDelete(id: string, removeWorktree: boolean): Promise<DeleteResult>;
  /** Launches again a run whose launch failed before it got a session. */
  runsRetryLaunch(id: string): Promise<Run>;
  /** Called when a run was created or changed. Returns an unsubscribe function. */
  onRunsChanged(listener: (change: RunsChanged) => void): () => void;
  /** Called with a working run's streamed text as it arrives, and with an empty text when its block ended. Returns an unsubscribe function. */
  onRunText(listener: (live: RunText) => void): () => void;
  /** Called with a run id when a notification should open that run. Returns an unsubscribe function. */
  onOpenRun(listener: (runId: string) => void): () => void;
  /** Opens a workstream on a cached ticket, or with no ticket and a title. A ticket that has an open one gets that one back. */
  workstreamsOpen(item: ItemRef | null, title?: string): Promise<Workstream>;
  /** Sets what agents queued in an open workstream run on from now on; `null` goes back to the Settings default. */
  workstreamsSetModel(id: string, choice: ModelChoice | null): Promise<Workstream>;
  /** The signed-in account's workstreams with their stages, newest first; closed ones only when asked for. */
  workstreamsList(includeClosed?: boolean): Promise<WorkstreamView[]>;
  /** Closes a workstream; its runs and drafts stay as they are. */
  workstreamsClose(id: string): Promise<Workstream>;
  /** Reopens a closed workstream as it stood (the Undo of Close, and a closed row's Reopen). Refused when its ticket has another open one by now. */
  workstreamsReopen(id: string): Promise<Workstream>;
  /** The person's "Bring them here": the runs and pending drafts on the workstream's ticket that are in no workstream move into it, audited as `adopted`. Returns what moved, for `workstreamsUndo`. Refused when there are none. */
  workstreamsAdopt(id: string): Promise<Adoptable>;
  /** A workstream's append-only audit, oldest first. */
  workstreamsEvents(id: string): Promise<WorkstreamEvent[]>;
  /** The person pauses an open workstream: nothing wakes Pip in it; its runs carry on. */
  workstreamsPause(id: string): Promise<Workstream>;
  /** The person resumes a workstream, whatever paused it. */
  workstreamsResume(id: string): Promise<Workstream>;
  /** The person dismisses the question Pip asked in a workstream (`pipAsk`); false when none was open. */
  workstreamsDismissAsk(id: string): Promise<boolean>;
  /**
   * The person's Undo of "Bring them here", a moment after it: the runs and drafts it moved go back to General.
   * Allowed only while that change is the last line of the audit and under a minute old; it adds its own `undone` line.
   */
  workstreamsUndo(id: string, undo: WorkstreamUndo): Promise<Workstream>;
  /** The person stops a workstream: pauses it, then stops each of its runs that can be stopped. */
  workstreamsStop(id: string): Promise<{ stopped: number; failed: number }>;
  /** Called when a workstream was opened, closed or changed. Returns an unsubscribe function. */
  onWorkstreamsChanged(listener: (change: WorkstreamsChanged) => void): () => void;
  /** What each signed-in connection follows. */
  watchGet(): Promise<WatchState[]>;
  /** Watches, unwatches (the row goes at once; its cached items are pruned later) or pins containers. The first one watched makes the list the person's own. */
  watchSetContainers(connectionId: string, changes: WatchChange[]): Promise<void>;
  /** One page of every container the tracker has, matching the query, each marked watched or not. */
  watchCatalog(connectionId: string, query: string, cursor?: string | null): Promise<CatalogPage>;
  /** Where the person was involved in the last 90 days, for suggesting what to watch. Kept for a few hours unless `refresh`. */
  watchSuggestions(connectionId: string, refresh?: boolean): Promise<Footprint[]>;
  /** Open items assigned to the person in containers they don't watch. */
  watchUnwatchedAssigned(connectionId: string, refresh?: boolean): Promise<Stray[]>;
  /** Stops suggesting a container until something new is assigned there. */
  watchDismissAssigned(connectionId: string, containerId: string): Promise<void>;
  /** Called when the watch settings changed, by the person or by the app choosing for a small catalog. */
  onWatchChanged(listener: (change: WatchChanged) => void): () => void;
  /** Called when a periodic check finds newly assigned items in unwatched containers. */
  onAssignedElsewhere(listener: (found: AssignedElsewhere) => void): () => void;
  syncNow(): Promise<void>;
  /** The Jira site and account signed in now, with the email and token expiry the person gave. */
  jiraStatus(): Promise<AuthStatus>;
  /** The cloud id a Jira site reports about itself, or null when the person has to give it. Rejects when the site can't be reached. */
  jiraCloudId(site: string): Promise<string | null>;
  /**
   * Checks the token against Jira and, only if it works, keeps it. Without `instanceId` the account is added beside
   * the others; with one it replaces that instance's account, and a different account than it had is signed out
   * completely. An account another instance has is refused.
   */
  jiraConnect(input: TokenSignIn, instanceId?: string): Promise<AuthStatus>;
  openUrl(url: string): Promise<void>;
  /** Starts or adopts the harness unless it was stopped here, and says how it stands; or starts, restarts or stops it. */
  harnessStatus(action?: HarnessAction): Promise<HarnessStatus>;
  /**
   * Moves agents to the harness on `server`, with its client token when it is new, or back to this Mac with null. A
   * server is chosen only once its harness proved the token; otherwise it rejects with why, and agents stay where they ran.
   */
  harnessHome(server: HarnessServer | null, token?: string): Promise<HarnessStatus>;
  /** Called when how the harness stands changed by itself, as when the app's start of it finished. */
  onHarnessChanged(listener: () => void): () => void;
}
