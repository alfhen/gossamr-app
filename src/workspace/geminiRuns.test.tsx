import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useWorkspace } from "../workspaceStore";
import { OpenInTerminal, rowText } from "./AgentParts";
import { PermissionItem } from "./PermissionRequests";
import { RunAnswer, forgetKeptAnswers } from "./RunAnswer";
import { RunSheetView, type RunSheetActions } from "./RunSheet";
import type { Run } from "../types";
import { MockBackend } from "../backend/mock";
import { GEMINI_UNCHECKED } from "../backend/mockProviders";
import { STOPPED_AFTER_DENY } from "../backend/mockRuns";
import { canSwitch } from "./connectionsLogic";
import { badgeText } from "./Connections";
import { failureHelp } from "./failureHelp";
import { PermissionItemView } from "./PermissionRequests";
import { instanceOf, opensInTerminal } from "./providerLogic";

const backend = () => new MockBackend({ runs: { seed: "gemini" } });
const runOf = (b: MockBackend, key: string) => b.runs.list().find((r) => r.item?.key === key)!;
const buttons = (html: string) => [...html.matchAll(/<button[^>]*>([\s\S]*?)<\/button>/g)].map((m) => m[1].replace(/<[^>]+>/g, "").trim());

describe("Gemini runs", () => {
  it("say on Deny that it ends the turn, and a deny stops the run", async () => {
    const b = backend();
    const run = runOf(b, "CA-407");
    const [request] = run.permissions!;
    expect(buttons(renderToStaticMarkup(<PermissionItemView name="The agent" request={request} answering={null} denyEndsTurn onAnswer={() => {}} />))).toEqual(["Allow", "Deny ends this turn"]);
    expect(buttons(renderToStaticMarkup(<PermissionItemView name="The agent" request={request} answering={null} onAnswer={() => {}} />))).toEqual(["Allow", "Deny"]);
    const denied = await b.runsAnswerPermission(run.id, request.id, "deny");
    expect([denied.state, denied.lastDetail]).toEqual(["stopped", STOPPED_AFTER_DENY]);
  });

  it("free their slot when a deny ends the turn, so a run waiting for one starts", async () => {
    const live = backend().runs.list().filter((r) => ["launching", "working", "needsAnswer", "needsPermission", "systemBlocked"].includes(r.state)).length;
    const b = new MockBackend({ runs: { seed: "gemini", cap: live } });
    const waiting = b.runs.start({ ...runOf(b, "CA-407").spec, name: "ca-407-another-1a1a" }, null);
    expect([waiting.state, !!waiting.slotWaitSince]).toEqual(["queued", true]);
    const run = runOf(b, "CA-407");
    await b.runsAnswerPermission(run.id, run.permissions![0].id, "deny");
    expect(b.runs.get(waiting.id)?.state).toBe("launching");
  });

  it("are not handed over to Terminal, since agy has no resume there", async () => {
    const b = backend();
    const run = runOf(b, "CA-407");
    await expect(b.runsAttach(run.id)).rejects.toThrow("agy has no command to resume a session in Terminal, so this run stays in Gossamr.");
    expect(b.runs.attachCommands).toEqual([]);
  });

  it("started by Pip, record no Terminal command, as the app opens none", async () => {
    const b = new MockBackend({ runs: { seed: "empty" } });
    await b.providerAdd("gemini", "Gemini");
    const agents = { instanceId: "gemini", model: "default" };
    await b.modelSetDefaults({ ...(await b.modelDefaults()), agents });
    const run = b.runs.pipStart({ workstream: null, role: "investigator", brief: "Look into it.", repo: null, item: { connectionId: "mock", externalId: "CA-401", key: "CA-401" } }, "gemini-start");
    expect(run.runsOn?.instanceId).toBe("gemini");
    for (let i = 0; i < 10 && !b.runs.get(run.id)?.shortId; i++) b.runs.advance(run.id);
    expect(b.runs.get(run.id)?.shortId).toBeTruthy();
    await expect(b.runsAttach(run.id)).rejects.toThrow("agy has no command to resume a session in Terminal");
    expect(b.runs.attachCommands).toEqual([]);
  });

  it("signed out, tell you to run agy in Terminal, and Terminal opens it though agy never said it was signed out", async () => {
    const b = backend();
    const rows = await b.connectionsList();
    const gemini = rows.find((r) => r.instanceId === "gemini")!;
    expect([gemini.status?.state, gemini.status?.message, gemini.status?.account]).toEqual(["ready", GEMINI_UNCHECKED, null]);
    const help = failureHelp(runOf(b, "WEB-100"), null, instanceOf(rows, "gemini"))!;
    expect([help.summary, help.command]).toEqual(["Gemini isn't signed in.", { text: "agy", note: null }]);
    await b.connectionOpenTerminal("gemini");
  });
});

describe("a run whose provider row is missing", () => {
  it("takes its driver from its instance id, and is offered no Terminal until its provider is known", () => {
    expect(["gemini", "gemini_2", "codex_3", "claude", "claude_2"].map((id) => instanceOf([], id).driver)).toEqual(["gemini", "gemini", "codex", "claude", "claude"]);
    expect([opensInTerminal(instanceOf([], "gemini_2")), opensInTerminal(instanceOf([], "claude_2")), opensInTerminal({ driver: "llama" })]).toEqual([false, true, false]);
    expect(instanceOf([], "llama").driver).toBe("llama");
  });
});

describe("a provider this build doesn't know", () => {
  it("gets a badge of its own, whatever its driver is called", () => {
    const row = { id: "x", instanceId: "x", kind: "provider" as const, driver: "__proto__", displayName: "X", workspace: "" } as unknown as Parameters<typeof badgeText>[0];
    expect(badgeText(row)).toBe("__");
    expect(badgeText({ ...row, driver: "codex" })).toBe("CX");
  });

  it("can't be turned on from its row", () => {
    const row = { id: "llama", instanceId: "llama", kind: "provider" as const, driver: "llama", error: "This Gossamr doesn't know the provider “llama”." };
    expect(canSwitch(row)).toBe(false);
    expect(canSwitch({ ...row, driver: "gemini", error: null })).toBe(true);
  });
});

describe("a Gemini run's Terminal", () => {
  const NOW = Date.parse("2026-11-29T12:00:00Z");
  const asking = (over: Partial<Run> = {}): Run => ({ ...runOf(backend(), "CA-407"), ...over });
  const actions = (): RunSheetActions => ({ close: vi.fn(), attach: vi.fn(), askStop: vi.fn(), cancelStop: vi.fn(), stop: vi.fn(), startNow: vi.fn(), answer: vi.fn(), adoptSession: vi.fn(() => Promise.resolve()), retry: vi.fn(), fix: vi.fn(), copied: vi.fn(), openTicket: vi.fn(), reveal: vi.fn(), askPip: vi.fn(), openChange: vi.fn() });
  const sheet = (run: Run) => renderToStaticMarkup(<RunSheetView run={run} now={NOW} ticketTitle={null} place={null} wide={false} onWide={vi.fn()} events={[]} disk={null} confirmStop={false} outcome={null} tickets={[]} pickBlocker={false} drafting={false} answering={false} opened={false} on={actions()} />);
  const on = (instanceId: string, run: Run): Run => ({ ...run, runsOn: { instanceId, model: "default" } });

  beforeEach(async () => {
    vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {}, removeItem: () => {} });
    forgetKeptAnswers();
    // Server rendering reads a store's initial state.
    const kept = useWorkspace.getInitialState().connections;
    useWorkspace.getInitialState().connections = await backend().connectionsList();
    return () => void (useWorkspace.getInitialState().connections = kept);
  });

  it("offers no Open in Terminal in the answer box, the row or the sheet, and Claude's run still does", () => {
    const answer = asking({ state: "needsAnswer", permissions: undefined, needs: "Which colour?", asking: true });
    for (const html of [renderToStaticMarkup(<RunAnswer run={answer} answering={false} on={{ answer: vi.fn(), attach: vi.fn() }} />), renderToStaticMarkup(<OpenInTerminal run={answer} onOpen={vi.fn()} />), sheet(answer)]) {
      expect(html).not.toContain("Open in Terminal");
    }
    expect(renderToStaticMarkup(<OpenInTerminal run={on("claude", answer)} onOpen={vi.fn()} />)).toContain("Open in Terminal");
    expect(renderToStaticMarkup(<RunAnswer run={on("claude", answer)} answering={false} on={{ answer: vi.fn(), attach: vi.fn() }} />)).toContain("Open in Terminal");
  });

  it("says nothing of Terminal for a state it can't read", () => {
    const unclear = asking({ state: "unknown", permissions: undefined, needs: null, lastDetail: null });
    expect(rowText(unclear, NOW, [], { name: "Gemini", driver: "gemini", signIn: null })).toBe("Gossamr can't tell what this session is doing");
    expect(sheet(unclear)).not.toContain("Terminal");
    expect(rowText(unclear, NOW, [], { name: "Claude", driver: "claude", signIn: null })).toBe("Open in Terminal to look");
  });

  it("offers no Take over for a request it can only deny, so Deny ends this turn is the answer", () => {
    const run = asking();
    const masked = { ...run.permissions![0], denyOnly: true, why: "is cut short, so not all it asks is shown: it can only be denied" };
    const html = renderToStaticMarkup(<PermissionItem run={{ ...run, permissions: [masked] }} request={masked} />);
    expect(buttons(html)).toEqual(["Deny ends this turn"]);
    const claude = renderToStaticMarkup(<PermissionItem run={on("claude", { ...run, permissions: [masked] })} request={masked} />);
    expect(buttons(claude)).toEqual(["Deny", "Take over in Terminal"]);
  });
});
