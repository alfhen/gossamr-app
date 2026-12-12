import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MockBackend } from "../backend/mock";
import { docFromText } from "../lib/docs";
import { EARLIER_MAY_HAVE_WRITTEN } from "../lib/proposals";
import type { ContainerRef, Proposal, WorkContainer } from "../types";
import { useWorkspace } from "../workspaceStore";
import { DraftPeekView, pushCreated, type DraftPeekViewProps } from "./DraftPeek";
import { collapsible, createdItemKey, docMentions, draftAfter, draftFacts, draftIdOf, draftItem, draftKey, draftSections, editFor, fieldsOf, placeOf, showsAsDraftTicket, waitingCreates } from "./draftTicket";
import { DraftPreview } from "./DraftPreview";
import { useTabs } from "./tabsStore";
import { useToasts } from "./toasts";

const container = (id: string): ContainerRef => ({ connectionId: "mock", externalId: id });

const create = (over: Partial<Proposal> = {}) =>
  ({
    id: "p1",
    createdAt: "2026-09-30T10:00:00Z",
    updatedAt: "2026-09-30T10:00:00Z",
    origin: { type: "chat", requestId: "r" },
    createdBy: "pip",
    intent: {
      type: "create",
      container: container("DEVOPS"),
      fields: { title: "Rotate the keys", body: docFromText("Do it before Friday."), kind: "task", assignee: null, parent: null, priority: null, labels: [] },
      link: null,
    },
    label: null,
    basis: null,
    state: { type: "pending" },
    revisions: [],
    created: [],
    error: null,
    ...over,
  }) as Proposal & { intent: Extract<Proposal["intent"], { type: "create" }> };

beforeEach(() => vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} }));

describe("draft selection keys", () => {
  it("never read as an item key and give back the proposal id", () => {
    expect(draftKey("p1")).toBe("draft:p1");
    expect(draftIdOf(draftKey("p1"))).toBe("p1");
    expect(draftIdOf("mock:DEVOPS-1")).toBeNull();
    expect(draftIdOf(null)).toBeNull();
  });

  it("is what showing a draft selects, from any screen", () => {
    useTabs.setState({ route: "activity", selected: "mock:CA-1" });
    useTabs.getState().setRoute("workspace");
    useTabs.getState().select(draftKey("p1"));
    expect(useTabs.getState()).toMatchObject({ route: "workspace", selected: "draft:p1" });
  });
});

describe("which sections a draft ticket has", () => {
  it("keeps the description and hides everything that needs a ticket that exists", () => {
    expect(draftSections()).toEqual({ description: true, subtasks: false, links: false, development: false, comments: false, history: false, drafts: false });
  });

  it("shows only create drafts that are open or just created", () => {
    expect(showsAsDraftTicket(create())).toBe(true);
    expect(showsAsDraftTicket(create({ state: { type: "applied" } }))).toBe(true);
    expect(showsAsDraftTicket(create({ state: { type: "skipped" } }))).toBe(false);
    expect(showsAsDraftTicket(create({ state: { type: "retired", reason: "x" } }))).toBe(false);
    expect(showsAsDraftTicket({ ...create(), intent: { type: "transition", item: { connectionId: "mock", externalId: "A-1", key: "A-1" }, to: "x" } })).toBe(false);
    expect(showsAsDraftTicket(undefined)).toBe(false);
  });

  it("stands in for an item keyed NEW whose id cannot be looked up", () => {
    const item = draftItem(create());
    expect(item.item.key).toBe("NEW");
    expect(item.title).toBe("Rotate the keys");
    expect(draftIdOf(item.item.externalId)).toBe("p1");
  });
});

describe("the edit a change becomes", () => {
  const p = create();
  const same = fieldsOf(p);

  it("is nothing when nothing changed, however the text is padded", () => {
    expect(editFor(p, same)).toBeNull();
    expect(editFor(p, { ...same, title: "  Rotate the keys ", body: "Do it before Friday.\n" })).toBeNull();
  });

  it("keeps the current title while the field is blank mid-edit, since a blank one is refused", () => {
    expect(editFor(p, { ...same, title: "  " })).toBeNull();
    expect(editFor(p, { ...same, title: "", kind: "bug" })).toEqual({ type: "create", kind: "bug" });
  });

  it("names only what changed", () => {
    expect(editFor(p, { ...same, title: "Rotate the API keys" })).toEqual({ type: "create", title: "Rotate the API keys" });
    expect(editFor(p, { ...same, kind: "bug" })).toEqual({ type: "create", kind: "bug" });
    expect(editFor(p, { ...same, container: container("WEB") })).toEqual({ type: "create", container: container("WEB") });
    expect(editFor(p, { ...same, repo: "acme/shop" })).toEqual({ type: "create", repo: "acme/shop" });
  });

  it("sends the description with the mentions still in it", () => {
    const sam = { accountId: "sam", name: "Sam" };
    const edit = editFor(p, { ...same, body: "Ask @Sam first", mentions: [sam, { accountId: "gone", name: "Gone" }] });
    expect(edit).toEqual({ type: "create", body: "Ask @Sam first", mentions: [sam] });
  });

  it("keeps the mentions already in the description when its text is edited", () => {
    const sam = { type: "mention" as const, person: { connectionId: "mock", accountId: "sam" }, name: "Sam" };
    const body = { blocks: [{ type: "paragraph" as const, content: [sam, { type: "text" as const, text: " please look", marks: [] }] }, { type: "quote" as const, content: [{ type: "paragraph" as const, content: [sam] }] }] };
    expect(docMentions(body)).toEqual([{ accountId: "sam", name: "Sam" }]);
    const withMention = create();
    withMention.intent.fields.body = body;
    const f = fieldsOf(withMention);
    expect(f.body).toBe("@Sam please look\n\n@Sam");
    expect(editFor(withMention, { ...f, body: "@Sam please look soon" })).toEqual({ type: "create", body: "@Sam please look soon", mentions: [{ accountId: "sam", name: "Sam" }] });
  });

  it("finds mentions inside list items", () => {
    const ida = { type: "mention" as const, person: { connectionId: "mock", accountId: "ida" }, name: "Ida" };
    const list = { type: "list" as const, ordered: false, items: [[{ type: "paragraph" as const, content: [ida] }]] };
    expect(docMentions({ blocks: [list] })).toEqual([{ accountId: "ida", name: "Ida" }]);
  });

  it("reads the real ticket of an applied draft by its key", () => {
    expect(createdItemKey(create())).toBeNull();
    expect(createdItemKey(create({ state: { type: "applied" }, created: [{ connectionId: "mock", externalId: "DEVOPS-9", key: "DEVOPS-9" }] }))).toBe("mock:DEVOPS-9");
  });
});

describe("the draft ticket in the peek sheet", () => {
  const containers: WorkContainer[] = [
    { ref: container("DEVOPS"), key: "DEVOPS", name: "DevOps", workflow: { statuses: [], transitions: [] } as never },
    { ref: container("WEB"), key: "WEB", name: "Webshop", workflow: { statuses: [], transitions: [] } as never },
  ];
  const view = (p = create(), over: Partial<DraftPeekViewProps> = {}) =>
    renderToStaticMarkup(
      <DraftPeekView proposal={p} fields={fieldsOf(p)} containers={containers} people={[]} working={false} error={null} onChange={vi.fn()} onCommit={vi.fn()} onCreate={vi.fn()} onSkip={vi.fn()} onClose={vi.fn()} {...over} />,
    );

  it("says it is a draft that doesn't exist yet, outlined as drafts are, with NEW for the key", () => {
    const out = view();
    expect(out).toContain("New ticket draft");
    expect(out).toContain("not created yet");
    expect(out).toContain("outline-dashed");
    expect(out).toContain(">NEW<");
    expect(out).not.toContain("peek ·");
  });

  it("prefills the title, description, project and type from the proposal", () => {
    const out = view();
    expect(out).toMatch(/<textarea[^>]*aria-label="Title"[^>]*>Rotate the keys<\/textarea>/);
    expect(out).toContain("Do it before Friday.");
    expect(out).toMatch(/<option value="mock:DEVOPS" selected="">DEVOPS · DevOps<\/option>/);
    expect(out).toMatch(/<option value="task" selected="">task<\/option>/);
  });

  it("asks a GitHub Project's new item for a repository, none making a draft issue, in place of a type", () => {
    const out = view(create(), { repos: ["acme/shop", "acme/web"] });
    expect(out).toMatch(/<option value="" selected="">None, a draft issue<\/option>/);
    expect(out).toContain('<option value="acme/web">acme/web</option>');
    expect(out).not.toContain('aria-label="Type"');
    expect(view()).not.toContain('aria-label="Repository"');
  });

  it("says a project's new item may already be on GitHub when its last approval may have made it, and keeps its title and place as sent", () => {
    const project = { connectionId: "ghproject:acme/7:ann", externalId: "acme/7" };
    const inProject = (error: string | null) => create({ error, intent: { ...create().intent, container: project } });
    const note = "This may already be on GitHub, so its title and where it goes stay as they were sent. Check GitHub, then approve it again or skip it.";
    const projects = [7, 8].map((n) => ({ ref: { connectionId: project.connectionId, externalId: `acme/${n}` }, key: `acme/${n}`, name: `Roadmap ${n}`, workflow: { statuses: [], transitions: [] } as never }));
    const unsure = view(inProject("GitHub didn't answer in time."), { repos: ["acme/shop"], containers: projects });
    expect(unsure).toContain(note);
    expect(unsure).toMatch(/<select[^>]*aria-label="Project"[^>]*disabled=""/);
    expect(view(inProject(null), { repos: ["acme/shop"], containers: projects })).not.toMatch(/<select[^>]*aria-label="Project"[^>]*disabled=""/);
    expect(unsure).toMatch(/<textarea[^>]*aria-label="Title"[^>]*disabled=""/);
    expect(unsure).toMatch(/<select[^>]*aria-label="Repository"[^>]*disabled=""/);
    expect(view(inProject(null), { repos: ["acme/shop"] })).not.toMatch(/<select[^>]*aria-label="Repository"[^>]*disabled=""/);
    expect(view(inProject(`This login can't see acme/7 now, so nothing was written. ${EARLIER_MAY_HAVE_WRITTEN}`))).toContain(note);
    expect(view(inProject("This login can't see acme/7 now, so nothing was written."))).not.toContain(note);
    expect(view(inProject(null))).not.toContain(note);
    expect(view(create({ error: "Jira didn't answer in time." }))).not.toContain(note);
  });

  it("offers Create task and Skip, and has no comments, history, links or sections to jump to", () => {
    const out = view();
    expect(out).toContain("Create task");
    expect(out).toContain("Skip");
    for (const gone of ["Comments", "History", "Links", "Development", "Drafts waiting", 'aria-label="Sections"', "Draft comment"]) expect(out).not.toContain(gone);
  });

  it("names the kind on the button and holds it back while there is no title", () => {
    const p = create();
    expect(view(p, { fields: { ...fieldsOf(p), kind: "bug" } })).toContain("Create bug");
    expect(view(p, { fields: { ...fieldsOf(p), title: " " } })).toMatch(/<button[^>]*disabled[^>]*>Create task/);
  });

  it("shows the error and the last revision note", () => {
    expect(view(create(), { error: "Couldn't save" })).toContain("Couldn&#x27;t save");
    expect(view(create({ revisions: [{ at: "2026-09-30T10:05:00Z", note: "Revised by Pip", intent: create().intent }] }))).toContain("Revised by Pip");
  });

  it("keeps the actions in a bar of their own, with the approval shortcut shown and announced, and no restated promise", () => {
    const out = view();
    expect(out).not.toContain("Nothing is created");
    expect(out).toMatch(/<button[^>]*aria-keyshortcuts="Meta\+Enter Control\+Enter"[^>]*>Create task<kbd aria-hidden="true"[^>]*>⌘↵<\/kbd>/);
  });

  it("lets the description and title grow with their text instead of scrolling inside a box", () => {
    const out = view();
    expect(out).toMatch(/<textarea[^>]*aria-label="Title"[^>]*class="[^"]*resize-none/);
    expect(out).toMatch(/<textarea id="draft-body-p1"[^>]*class="[^"]*grow resize-none/);
  });

  it("steps between the drafts waiting only when there is more than one", () => {
    const p = create();
    expect(view(p, { place: placeOf(["p1"], "p1"), onStep: vi.fn() })).not.toContain("Previous draft");
    const out = view(p, { place: placeOf(["p0", "p1", "p2"], "p1"), onStep: vi.fn() });
    expect(out).toContain('aria-label="Drafts waiting, 2 of 3"');
    expect(out).not.toContain('disabled=""');
    expect(out).toContain("Create or skip, the next draft opens.");
    expect(view(p, { place: placeOf(["p1", "p2"], "p1"), onStep: vi.fn() })).toMatch(/data-step="prev"[^>]*disabled=""/);
  });

  it("locks the fields and drops the buttons once it is created", () => {
    const out = view(create({ state: { type: "applied" }, created: [{ connectionId: "mock", externalId: "DEVOPS-9", key: "DEVOPS-9" }] }));
    expect(out).toContain("Created DEVOPS-9");
    expect(out).toMatch(/aria-label="Title"[^>]*disabled=""/);
    expect(out).not.toContain("Create task");
  });
});

describe("approving a draft ticket in the sample backend", () => {
  it("applies the edit to the proposal and only creates the ticket on approval", async () => {
    const backend = new MockBackend();
    await useWorkspace.getState().init(backend);
    const before = Object.keys(useWorkspace.getState().items).length;
    const made = create();
    const stored = backend.proposals.draft(made.intent, null, "r");
    const edited = await backend.proposalsEdit(stored.id, { type: "create", title: "Rotate the API keys", kind: "bug" });
    expect(edited.intent).toMatchObject({ type: "create", fields: { title: "Rotate the API keys", kind: "bug" } });
    expect(edited.state.type).toBe("pending");
    expect((await backend.cacheSearch({ type: "and", filters: [] })).length).toBe(before);

    const done = await backend.proposalsApprove(stored.id);
    expect(done.state.type).toBe("applied");
    expect(done.created).toHaveLength(1);
    const items = await backend.cacheSearch({ type: "and", filters: [] });
    expect(items.find((i) => i.item.key === done.created[0].key)).toMatchObject({ title: "Rotate the API keys", kind: "bug" });
  });
});

describe("stepping through the drafts waiting", () => {
  const at = (id: string, createdAt: string, state: Proposal["state"] = { type: "pending" }) => create({ id, createdAt, state });
  const comment = { ...create({ id: "c" }), intent: { type: "comment", item: { connectionId: "mock", externalId: "X-1", key: "X-1" }, body: docFromText("hi") } } as Proposal;

  it("lists pending new-ticket drafts newest first, as the Pip pane does", () => {
    const proposals = Object.fromEntries(
      [at("a", "2026-09-30T10:00:00Z"), at("b", "2026-09-30T11:00:00Z"), at("done", "2026-09-30T12:00:00Z", { type: "applied" }), at("skipped", "2026-09-30T12:30:00Z", { type: "skipped" }), comment].map((p) => [p.id, p]),
    );
    expect(waitingCreates(proposals)).toEqual(["b", "a"]);
  });

  it("breaks ties by the order the ids were handed out, not alphabetically", () => {
    const stamp = "2026-09-30T10:00:00Z";
    const proposals = Object.fromEntries(["mock-9", "mock-10", "mock-8"].map((id) => [id, at(id, stamp)]));
    expect(waitingCreates(proposals)).toEqual(["mock-10", "mock-9", "mock-8"]);
  });

  it("places a draft among the others", () => {
    expect(placeOf(["a", "b", "c"], "b")).toEqual({ position: 2, total: 3, prev: "a", next: "c" });
    expect(placeOf(["a", "b", "c"], "a")).toMatchObject({ prev: null, next: "b" });
    expect(placeOf(["a", "b", "c"], "c")).toMatchObject({ prev: "b", next: null });
    expect(placeOf(["a"], "zzz")).toBeNull();
  });

  it("moves to the next draft once one is decided, else the one before, else none", () => {
    expect(draftAfter(["a", "b", "c"], "a")).toBe("b");
    expect(draftAfter(["a", "b", "c"], "b")).toBe("c");
    expect(draftAfter(["a", "b", "c"], "c")).toBe("b");
    expect(draftAfter(["a"], "a")).toBeNull();
    expect(draftAfter(["a"], "other")).toBeNull();
  });
});

describe("a new-ticket draft's facts", () => {
  it("names the type, parent, priority and project, and leaves out what isn't set", () => {
    expect(draftFacts(create())).toEqual(["Task", "in DEVOPS"]);
    const p = create();
    p.intent.fields = { ...p.intent.fields, kind: "bug", parent: { connectionId: "mock", externalId: "CA-114", key: "CA-114" }, priority: "high" };
    expect(draftFacts(p)).toEqual(["Bug", "Parent CA-114", "Priority high", "in DEVOPS"]);
  });
});

describe("when a card's text gets a Show more", () => {
  it("leaves a few lines alone and folds long text, counting wrapped lines as lines", () => {
    expect(collapsible("Short.")).toBe(false);
    expect(collapsible(Array.from({ length: 8 }, () => "line").join("\n"))).toBe(false);
    expect(collapsible(Array.from({ length: 9 }, () => "line").join("\n"))).toBe(true);
    expect(collapsible("word ".repeat(70))).toBe(false);
    expect(collapsible("word ".repeat(100))).toBe(true);
  });
});

describe("a new-ticket draft in the Pip pane", () => {
  const card = (p: Proposal) => renderToStaticMarkup(<DraftPreview proposal={p} statusName={null} targetTitle={null} onOpen={vi.fn()} />);
  const long = create();
  long.intent.fields = { ...long.intent.fields, body: docFromText(Array.from({ length: 12 }, (_, i) => `Step ${i + 1} of the plan`).join("\n")), parent: { connectionId: "mock", externalId: "CA-114", key: "CA-114" } };

  it("shows the title, its facts and a Review draft button", () => {
    const out = card(long);
    expect(out).toContain("Rotate the keys");
    expect(out).toContain("Task · Parent CA-114 · in DEVOPS");
    expect(out).toMatch(/<button[^>]*ws-btn--pip-solid[^>]*>Review draft →<\/button>/);
  });

  it("folds a long description behind a Show more that says what it controls", () => {
    const out = card(long);
    expect(out).toMatch(/<button[^>]*aria-expanded="false"[^>]*aria-controls="draft-body-p1"[^>]*>Show more<\/button>/);
    expect(out).toContain("Step 12 of the plan");
    expect(out).not.toContain("…");
  });

  it("has no Show more for a short description", () => {
    expect(card(create())).not.toContain("Show more");
  });

  it("says where a GitHub Project's new item goes, a repository's issue or a draft issue", () => {
    const project = { connectionId: "ghproject:acme/7:ann", externalId: "acme/7" };
    const issue = create({ intent: { ...create().intent, container: project, fields: { ...create().intent.fields, repo: "acme/shop" } } });
    const out = card(issue);
    expect(out).toContain("New issue");
    expect(out).toContain("An issue in acme/shop · in acme/7");
    expect(out).not.toContain("New task");
    const drafted = card(create({ intent: { ...create().intent, container: project } }));
    expect(drafted).toContain("New draft issue");
    expect(drafted).toContain("A draft issue · in acme/7");
  });
});

describe("the notice a created draft leaves", () => {
  it("keeps one per item, with Open, when two items' short ids end alike, and one only for the same item twice", () => {
    useToasts.getState().clear();
    const item = (node: string) => ({ connectionId: "ghproject:acme/7:ada", externalId: node, key: node });
    pushCreated(item("PVTI_lADOBx9kQs4AxYz7zgRm1abc123"));
    pushCreated(item("PVTI_lADOBx9kQs4AxYz7zgRm2abc123"));
    pushCreated(item("PVTI_lADOBx9kQs4AxYz7zgRm2abc123"));
    const shown = useToasts.getState().toasts;
    expect(shown.map((t) => t.text)).toEqual(["Created …abc123.", "Created …abc123."]);
    expect(shown.every((t) => t.action?.label === "Open")).toBe(true);
    useToasts.getState().clear();
  });
});
