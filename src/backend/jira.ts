import type { ClearFilter, ClearPreview, DeleteResult, LandingMode, PrLanding, RepoLanding, Wave, WaveAction, WorktreeInfo } from "../types";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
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
  CodeRef,
  ConnectionInfo,
  DevLink,
  DevLinksChanged,
  GhAccounts,
  WorkComment,
  WorkContainer,
  WorkIdentity,
  WorkMove,
  FeedPage,
  FeedQuery,
  Footprint,
  PullRequestDetail,
  ReviewAccess,
  PullDiff,
  Stray,
  WatchChange,
  WatchChanged,
  WatchState,
  WorkEvent,
  WorkFilter,
  WorkItem,
  Workstream,
  WorkstreamEvent,
  WorkstreamUndo,
  WorkstreamView,
  WorkstreamsChanged,
} from "../types";
import { auth, type TokenSignIn } from "./auth";
import type { Driver } from "../lib/models";
import { EVENTS, onChanged } from "./events";
import type { Backend, ReadScope } from "./types";

/**
 * Talks to the Rust core, which syncs Jira into a local SQLite cache and ticks a `snapshot` event on every change.
 */
export class JiraBackend implements Backend {
  readonly kind = "jira" as const;

  subscribe(listener: () => void) {
    const pending = listen<null>(EVENTS.snapshot, () => listener());
    return () => void pending.then((unlisten) => unlisten());
  }

  mentionable(item: ItemRef, query: string) {
    return invoke<Person[]>("mentionable", { item, query });
  }

  setUnread(connectionId: string, id: string, unread: boolean) {
    return invoke<void>("set_unread", { connectionId, id, unread });
  }

  cacheSearch(filter: WorkFilter, opts: ReadScope = {}) {
    return invoke<WorkItem[]>("cache_search", { filter, includeUnwatched: opts.includeUnwatched ?? false });
  }

  cacheItem(item: ItemRef) {
    return invoke<WorkItem | null>("cache_item", { item, live: false });
  }

  peekItem(item: ItemRef) {
    return invoke<WorkItem | null>("cache_item", { item, live: true });
  }

  cacheContainers(opts: ReadScope = {}) {
    return invoke<WorkContainer[]>("cache_containers", { includeUnwatched: opts.includeUnwatched ?? false });
  }

  cachePeople() {
    return invoke<Person[]>("cache_people");
  }

  cacheMe() {
    return invoke<WorkIdentity>("cache_me");
  }

  cacheComments(item: ItemRef, refresh: boolean) {
    return invoke<WorkComment[]>("cache_comments", { item, refresh });
  }

  cacheTransitions(item: ItemRef) {
    return invoke<WorkMove[]>("cache_transitions", { item });
  }

  connectionsList(refresh = false) {
    return invoke<ConnectionInfo[]>("connections_list", { refresh });
  }

  connectionOpenTerminal(instanceId: string) {
    return invoke<void>("connection_open_terminal", { instanceId });
  }

  providerRevealFolder(instanceId: string) {
    return invoke<void>("provider_reveal_folder", { instanceId });
  }

  providerKinds() {
    return invoke<ProviderKind[]>("provider_kinds");
  }

  providerAdd(driver: Driver, displayName: string, configDir?: string) {
    return invoke<ConnectionInfo>("provider_add", { driver, displayName, configDir });
  }

  connectionRename(instanceId: string, displayName: string) {
    return invoke<void>("connection_rename", { instanceId, displayName });
  }

  connectionSetEnabled(instanceId: string, enabled: boolean) {
    return invoke<void>("connection_set_enabled", { instanceId, enabled });
  }

  connectionRemove(instanceId: string) {
    return invoke<void>("connection_remove", { instanceId });
  }

  githubConnect(login?: string) {
    return invoke<ConnectionInfo>("github_connect", { login });
  }

  githubProjectAdd(login: string, owner: string, number: number) {
    return invoke<string>("github_project_add", { login, owner, number });
  }

  githubProjectField(connectionId: string, field: string | null) {
    return invoke<void>("github_project_field", { connectionId, field });
  }
  landingSettings(connectionId: string) {
    return invoke<RepoLanding[]>("landing_settings", { connectionId });
  }

  wavesList() {
    return invoke<Wave[]>("waves_list");
  }

  wavesAct(id: string, action: WaveAction) {
    return invoke<void>("waves_act", { id, action });
  }

  waveMerge(id: string, pr: string, sha: string) {
    return invoke<PrLanding>("wave_merge", { id, pr, sha });
  }

  setLandingSettings(connectionId: string, repo: string, mode: LandingMode, reviewBot: string | null) {
    return invoke<void>("set_landing_settings", { connectionId, repo, mode, reviewBot });
  }


  githubAccounts() {
    return invoke<GhAccounts>("github_gh_accounts");
  }

  githubOpenLogin() {
    return invoke<void>("github_open_login");
  }

  devLinks(item: ItemRef) {
    return invoke<DevLink[]>("dev_links", { item, live: false });
  }

  devLinksLive(item: ItemRef) {
    return invoke<DevLink[]>("dev_links", { item, live: true });
  }

  onDevLinksChanged(listener: (change: DevLinksChanged) => void) {
    return onChanged("devLinks", listener);
  }

  codePullRequest(reference: CodeRef) {
    return invoke<PullRequestDetail>("code_pull_request", { reference });
  }

  codePullDiff(connectionId: string, repo: string, number: number) {
    return invoke<PullDiff>("code_pull_diff", { connectionId, repo, number });
  }

  codeReviewAccess(connectionId: string, repo: string) {
    return invoke<ReviewAccess>("code_review_access", { connectionId, repo });
  }

  cacheEvents(item: ItemRef) {
    return invoke<WorkEvent[]>("cache_events", { item });
  }

  cacheFeed(query: FeedQuery) {
    return invoke<FeedPage>("cache_feed", { query });
  }

  cacheFeedUnread(kinds?: FeedQuery["kinds"]) {
    return invoke<number>("cache_feed_unread", { kinds });
  }

  onCacheChanged(listener: (change: CacheChanged) => void) {
    return onChanged("cache", listener);
  }

  proposalsList(query: ProposalQuery = {}) {
    return invoke<Proposal[]>("proposals_list", { query });
  }

  proposalsCreate(intent: Intent, label: string | null = null) {
    return invoke<Proposal>("proposals_create", { intent, label });
  }

  proposalsEdit(id: string, edit: ProposalEdit) {
    return invoke<Proposal>("proposals_edit", { id, edit });
  }

  proposalsSkip(id: string) {
    return invoke<Proposal>("proposals_skip", { id, undo: false });
  }

  proposalsUnskip(id: string) {
    return invoke<Proposal>("proposals_skip", { id, undo: true });
  }

  proposalsApprove(id: string) {
    return invoke<Proposal>("proposals_approve", { id });
  }

  proposalsPostReview(id: string, revisions: number, postAnyway = false) {
    return invoke<Proposal>("proposals_post_review", { id, revisions, postAnyway });
  }

  onProposalsChanged(listener: (change: ProposalsChanged) => void) {
    return onChanged("proposals", listener);
  }

  runsList(query: RunQuery = {}) {
    return invoke<Run[]>("runs_list", { query });
  }

  runsStop(id: string) {
    return invoke<Run>("runs_stop", { id });
  }

  runsSetModel(id: string, choice: ModelChoice) {
    return invoke<Run>("runs_set_model", { id, choice });
  }

  runsAnswer(id: string, text: string, options?: { tookBack?: boolean }) {
    return invoke<Run>("runs_answer", { id, text, tookBack: options?.tookBack ?? false });
  }

  runsAnswerPermission(id: string, request: string, decision: "allow" | "deny") {
    return invoke<Run>("runs_answer_permission", { id, request, decision });
  }

  runsStopAll() {
    return invoke<{ stopped: number; failed: number; waiting: number }>("runs_stop_all");
  }

  runsAttach(id: string) {
    return invoke<void>("runs_open_terminal", { id, purpose: { type: "session" } });
  }

  runsTakeOver(id: string) {
    return invoke<void>("runs_open_terminal", { id, purpose: { type: "takeOver" } });
  }

  runsResumeCommand(id: string) {
    return invoke<string>("runs_resume_command", { id });
  }

  runsTakeBack(id: string) {
    return invoke<Run>("runs_take_back", { id });
  }

  runsSignIn(id: string) {
    return invoke<void>("runs_open_terminal", { id, purpose: { type: "signIn" } });
  }

  runsOutcome(id: string) {
    return invoke<RunOutcome>("runs_outcome", { id });
  }

  runsEvents(id: string) {
    return invoke<RunEvent[]>("runs_events", { id });
  }

  runsStartNow(id: string) {
    return invoke<Run>("runs_start", { id, retry: false });
  }

  runsKeepRunning() {
    return invoke<number>("runs_keep_running");
  }

  revealPath(path: string) {
    return revealItemInDir(path);
  }

  runsRevealWorkFolder() {
    return invoke<void>("runs_reveal_work_folder");
  }

  runsSettings() {
    return invoke<AgentSettings>("agent_settings", { settings: null });
  }

  runsWorkFolderGit() {
    return invoke<WorkFolderGit | null>("agent_work_folder_git");
  }

  providerModels(instanceId: string) {
    return invoke<ModelOption[]>("provider_models", { instanceId });
  }

  providerAddModel(instanceId: string, model: string) {
    return invoke<ModelOption[]>("provider_add_model", { instanceId, model });
  }

  modelDefaults() {
    return invoke<ModelDefaults>("model_defaults", { set: null });
  }

  modelSetDefaults(defaults: ModelDefaults) {
    return invoke<ModelDefaults>("model_defaults", { set: defaults });
  }

  waveRoles() {
    return invoke<WaveRole[]>("wave_roles", { set: null });
  }

  waveRolesSet(role: string, choice: ModelChoice | null) {
    return invoke<WaveRole[]>("wave_roles", { set: { role, choice } });
  }

  reduceTransparency() {
    return invoke<boolean>("reduce_transparency");
  }

  onConnectionsChanged(listener: () => void) {
    return onChanged("connections", () => listener());
  }

  onDisplayChanged(listener: () => void) {
    return onChanged("display", () => listener());
  }

  setNeedsBadge(count: number) {
    return invoke<void>("set_needs_badge", { count });
  }

  runsSetSettings(settings: AgentSettings) {
    return invoke<AgentSettings>("agent_settings", { settings });
  }

  runsCleanup(id: string) {
    return invoke<CleanupResult>("runs_cleanup", { id });
  }

  runsArchive(ids: string[]) {
    return invoke<string[]>("runs_archive", { ids, restore: false });
  }

  runsRestore(id: string) {
    return invoke<string[]>("runs_archive", { ids: [id], restore: true }).then(() => {});
  }

  runsClearPreview(filter: ClearFilter) {
    return invoke<ClearPreview>("runs_clear_preview", { filter });
  }

  runsClear(filter: ClearFilter) {
    return invoke<string[]>("runs_clear", { filter });
  }

  runsWorktreeInfo(id: string) {
    return invoke<WorktreeInfo>("runs_worktree_info", { id });
  }

  runsDelete(id: string, removeWorktree: boolean) {
    return invoke<DeleteResult>("runs_delete", { id, removeWorktree });
  }

  runsRetryLaunch(id: string) {
    return invoke<Run>("runs_start", { id, retry: true });
  }

  onRunsChanged(listener: (change: RunsChanged) => void) {
    return onChanged("runs", listener);
  }

  onRunText(listener: (live: RunText) => void) {
    return onChanged("liveText", (change) => change.live && listener(change.live));
  }

  onOpenRun(listener: (runId: string) => void) {
    const pending = listen<{ runId: string }>(EVENTS.openRun, (e) => listener(e.payload.runId));
    return () => void pending.then((unlisten) => unlisten());
  }

  workstreamsOpen(item: ItemRef | null, title?: string) {
    return invoke<Workstream>("workstreams_open", { item, title: title ?? null });
  }

  workstreamsSetModel(id: string, choice: ModelChoice | null) {
    return invoke<Workstream>("workstreams_set_model", { id, choice });
  }

  workstreamsList(includeClosed = false) {
    return invoke<WorkstreamView[]>("workstreams_list", { includeClosed });
  }

  workstreamsClose(id: string) {
    return invoke<Workstream>("workstreams_set_state", { id, state: "close" });
  }
  workstreamsReopen(id: string) {
    return invoke<Workstream>("workstreams_set_state", { id, state: "reopen" });
  }
  workstreamsAdopt(id: string) {
    return invoke<Adoptable>("workstreams_adopt", { id });
  }

  workstreamsEvents(id: string) {
    return invoke<WorkstreamEvent[]>("workstreams_events", { id });
  }

  workstreamsPause(id: string) {
    return invoke<Workstream>("workstreams_set_state", { id, state: "pause" });
  }

  workstreamsResume(id: string) {
    return invoke<Workstream>("workstreams_set_state", { id, state: "resume" });
  }

  workstreamsDismissAsk(id: string) {
    return invoke<boolean>("workstreams_dismiss_ask", { id });
  }

  workstreamsUndo(id: string, undo: WorkstreamUndo) {
    return invoke<Workstream>("workstreams_undo", { id, undo });
  }

  workstreamsStop(id: string) {
    return invoke<{ stopped: number; failed: number }>("workstreams_stop", { id });
  }

  onWorkstreamsChanged(listener: (change: WorkstreamsChanged) => void) {
    return onChanged("workstreams", listener);
  }

  watchGet() {
    return invoke<WatchState[]>("watch_get");
  }

  watchSetContainers(connectionId: string, changes: WatchChange[]) {
    return invoke<void>("watch_set", { connectionId, changes });
  }

  watchCatalog(connectionId: string, query: string, cursor: string | null = null) {
    return invoke<CatalogPage>("watch_catalog", { connectionId, query, cursor });
  }

  watchSuggestions(connectionId: string, refresh = false) {
    return invoke<Footprint[]>("watch_suggestions", { connectionId, refresh });
  }

  watchUnwatchedAssigned(connectionId: string, refresh = false) {
    return invoke<Stray[]>("watch_unwatched_assigned", { connectionId, refresh });
  }

  watchDismissAssigned(connectionId: string, containerId: string) {
    return invoke<void>("watch_dismiss_assigned", { connectionId, containerId });
  }

  onWatchChanged(listener: (change: WatchChanged) => void) {
    return onChanged("watch", listener);
  }

  onAssignedElsewhere(listener: (found: AssignedElsewhere) => void) {
    return onChanged("assignedElsewhere", ({ connectionId, strays }) => listener({ connectionId, strays: strays ?? [] }));
  }

  syncNow() {
    return invoke<void>("sync_now");
  }

  jiraStatus() {
    return auth.status();
  }

  jiraCloudId(site: string) {
    return auth.cloudId(site);
  }

  jiraConnect(input: TokenSignIn, instanceId?: string) {
    return auth.connect(input, instanceId);
  }

  openUrl(url: string) {
    return openUrl(url);
  }

  harnessStatus(action?: HarnessAction) {
    return invoke<HarnessStatus>("harness_status", { action: action ?? null });
  }

  harnessHome(server: HarnessServer | null, token?: string) {
    return invoke<HarnessStatus>("harness_home", { server, token: token ?? null });
  }

  onHarnessChanged(listener: () => void) {
    return onChanged("harness", () => listener());
  }
}
