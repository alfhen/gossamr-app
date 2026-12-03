import { docFromText } from "../lib/docs";
import { compileFilter } from "../lib/filter";
import { targetOf } from "../lib/proposals";
import type { ConnectionInfo, Intent, ItemRef, ProjectItem, StatusDef, WorkContainer, WorkFilter, WorkItem } from "../types";

/** Node ids as GitHub makes them: every item of a project shares the start. */
const ID = "PVTI_lADOBx9kQs4AxYz7zgRm1";
const NO_STATUS: StatusDef = { id: "no-status", name: "No Status", category: "todo" };
const OPTIONS: StatusDef[] = [
  { id: "opt_todo", name: "Todo", category: "todo" },
  { id: "opt_doing", name: "In Progress", category: "active" },
  { id: "opt_done", name: "Done", category: "done" },
];

/** What the desktop's project tracker says when it refuses a draft (`github_project::write`). */
export const REDACTED_REFUSAL = "That item is in a repository this login can't see, so nothing was written to it.";
export const NO_COMMENTS = "A draft issue has no comments on GitHub, so nothing was written.";
export const UNSUPPORTED = "Gossamr can't make that change to a GitHub Project yet, so nothing was written.";

/** What `github_project`'s `waiting_for_write` says, for a project read with `read:project` alone. */
export const waitingForWrite = (login: string) => `${login} can read this project but not change it. Run \`gh auth switch -u ${login}\`, then \`gh auth refresh -s project\`, in Terminal.`;

/** A GitHub Project as the desktop reads it: one container whose columns are No Status and the Status options, and its items keyed by node id. */
export class MockProject {
  readonly connectionId: string;
  readonly container: WorkContainer;
  /** The single-select field you picked for the columns. */
  field: string | null = null;
  enabled = true;
  /** The token has `read:project` alone, so drafts wait for the `project` scope. */
  readOnly = false;
  private readonly items: WorkItem[];
  /** Adding reads the project once, which is its one sync in the mock. */
  private readonly syncedAt = new Date().toISOString();

  constructor(
    readonly login: string,
    readonly owner: string,
    readonly number: number,
  ) {
    this.connectionId = `ghproject:${owner.toLowerCase()}/${number}:${login.toLowerCase()}`;
    const ref = { connectionId: this.connectionId, externalId: `${owner.toLowerCase()}/${number}` };
    this.container = { ref, key: ref.externalId, name: "Roadmap", workflow: { statuses: [NO_STATUS, ...OPTIONS], transitions: { kind: "any" } } };
    const at = new Date(Date.now() - 3600_000).toISOString();
    const item = (id: string, title: string, status: StatusDef, project: ProjectItem, body = ""): WorkItem => ({
      item: { connectionId: this.connectionId, externalId: id, key: id },
      container: ref,
      kind: "task",
      title,
      body: docFromText(body),
      status,
      assignee: null,
      reporter: null,
      priority: null,
      parent: null,
      labels: [],
      created: at,
      updated: at,
      links: [],
      commentCount: 0,
      lastCommenter: null,
      extra: null,
      project,
    });
    const content = (kind: ProjectItem["content"], number: number | null, state: string | null, archived = false, repo = "acme/shop"): ProjectItem => ({
      content: kind,
      reference: number ? `${repo}#${number}` : null,
      url: number ? `https://github.com/${repo}/${kind === "pullRequest" ? "pull" : "issues"}/${number}` : null,
      state,
      archived,
      fields: number ? [["Size", "Small"]] : [],
    });
    this.items = [
      item(`${ID}Nf0`, "Sketch the import screen", OPTIONS[0], content("draftIssue", null, null), "A first pass, before it has a repository."),
      item(`${ID}Ok8`, "Import fails on large files", OPTIONS[1], content("issue", 12, "open"), "Files over 2 MB stop halfway."),
      item(`${ID}P2w`, "Stream the import", OPTIONS[2], content("pullRequest", 1342, "merged", false, "acme/storefront-platform")),
      item(`${ID}Qa4`, "You can't see this item", NO_STATUS, content("redacted", null, null)),
      item(`${ID}Rz6`, "Old spike", OPTIONS[2], content("issue", 9, "closed", true)),
    ];
  }

  search(filter: WorkFilter): WorkItem[] {
    return this.items.filter(compileFilter(filter, this.items, { me: [], now: Date.now(), needsMe: new Set() }));
  }

  item(ref: ItemRef): WorkItem | null {
    return ref.connectionId === this.connectionId ? (this.items.find((i) => i.item.externalId === ref.externalId) ?? null) : null;
  }

  /** Why a draft on one of the project's items can't be made, as the desktop refuses it, or null. */
  refusal(intent: Intent): string | null {
    const ref = targetOf(intent);
    const target = ref ? this.item(ref) : null;
    if (target?.project?.content === "redacted") return REDACTED_REFUSAL;
    if (intent.type === "comment" && target?.project?.content === "draftIssue") return NO_COMMENTS;
    if (target?.project && intent.type !== "transition" && intent.type !== "comment") return UNSUPPORTED;
    return null;
  }

  /** An approved move sets the item's column, and a comment goes on its issue or pull request. Nothing else is written. */
  apply(intent: Intent) {
    const refused = this.refusal(intent);
    if (refused) throw new Error(refused);
    if (intent.type === "transition") {
      const target = this.item(intent.item);
      const to = this.container.workflow.statuses.find((s) => s.id === intent.to);
      if (!target || !to) throw new Error("Status has no such option now, so nothing was written.");
      target.status = to;
    } else if (intent.type !== "comment") throw new Error(UNSUPPORTED);
  }

  info(): ConnectionInfo {
    const [owner, number] = [this.owner.toLowerCase(), this.number];
    return {
      id: this.connectionId,
      instanceId: `ghproject-${owner}-${number}-${this.login.toLowerCase()}`,
      displayName: this.container.name,
      enabled: this.enabled,
      kind: "githubProject",
      workspace: this.container.name,
      url: "",
      account: this.login,
      lastSyncAt: this.syncedAt,
      syncing: false,
      error: null,
      transient: false,
      reauth: false,
      status: null,
      rechecking: false,
      ...(this.readOnly ? { held: waitingForWrite(this.login) } : {}),
      ...(this.field ? { field: this.field } : {}),
    };
  }
}
