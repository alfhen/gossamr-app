import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { heldNote } from "../lib/proposals";
import type { Proposal, WorkFilter } from "../types";
import { ProjectFacts, ProjectTag, shownKey } from "../workspace/ProjectBits";
import { MockBackend } from "./mock";
import { waitingForWrite } from "./mockProject";

const ID = "ghproject:acme/7:ada";
const all: WorkFilter = { type: "and", filters: [] };

describe("the mock's GitHub Projects", () => {
  it("shows each item under a key of its own, though every node id of a project starts the same", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const items = (await b.cacheSearch(all)).filter((i) => i.item.connectionId === ID);
    expect(new Set(items.map((i) => i.item.key.slice(0, 20))).size).toBe(1);
    expect(new Set(items.map(shownKey)).size).toBe(items.length);
    expect(shownKey(items[0])).toBe(`…${items[0].item.key.slice(-6)}`);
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

  it("adds a project under the id the desktop makes, and refuses it twice", async () => {
    const b = new MockBackend();
    expect(await b.githubProjectAdd("Ada", "Acme", 7)).toBe(ID);
    await expect(b.githubProjectAdd("ada", "acme", 7)).rejects.toThrow("You already have acme/7 as ada.");
  });

  it("lists it under Tickets with drafts waiting for the project scope, and its items in the project's columns", async () => {
    const b = new MockBackend();
    await b.githubProjectAdd("ada", "acme", 7);
    const row = (await b.connectionsList()).find((c) => c.id === ID)!;
    expect([row.kind, row.account, row.held]).toEqual(["githubProject", "ada", waitingForWrite("ada")]);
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

  it("holds a draft on one of its items, in the words the desktop refuses it with", async () => {
    const b = new MockBackend();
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
