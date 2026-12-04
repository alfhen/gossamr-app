import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MockBackend } from "../backend/mock";
import { docFromText } from "../lib/docs";
import type { Proposal, StatusDef } from "../types";
import { useWorkspace } from "../workspaceStore";
import { DraftCard, draftSummary, draftTitle, type DraftCardProps } from "./DraftCard";
import { AskPip, PeekView, WorkstreamControl, type PeekViewProps } from "./PeekSheet";
import { CLOSE_RUNS_NOTE } from "./WorkstreamControls";
import { PipAvatar } from "./PipAvatar";
import { FilterNote, PipFilterNote } from "./PipExtras";
import { ContextChip } from "./PipPane";
import { DraftPreview } from "./DraftPreview";
import { WorkDocView } from "./WorkDocView";
import { TicketAgentsView, WorkstreamLine } from "./TicketAgents";
import { useWorkView } from "./workViewStore";
import { copyId } from "./ProjectBits";
import { useToasts } from "./toasts";
import { useTabs } from "./tabsStore";
import { openOnAgents } from "./workstreamsStore";

const ws = () => useWorkspace.getState();

beforeEach(async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });
  await ws().init(new MockBackend());
});

const proposal = (over: Partial<Proposal>): Proposal => ({
  id: "p1",
  createdAt: "2026-09-30T10:00:00Z",
  updatedAt: "2026-09-30T10:00:00Z",
  origin: { type: "chat", requestId: "r" },
  createdBy: "pip",
  intent: { type: "comment", item: { connectionId: "mock", externalId: "DEVOPS-471", key: "DEVOPS-471" }, body: docFromText("Looks good.") },
  label: null,
  basis: null,
  state: { type: "pending" },
  revisions: [],
  created: [],
  error: null,
  run: null,
  ...over,
});

const card = (p: Proposal, over: Partial<DraftCardProps> = {}) =>
  renderToStaticMarkup(<DraftCard proposal={p} statusName={null} people={[]} working={false} error={null} onApprove={vi.fn()} onSkip={vi.fn()} {...over} />);

describe("DraftCard", () => {
  it("previews a comment with approve, edit and skip, and a way to jump to its item", () => {
    const out = card(proposal({}), { onShow: vi.fn() });
    expect(out).toContain("Comment on DEVOPS-471");
    expect(out).toContain("Looks good.");
    for (const label of ["Approve", "Edit", "Skip", "Show me"]) expect(out).toContain(label);
  });

  it("previews a transition with the target status", () => {
    const out = card(proposal({ intent: { type: "transition", item: { connectionId: "mock", externalId: "DEVOPS-471", key: "DEVOPS-471" }, to: "done" }, label: "Done" }), { statusName: "Done" });
    expect(out).toContain("Move DEVOPS-471");
    expect(out).toContain("<b>Done</b>");
  });

  it("lists subtasks as checkboxes and counts the ones it will create", () => {
    const out = card(proposal({ intent: { type: "subtasks", parent: { connectionId: "mock", externalId: "WEB-108", key: "WEB-108" }, summaries: ["One", "Two"] } }));
    expect(out.match(/type="checkbox"/g)).toHaveLength(2);
    expect(out).toContain("Approve");
  });

  it("previews a new item", () => {
    const out = card(
      proposal({
        intent: { type: "create", container: { connectionId: "mock", externalId: "DEVOPS" }, link: null, fields: { title: "Rotate keys", body: docFromText("Every quarter."), kind: "task", assignee: null, parent: null, priority: null, labels: [] } },
      }),
    );
    expect(out).toContain("New task");
    expect(out).toContain("Rotate keys");
    expect(out).toContain("Approve");
  });

  it("offers no buttons once it is decided, and says why a draft went stale", () => {
    const done = card(proposal({ state: { type: "applied" } }));
    expect(done).toContain("Done");
    expect(done).not.toContain("Skip");
    expect(card(proposal({ state: { type: "retired", reason: "the ticket moved on" } }))).toContain("the ticket moved on");
  });

  it("shows why an approval failed", () => {
    expect(card(proposal({}), { error: "Jira said no" })).toContain("Jira said no");
  });

  it("titles and summarises each kind for lists", () => {
    const t = proposal({ intent: { type: "transition", item: { connectionId: "mock", externalId: "A-1", key: "A-1" }, to: "x" }, label: "Ship it" });
    expect(draftTitle(t)).toBe("Move A-1");
    expect(draftSummary(t, "Done")).toBe("to Done");
    expect(draftSummary(proposal({}), null)).toBe("Looks good.");
  });
});

describe("drafts on a project item", () => {
  const ref = { connectionId: "ghproject:acme/7:ada", externalId: "PVTI_lADOBx9kQs4AxYz7zgRm1abc123", key: "PVTI_lADOBx9kQs4AxYz7zgRm1abc123" };
  it("name the item by its id's end in titles, cards and previews", () => {
    const move = proposal({ intent: { type: "transition", item: ref, to: "opt_done" }, label: "Done" });
    expect(draftTitle(move)).toBe("Move …abc123");
    const out = card(move, { statusName: "Done" });
    expect(out).toContain("…abc123");
    expect(out).not.toContain(">PVTI_");
    const preview = renderToStaticMarkup(<DraftPreview proposal={move} statusName="Done" targetTitle="Ship it" onOpen={vi.fn()} />);
    expect(preview).toContain("Move …abc123 to Done");
    expect(preview).toContain('title="PVTI_lADOBx9kQs4AxYz7zgRm1abc123"');
    expect(preview).not.toContain(">PVTI_");
  });
});

describe("PeekView", () => {
  const item = () => ws().items["mock:DEVOPS-473"];
  const view = (over: Partial<PeekViewProps> = {}) =>
    renderToStaticMarkup(
      <PeekView
        item={item()}
        assignee="Jonas Berg"
        now={new Date("2026-09-30T12:00:00Z")}
        moves={[]}
        menuOpen={false}
        links={[]}
        comments={[]}
        history={[]}
        description={<p>Body text</p>}
        drafts={null}
        composer={<textarea aria-label="composer" />}
        notice={null}
        onMenu={vi.fn()}
        onMove={vi.fn()}
        onLink={vi.fn()}
        onOpen={vi.fn()}
        onClose={vi.fn()}
        {...over}
      />,
    );

  it("shows the header facts and a labelled region", () => {
    const out = view();
    expect(out).toContain('aria-label="Details for DEVOPS-473"');
    expect(out).toContain(item().title);
    expect(out).toContain("Blocked");
    expect(out).toContain("Jonas Berg");
    expect(out).toContain("Body text");
    expect(out).toContain("No comments yet.");
  });

  it("gives a project item's id a button in the head whose name starts with what it shows and then gives the whole id", () => {
    const ref = { connectionId: "ghproject:acme/7:ada", externalId: "PVTI_lADOBx9kQs4AxYz7zgRm1abc123", key: "PVTI_lADOBx9kQs4AxYz7zgRm1abc123" };
    const other = { ...ref, externalId: "PVTI_lADOBx9kQs4AxYz7zgRm1def456", key: "PVTI_lADOBx9kQs4AxYz7zgRm1def456" };
    const out = view({ item: { ...item(), item: ref, project: { content: "draftIssue", reference: null, url: null, state: null, archived: false, fields: [] } }, crumb: { ref: other, title: null }, links: [{ kind: "relates", label: "Relates to", ref: other, title: null }] });
    expect(out).toMatch(/<button type="button" aria-label="…abc123, copy the id PVTI_lADOBx9kQs4AxYz7zgRm1abc123" title="PVTI_lADOBx9kQs4AxYz7zgRm1abc123\. Copy\.[^"]*"[^>]*>…abc123<\/button>/);
    expect(out).toContain(">…def456<");
    expect(out).toContain('title="PVTI_lADOBx9kQs4AxYz7zgRm1def456"');
    expect(out).not.toMatch(/>PVTI_/);
    expect(out).toContain('aria-label="Details for …abc123"');
    expect(view()).not.toContain("copy the id");
  });

  it("puts the whole id in the toast when copying it is denied, so it can be copied by hand", async () => {
    const id = "PVTI_lADOBx9kQs4AxYz7zgRm1abc123";
    vi.stubGlobal("navigator", { clipboard: { writeText: () => Promise.reject(new Error("denied")) } });
    useToasts.setState({ toasts: [] });
    await copyId(id);
    expect(useToasts.getState().toasts.map((t) => [t.text, t.tone])).toEqual([[`Couldn't copy the id. It is ${id}.`, "error"]]);
    vi.stubGlobal("navigator", { clipboard: { writeText: () => Promise.resolve() } });
    useToasts.setState({ toasts: [] });
    await copyId(id);
    expect(useToasts.getState().toasts.map((t) => [t.text, t.tone])).toEqual([[`Copied ${id}.`, "info"]]);
    useToasts.setState({ toasts: [] });
    vi.unstubAllGlobals();
  });

  it("names a titled project crumb and blocker by title and then the whole id", () => {
    const other = { connectionId: "ghproject:acme/7:ada", externalId: "PVTI_lADOBx9kQs4AxYz7zgRm1def456", key: "PVTI_lADOBx9kQs4AxYz7zgRm1def456" };
    const out = view({ crumb: { ref: other, title: "The epic" }, links: [{ kind: "blockedBy", label: "Blocked by", ref: other, title: "The blocker" }] });
    expect(out).toContain('title="The epic · PVTI_lADOBx9kQs4AxYz7zgRm1def456"');
    expect(out).toContain('title="The blocker · PVTI_lADOBx9kQs4AxYz7zgRm1def456"');
  });

  it("shows the epic above the title, what a draft would move it to, and who blocks it", () => {
    const parent = ws().items["mock:DEVOPS-480"];
    const blocker = { kind: "blockedBy" as const, label: "Blocked by", ref: ws().items["mock:DEVOPS-471"].item, title: null };
    const out = view({ crumb: { ref: parent.item, title: parent.title }, proposedMove: "Done", links: [blocker] });
    expect(out).toMatch(/DEVOPS-480<\/button> \/ (<!-- -->)?DEVOPS-473/);
    expect(out).toContain("→ Done (proposed)");
    expect(out).toContain("Blocked by");
    expect(view()).not.toContain("(proposed)");
  });

  it("lists subtasks with their status and how many are done", () => {
    const done = { id: "d", name: "Done", category: "done" as const };
    const todo = { id: "t", name: "To Do", category: "todo" as const };
    const row = (key: string, status: StatusDef) => ({ ref: { connectionId: "mock", externalId: key, key }, title: `Task ${key}`, status, done: status.category === "done" });
    const out = view({ subtasks: { rows: [row("A-1", done), row("A-2", todo)], done: 1 } });
    expect(out).toContain("Subtasks");
    expect(out).toContain("1/2 done");
    expect(out).toContain('aria-valuenow="1"');
    expect(out).toContain("Task A-2");
    expect(out.match(/type="checkbox"/g)).toHaveLength(2);
    expect(view({ subtasks: { rows: [], done: 0 } })).not.toContain("Subtasks");
  });

  it("offers an expand toggle that widens the sheet, and animates only when told to", () => {
    expect(view()).not.toContain("Expand details");
    const narrow = view({ onWide: vi.fn(), wide: false, motion: "in" });
    expect(narrow).toContain('aria-label="Expand details"');
    expect(narrow).toContain("width:520px");
    expect(narrow).toContain('role="separator"');
    expect(narrow).toContain("ws-peek-in");
    const wide = view({ onWide: vi.fn(), wide: true, motion: "out" });
    expect(wide).toContain('aria-label="Shrink details"');
    expect(wide).toContain("w-full");
    expect(wide).not.toContain('role="separator"');
    expect(wide).toContain("ws-peek-out");
    expect(view({ motion: "none" })).not.toContain("ws-peek");
  });

  it("keeps the room under the last section as an element, not as the scroller's padding a sticky bar would stop above", () => {
    const out = view();
    const scroller = out.match(/<div data-peek-scroll[^>]*>/)![0];
    expect(scroller).not.toMatch(/\bpb-/);
    expect(out).toMatch(/<div aria-hidden="true" data-peek-end="true" class="[^"]*h-24[^"]*"><\/div><\/div><\/div><\/aside>/);
  });

  it("tells the person how to browse from the ticket key", () => {
    expect(view()).toContain('title="j and k browse, esc closes"');
  });

  it("floats as a sheet whose header holds the key, the section jumps and the expand and close group", () => {
    const out = view();
    expect(out).toContain("pointer-events-none");
    expect(out).toMatch(/class="ws-sheet [^"]*"/);
    const head = out.match(/<div data-peek-head[\s\S]*?<div data-peek-scroll/)![0];
    expect(head).toContain('aria-label="Sections"');
    expect(head).toContain('aria-label="Peek"');
    expect(head).not.toContain("browse ·");
  });

  it("offers the valid moves in a menu, as drafts", () => {
    const moves = [{ id: "s2", name: "In Progress", category: "active" as const }];
    const closed = view({ moves });
    expect(closed).toContain('aria-haspopup="menu"');
    expect(closed).not.toContain('role="menu"');
    const open = view({ moves, menuOpen: true });
    expect(open).toContain("Draft a move to");
    expect(open).toContain('role="menuitem"');
  });

  it("disables the status chip when no moves are known", () => {
    expect(view()).toMatch(/<button[^>]*disabled[^>]*>Blocked/);
  });

  it("renders links, comments and history", () => {
    const out = view({
      links: [{ kind: "blockedBy", label: "Blocked by", ref: { connectionId: "mock", externalId: "DEVOPS-490", key: "DEVOPS-490" }, title: "Second client" }],
      comments: [{ id: "c", at: "2026-09-30T11:00:00Z", who: "Sam", text: "Hello there" }],
      history: [{ id: "h", at: "2026-09-29T11:00:00Z", who: "Sam", text: "moved it To Do → Blocked" }],
    });
    expect(out).toContain("Blocked by");
    expect(out).toContain("DEVOPS-490");
    expect(out).toContain("Hello there");
    expect(out).toContain("moved it To Do → Blocked");
  });

  it("puts pending drafts inline, above the description", () => {
    const out = view({ drafts: <div id="inline-drafts">drafts</div> });
    expect(out.indexOf("inline-drafts")).toBeLessThan(out.indexOf("Body text"));
  });
});

describe("Pip pane parts", () => {
  it("shows what Pip sees and the open item", () => {
    const out = renderToStaticMarkup(<ContextChip kind="Ticket" label="DEVOPS-471 · Rotate keys" following open={false} onToggle={vi.fn()} />);
    expect(out).toContain("Ticket");
    expect(out).toContain("DEVOPS-471 · Rotate keys");
    expect(out).toContain('aria-expanded="false"');
  });

  it("previews a draft on any item as a card that opens its ticket, and a new-item draft as one to review", () => {
    const on = renderToStaticMarkup(<DraftPreview proposal={proposal({})} statusName={null} targetTitle="Rotate keys" onOpen={vi.fn()} />);
    expect(on).toContain("Review on DEVOPS-471");
    expect(on).toContain("Rotate keys");
    const create = proposal({
      intent: { type: "create", container: { connectionId: "mock", externalId: "DEVOPS" }, link: null, fields: { title: "New thing", body: { blocks: [] }, kind: "task", assignee: null, parent: null, priority: null, labels: [] } },
    });
    expect(renderToStaticMarkup(<DraftPreview proposal={create} statusName={null} targetTitle={null} onOpen={vi.fn()} />)).toContain("Review draft");
  });

  it("draws the avatar with its own gradient ids", () => {
    const one = renderToStaticMarkup(<PipAvatar />);
    expect(one).toContain("<svg");
    expect(one).toContain('aria-hidden="true"');
  });

  it("says Pip filtered the view, with undo", () => {
    const out = renderToStaticMarkup(
      <PipFilterNote filtered={{ tabId: "t", before: { type: "and", filters: [] }, beforeTitle: null, filter: { type: "blocked" }, note: "Blocked tickets" }} onUndo={vi.fn()} onDismiss={vi.fn()} />,
    );
    expect(out).toContain("Pip filtered this view");
    expect(out).toContain("Blocked tickets");
    expect(out).toContain("Undo");
    expect(renderToStaticMarkup(<FilterNote />)).toBe("");
  });
});

describe("WorkDocView", () => {
  it("renders blocks, marks and lists", () => {
    const out = renderToStaticMarkup(
      <WorkDocView
        doc={{
          blocks: [
            { type: "paragraph", content: [{ type: "text", text: "bold", marks: ["bold"] }, { type: "lineBreak" }, { type: "mention", person: { connectionId: "m", accountId: "a" }, name: "Sam" }] },
            { type: "list", ordered: false, items: [[{ type: "paragraph", content: [{ type: "text", text: "one", marks: [] }] }]] },
            { type: "code", language: null, text: "x = 1" },
          ],
        }}
      />,
    );
    expect(out).toContain("<strong>bold</strong>");
    expect(out).toContain("@Sam");
    expect(out).toContain("<li>");
    expect(out).toContain("x = 1");
  });
});

const view = { workstream: { id: "ws-1", connectionId: "mock", itemKey: "CA-401", repo: null, title: "CA-401 Retry", pipSession: null, pausedReason: null, notes: null, createdAt: "2026-10-01T10:00:00Z", closedAt: null, basis: null }, stage: "intake" as const, runs: [], labels: [], budget: { autoTurns: { used: 0, limit: 6 }, wakes: { used: 0, limit: 12 }, level: "ok" as const } };
const noop = () => {};

describe("the workstream control", () => {
  it("offers Close behind a confirm that says the agents and drafts are kept", () => {
    const asking = renderToStaticMarkup(<WorkstreamControl workstream={view} onOpen={noop} onAskClose={noop} onClose={noop} />);
    expect(asking).toContain("Close…");
    expect(asking).not.toContain("Close workstream");
    const confirming = renderToStaticMarkup(<WorkstreamControl workstream={view} onOpen={noop} confirmingClose onAskClose={noop} onClose={noop} />);
    expect(confirming).toContain('aria-label="Close this workstream"');
    expect(confirming).toContain("Its agents and drafts are kept in General.");
    // And what Close does to an agent that is running or still queued (G24).
    expect(confirming).toContain(CLOSE_RUNS_NOTE);
    expect(confirming).toContain("Close workstream");
    expect(confirming).toContain("Keep");
    expect(renderToStaticMarkup(<WorkstreamControl workstream={null} onOpen={noop} onAskClose={noop} />)).toBe("");
  });
});

describe("Ask Pip in the peek", () => {

  it("says before the click that it opens a workstream when the ticket has none", () => {
    const html = renderToStaticMarkup(<AskPip itemKey="CA-401" workstream={null} onAsk={noop} />);
    expect(html).toContain("Opens a workstream on CA-401");
    const id = /data-ask-pip-note="" id="([^"]+)"|id="([^"]+)" data-ask-pip-note/.exec(html);
    expect(id).not.toBeNull();
    expect(html).toContain(`aria-describedby="${id![1] ?? id![2]}"`);
  });

  it("drops the note once the ticket has a workstream, since Ask Pip then only goes to it", () => {
    const html = renderToStaticMarkup(<AskPip itemKey="CA-401" workstream={view} onAsk={noop} />);
    expect(html).toContain("Ask Pip");
    expect(html).not.toContain("Opens a workstream");
    expect(html).not.toContain("aria-describedby");
  });
});

describe("the workstream line in 'Agents on this ticket'", () => {
  const view = {
    workstream: { id: "ws-7", itemKey: "CA-401", title: "CA-401 Refund rounding", closedAt: null },
    stage: "plan",
    runs: [],
    labels: [],
    waitingForPr: null,
  } as unknown as Parameters<typeof WorkstreamLine>[0]["workstream"];

  it("links to the workstream on Agents while Agents are on", () => {
    const onOpen = vi.fn();
    const html = renderToStaticMarkup(<WorkstreamLine workstream={view} onOpen={onOpen} />);
    expect(html).toContain("Workstream: CA-401 Refund rounding");
    expect(html).toMatch(/<button type="button" data-open-workstream="true"[^>]*>Open in Agents<\/button>/);
    const el = WorkstreamLine({ workstream: view, onOpen }) as { props: { children: { props?: { onClick?(): void } }[] } };
    const kids = el.props.children;
    kids[kids.length - 1]?.props?.onClick?.();
    expect(onOpen).toHaveBeenCalledWith("ws-7");
  });

  it("is a plain line without it, as with Agents off", () => {
    expect(renderToStaticMarkup(<WorkstreamLine workstream={view} />)).not.toContain("Open in Agents");
    expect(renderToStaticMarkup(<TicketAgentsView runs={[]} now={0} title={null} workstream={view} onOpen={vi.fn()} />)).not.toContain("Open in Agents");
    expect(renderToStaticMarkup(<TicketAgentsView runs={[]} now={0} title={null} workstream={view} onOpen={vi.fn()} onOpenWorkstream={vi.fn()} />)).toContain("Open in Agents");
  });

  it("opens the workstream on Agents, closing the peek over it", () => {
    useTabs.setState({ route: "workspace", selected: "mock:CA-401" });
    openOnAgents("ws-7");
    expect(useTabs.getState().route).toBe("agents");
    expect(useTabs.getState().selected).toBeNull();
    expect(useWorkView.getState().selected).toBe("ws-7");
    useTabs.setState({ selected: "mock:CA-401" });
    openOnAgents(null);
    expect(useTabs.getState().selected).toBeNull();
    expect(useWorkView.getState().selected).toBeNull();
    useTabs.setState({ route: "workspace" });
    useWorkView.getState().reset();
  });
});
