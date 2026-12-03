import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { docFromText } from "../lib/docs";
import { heldNote } from "../lib/proposals";
import type { Proposal, WorkFilter } from "../types";
import { shownKey } from "../lib/shownKey";
import { ProjectFacts, ProjectTag } from "../workspace/ProjectBits";
import { MockBackend } from "./mock";
import { bulkMoves, bulkTargets } from "../workspace/boardLogic";
import { NO_COMMENTS, ONLY_DRAFT_ISSUES, REDACTED_REFUSAL, UNSUPPORTED, unwatchedRepo, waitingForWrite } from "./mockProject";

const ID = "ghproject:acme/7:ada";
const all: WorkFilter = { type: "and", filters: [] };

describe("the mock's GitHub Projects", () => {
  it("shows each item under a key of its own, though every node id of a project starts the same", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    expect(new Set(items.map((i) => i.item.key.slice(0, 20))).size).toBe(1);
    expect(new Set(items.map((i) => shownKey(i.item))).size).toBe(items.length);
    expect(shownKey(items[0].item)).toBe(`…${items[0].item.key.slice(-6)}`);
  });

  it("with GitHub alone has no tracker and no sample, and a project added makes you its login there", async () => {
    const b = new MockBackend({ githubOnly: true });
    expect((await b.connectionsList()).map((c) => c.kind)).not.toContain("mock");
    expect(await b.cacheSearch(all)).toEqual([]);
    expect(await b.cacheMe()).toEqual({ displayName: "ada", accounts: [] });
    await b.githubProjectAdd("Ada", "acme", 7);
    expect(await b.cacheMe()).toEqual({ displayName: "Ada", accounts: [{ connectionId: ID, accountId: "ada" }] });
  });

  it("with GitHub alone opens a workstream with no ticket in GitHub's scope, and in the project's once there is one", async () => {
    const b = new MockBackend({ githubOnly: true });
    expect((await b.workstreamsOpen(null, "Tidy the README")).connectionId).toBe("github:ada");
    await b.githubProjectAdd("ada", "acme", 7);
    expect((await b.workstreamsOpen(null, "Write the changelog")).connectionId).toBe(ID);
  });

  it("lists only the workstreams of a tracker or GitHub account that is still there", async () => {
    const b = new MockBackend({ githubOnly: true });
    const alone = await b.workstreamsOpen(null, "Tidy the README");
    await b.githubProjectAdd("ada", "acme", 7);
    const inProject = await b.workstreamsOpen(null, "Write the changelog");
    const listed = async () => (await b.workstreamsList()).map((v) => v.workstream.id);
    expect(await listed()).toEqual(expect.arrayContaining([alone.id, inProject.id]));
    const project = (await b.connectionsList()).find((c) => c.kind === "githubProject")!;
    await b.connectionRemove(project.instanceId);
    expect(await listed()).toEqual([alone.id]);
  });

  it("moves an item only once its draft is approved, and refuses a comment on a draft issue and any draft on a redacted item", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    const [draftIssue, issue, , redacted] = items;
    const move = await b.proposalsCreate({ type: "transition", item: issue.item, to: "no-status" });
    expect((await b.cacheItem(issue.item))?.status.name).toBe("In Progress");
    await b.proposalsApprove(move.id);
    expect((await b.cacheItem(issue.item))?.status.name).toBe("No Status");
    await expect(b.proposalsCreate({ type: "comment", item: draftIssue.item, body: docFromText("Hi") })).rejects.toThrow(NO_COMMENTS);
    await expect(b.proposalsCreate({ type: "transition", item: redacted.item, to: "opt_done" })).rejects.toThrow(REDACTED_REFUSAL);
    await expect(b.pipDraft({ type: "comment", item: draftIssue.item, body: docFromText("Hi") }, null, "r1")).rejects.toThrow(NO_COMMENTS);
    await expect(b.pipDraft({ type: "update", item: issue.item, patch: { assignee: null, parent: null, priority: "high" } }, null, "r1")).rejects.toThrow(UNSUPPORTED);
  });

  it("leaves a redacted item out of a bulk move, which drafts the items after it", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    const [container] = (await b.cacheContainers()).filter((c) => c.ref.connectionId === ID);
    const marked = [items[0], items[3], items[4]];
    expect(marked.map((i) => i.project?.content)).toEqual(["draftIssue", "redacted", "issue"]);
    const workflowOf = () => container.workflow;
    expect(bulkTargets([items[3]], workflowOf)).toEqual([]);
    expect(bulkTargets(marked, workflowOf).find((t) => t.name === "In Progress")?.count).toBe(2);
    const { moves, skipped } = bulkMoves(marked, workflowOf, "In Progress");
    expect(skipped).toEqual([items[3]]);
    for (const m of moves) await b.proposalsCreate({ type: "transition", item: m.item.item, to: m.to.id });
    expect(moves.map((m) => m.item.item.key)).toEqual([items[0].item.key, items[4].item.key]);
  });

  it("makes a draft issue or an issue in a repository its login watches, and turns a draft issue into an issue that keeps its key", async () => {
    const b = new MockBackend({ githubRepos: 3 });
    await b.githubProjectAdd("ada", "acme", 7);
    const repos = (await b.connectionsList()).find((c) => c.id === ID)!.repos!;
    expect(repos.length).toBeGreaterThan(0);
    const [container] = (await b.cacheContainers()).filter((c) => c.ref.connectionId === ID);
    const fields = (repo: string | null) => ({ title: "Sketch the export", body: docFromText(""), kind: "task" as const, assignee: null, parent: null, priority: null, labels: [], repo });
    await expect(b.proposalsCreate({ type: "create", container: container.ref, fields: fields("acme/elsewhere"), link: null })).rejects.toThrow(unwatchedRepo("acme/elsewhere", "ada"));
    await expect(b.proposalsCreate({ type: "create", container: container.ref, fields: { ...fields(null), labels: ["bug"] }, link: null })).rejects.toThrow(UNSUPPORTED);

    const draft = await b.proposalsCreate({ type: "create", container: container.ref, fields: fields(null), link: null });
    await expect(b.proposalsEdit(draft.id, { type: "create", repo: "acme/elsewhere" })).rejects.toThrow(unwatchedRepo("acme/elsewhere", "ada"));
    const [made] = (await b.proposalsApprove(draft.id)).created;
    expect((await b.cacheItem(made))?.project?.content).toBe("draftIssue");
    const issue = await b.proposalsCreate({ type: "create", container: container.ref, fields: fields(repos[0]), link: null });
    expect((await b.cacheItem((await b.proposalsApprove(issue.id)).created[0]))?.project?.reference).toMatch(new RegExp(`^${repos[0]}#`));

    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    const issueItem = items.find((i) => i.project?.content === "issue")!;
    await expect(b.proposalsCreate({ type: "convert", item: issueItem.item, repo: repos[0] })).rejects.toThrow(ONLY_DRAFT_ISSUES);
    await expect(b.proposalsCreate({ type: "convert", item: made, repo: "" })).rejects.toThrow(unwatchedRepo("", "ada"));
    const convert = await b.proposalsCreate({ type: "convert", item: made, repo: repos[0] });
    expect((await b.cacheItem(made))?.project?.content).toBe("draftIssue");
    await b.proposalsApprove(convert.id);
    const now = await b.cacheItem(made);
    expect([now?.item.key, now?.project?.content]).toEqual([made.key, "issue"]);
  });

  it("reads back the comments on an item's issue, the one it had and the one you approved", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const [, issue] = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    expect(await b.cacheComments(issue.item)).toHaveLength(1);
    await b.proposalsApprove((await b.proposalsCreate({ type: "comment", item: issue.item, body: docFromText("On it") })).id);
    expect((await b.cacheComments(issue.item)).map((c) => [c.author.accountId, c.body.blocks.length > 0])).toEqual([["ann", true], ["ada", true]]);
  });

  it("adds a project under the id the desktop makes, and refuses it twice", async () => {
    const b = new MockBackend();
    expect(await b.githubProjectAdd("Ada", "Acme", 7)).toBe(ID);
    await expect(b.githubProjectAdd("ada", "acme", 7)).rejects.toThrow("You already have acme/7 as ada.");
  });

  it("lists it under Tickets, and its items in the project's columns", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const row = (await b.connectionsList()).find((c) => c.id === ID)!;
    expect([row.kind, row.account, row.held]).toEqual(["githubProject", "ada", undefined]);
    const [container] = (await b.cacheContainers()).filter((c) => c.ref.connectionId === ID);
    expect(container.workflow.statuses.map((s) => s.name)).toEqual(["No Status", "Todo", "In Progress", "Done"]);
    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    expect(items.map((i) => [i.project?.content, i.status.name])).toEqual([
      ["draftIssue", "Todo"],
      ["issue", "In Progress"],
      ["pullRequest", "Done"],
      ["redacted", "No Status"],
      ["issue", "Done"],
    ]);
    expect(items.every((i) => i.item.key === i.item.externalId && i.item.key.startsWith("PVTI_"))).toBe(true);
    expect(await b.cacheItem(items[1].item)).toEqual(items[1]);
  });

  it("hides its items while it is off, as the desktop hides an off connection's", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const row = (await b.connectionsList()).find((c) => c.id === ID)!;
    await b.connectionSetEnabled(row.instanceId, false);
    expect((await b.connectionsList()).find((c) => c.id === ID)!.enabled).toBe(false);
    expect((await b.cacheSearch(all)).some((i) => i.item.connectionId === ID)).toBe(false);
    await b.connectionSetEnabled(row.instanceId, true);
    expect((await b.cacheSearch(all)).some((i) => i.item.connectionId === ID)).toBe(true);
  });

  it("keeps the field you pick, and forgets the project and its items when removed", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    await b.githubProjectField(ID, " Priority ");
    const row = (await b.connectionsList()).find((c) => c.id === ID)!;
    expect(row.field).toBe("Priority");
    await b.connectionRemove(row.instanceId);
    expect((await b.connectionsList()).some((c) => c.id === ID)).toBe(false);
    expect((await b.cacheSearch(all)).some((i) => i.item.connectionId === ID)).toBe(false);
  });

  it("holds a draft on one of its items while its token can only read, in the words the desktop refuses it with", async () => {
    const b = new MockBackend({ projectScope: "read" });
    await b.githubProjectAdd("ada", "acme", 7);
    const [item] = await b.cacheSearch(all).then((all) => all.filter((i) => i.item.connectionId === ID));
    const draft = { state: { type: "pending" }, intent: { type: "transition", item: item.item, to: "opt_done" } } as unknown as Proposal;
    expect(heldNote(draft, await b.connectionsList())).toBe(`${waitingForWrite("ada")} This draft waits until then.`);
  });
});

describe("a project item on a card and in the peek", () => {
  it("shows owner/repo#n beside the key once it has an issue, the kind while it is a draft, and whether it is archived", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    expect(renderToStaticMarkup(<ProjectTag project={items[0].project} />)).toContain("Draft issue");
    expect(renderToStaticMarkup(<ProjectTag project={items[1].project} />)).toContain("acme/shop#12");
    expect(renderToStaticMarkup(<ProjectTag project={items[4].project} />)).toContain("Archived");
    expect(renderToStaticMarkup(<ProjectTag project={undefined} />)).toBe("");
  });

  it("names its state on GitHub and its other fields, and says why a redacted one shows nothing", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    const pull = renderToStaticMarkup(<ProjectFacts project={items[2].project} />);
    expect(pull).toContain("Merged on GitHub");
    expect(pull).toContain("Size: Small");
    expect(renderToStaticMarkup(<ProjectFacts project={items[3].project} />)).toContain("in a repository this login can");
  });
});
