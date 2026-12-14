import { isValidElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { Button } from "../components/Button";
import { describe, expect, it, vi } from "vitest";
import { MockBackend } from "../backend/mock";
import { GITHUB_CONNECTION } from "../backend/mockGithub";
import { needs, wavesWaitingSaid } from "../lib/needs";
import { WAVE_BASE_NOT_YET } from "../lib/waveBase";
import type { Run, Wave, WaveState, WorkstreamView } from "../types";
import { needsScope, unfinishedKey } from "./agentsLogic";
import { AgentsScreen, type AgentsActions } from "./AgentsView";
import { contextDeps } from "./contextActions";
import { keyPlan } from "./needsActions";
import { useRuns } from "./runsStore";
import { actionsOf, blockedText, callAgent, callState, callText, cutText, HOST_BLOCKED, HOST_FAILED, LandingRowView, prepText, WaveRows } from "./WaveList";
import { useWorkstreams } from "./workstreamsStore";

const base = new MockBackend().runs.list()[0];
const VIEW = { workstream: { id: "ws-1", connectionId: "mock", itemKey: null, repo: null, title: "Release 2", pipSession: null, pausedReason: null, notes: null, createdAt: "2026-12-01T08:00:00Z", closedAt: null, basis: null }, stage: "intake", runs: [], labels: [], waitingForPr: null } as unknown as WorkstreamView;
const wave = (state: WaveState, over: Partial<Wave> = {}): Wave => ({
  id: `w-${state}`,
  connectionId: "mock",
  workstream: "ws-1",
  repo: "acme/webshop",
  plan: "docs/plan.md",
  entries: ["H1. Cart", "H2. Pay"],
  base: null,
  why: "Both entries are planned.",
  state,
  runId: state === "proposed" || state === "declined" ? null : "r-wave",
  proposedAt: "2026-12-01T09:00:00Z",
  decidedAt: state === "proposed" ? null : "2026-12-01T09:05:00Z",
  prep: null,
  workflow: null,
  args: null,
  said: null,
  unsure: [],
  calls: [],
  forget: [],
  resumable: false,
  landing: [],
  ...over,
});
const SHA = "c0ffee0000000000000000000000000000000001";
const of = (waves: Wave[], runs: Run[] = []) => needs({ workstreams: [VIEW], runs, proposals: [], dismissed: new Set(), waves });

describe("waves in Needs you", () => {
  it("ask you to start or decline a proposed wave, and to resume one cut short, and nothing else", () => {
    const [proposed] = of([wave("proposed")]);
    expect(proposed).toMatchObject({ key: "wave:w-proposed", group: "decide", kind: "wave", workstreamId: "ws-1", primary: { id: "approve", label: "Start wave" }, secondary: [{ id: "dismiss", label: "Decline" }] });
    expect(proposed.ifYouWait).toContain("Nothing runs until you start it");
    expect(proposed.ifYouWait).toContain("only branch protection makes that certain");
    expect(proposed.ifYouWait).not.toContain("nothing merges by itself");
    const [cut] = of([wave("interrupted")]);
    expect(cut).toMatchObject({ group: "unblock", kind: "waveCut", primary: { id: "resume", label: "Resume wave" } });
    expect(cut.ifYouWait).toBe("Nothing is sent to it until you resume it.");
    expect(of(["running", "stopped", "done", "failed", "declined"].map((s) => wave(s as WaveState)))).toEqual([]);
  });

  it("ask you to resume a wave whose agent finished blocked, as the pipeline resumes it", () => {
    const [blocked] = of([wave("blocked")]);
    expect(blocked).toMatchObject({ key: "wave:w-blocked", group: "unblock", title: "A wave is blocked", primary: { id: "resume", label: "Resume wave" } });
    expect(blocked.why).toContain("stopped on a blocker or without a report");
    const finished = { ...base, id: "r-wave", state: "done", endedAt: "2026-12-01T10:00:00Z", looseEnds: { blocked: true }, item: null, spec: { ...base.spec, role: "wave", workstream: "ws-1" }, archivedAt: null } as Run;
    expect(of([wave("blocked")], [finished]).map((n) => n.key), "listed once, as the wave").toEqual(["wave:w-blocked"]);
  });

  it("say whether a blocked wave's agent reported a blocker or gave no report, and let you dismiss that finish", () => {
    const finished = (looseEnds: Run["looseEnds"]) => ({ ...base, id: "r-wave", state: "done", endedAt: "2026-12-01T10:00:00Z", looseEnds, item: null, spec: { ...base.spec, role: "wave", workstream: "ws-1" }, archivedAt: null }) as Run;
    const [reported] = of([wave("blocked")], [finished({ blocked: true })]);
    expect(reported.why).toContain("stopped on a blocker its agent reported");
    expect(reported).toMatchObject({ runId: "r-wave", secondary: [{ id: "dismiss", label: "Dismiss" }] });
    const [silent] = of([wave("blocked")], [finished({ unreported: true })]);
    expect(silent.why).toContain("ended without its agent's report. Resume to have it finish.");
    expect(silent.why).not.toContain("Clear");
    const run = finished({ unreported: true });
    expect(needs({ workstreams: [VIEW], runs: [run], proposals: [], dismissed: new Set([unfinishedKey(run)]), waves: [wave("blocked")] }), "dismissed for that finish").toEqual([]);
    const later = { ...run, endedAt: "2026-12-01T12:00:00Z" };
    expect(needs({ workstreams: [VIEW], runs: [later], proposals: [], dismissed: new Set([unfinishedKey(run)]), waves: [wave("blocked")] }), "its next blocked finish shows again").toHaveLength(1);
    useRuns.setState({ runs: [run], dismissed: new Set() });
    (keyPlan(silent, "dismiss") as { run(): void }).run();
    expect(useRuns.getState().dismissed.has(unfinishedKey(run))).toBe(true);
  });

  it("show a running wave's escalation as its agent's question, answered like any other", () => {
    const asking = { ...base, id: "r-wave", state: "needsAnswer", needs: "Build H2 before H1? I recommend yes.", item: null, spec: { ...base.spec, role: "wave", workstream: "ws-1" }, archivedAt: null } as Run;
    const listed = of([wave("running")], [asking]);
    expect(listed).toHaveLength(1);
    expect(listed[0]).toMatchObject({ kind: "question", runId: "r-wave", workstreamId: "ws-1", primary: { id: "answer" } });
    expect(listed[0].why).toContain("Build H2 before H1? I recommend yes.");
  });

  it("start, decline and resume only through your own keys, each asking for Enter but the decline", () => {
    const act = vi.spyOn(useWorkstreams.getState(), "actOnWave").mockResolvedValue(true);
    useWorkstreams.setState({ actOnWave: act });
    const [proposed] = of([wave("proposed")]);
    const start = keyPlan(proposed, "approve");
    expect(start).toMatchObject({ type: "ask", text: "start this wave" });
    expect(act).not.toHaveBeenCalled();
    (start as { run(): void }).run();
    (keyPlan(proposed, "dismiss") as { run(): void }).run();
    const [cut] = of([wave("interrupted")]);
    const resume = keyPlan(cut, "approve");
    expect(resume).toMatchObject({ type: "ask", text: "resume this wave" });
    (resume as { run(): void }).run();
    expect(act.mock.calls).toEqual([
      ["w-proposed", "start"],
      ["w-proposed", "decline"],
      ["w-interrupted", "resume"],
    ]);
  });
});

describe("the wave list", () => {
  it("offers Start and Decline on a proposed wave, Resume on a cut one, and no button on the rest", () => {
    const html = renderToStaticMarkup(<WaveRows waves={["proposed", "interrupted", "running", "stopped", "done"].map((s) => wave(s as WaveState))} onAct={vi.fn()} />);
    expect(html.match(/<button/g)).toHaveLength(3);
    for (const said of ["Start wave", "Decline", "Resume wave", "H1. Cart, H2. Pay in acme/webshop", "you merge", "only while the app runs and only for what it can see", "only branch protection on the default branch, with a required review and no direct pushes, makes that certain", "Stopped", "Nothing is sent to its agent until you resume it."]) expect(html).toContain(said);
  });

  it("names a wave's base branch on its card and in Needs you before Start, and nothing when it has none", () => {
    const html = renderToStaticMarkup(<WaveRows waves={[wave("proposed", { base: "harness" })]} onAct={vi.fn()} />);
    expect(html).toContain('in acme/webshop on <code data-wave-base="harness"');
    expect(of([wave("proposed", { base: "harness" })])[0].why).toContain("Build H1. Cart, H2. Pay in acme/webshop on harness, up to open pull requests");
    expect(renderToStaticMarkup(<WaveRows waves={[wave("proposed")]} onAct={vi.fn()} />)).not.toContain("data-wave-base");
    expect(of([wave("proposed")])[0].why).toContain("Build H1. Cart, H2. Pay in acme/webshop, up to open pull requests");
  });

  it("names a wave's base beside the default branch in the guard and branch protection texts, and says Start turns it down", () => {
    const html = renderToStaticMarkup(<WaveRows waves={[wave("proposed", { base: "harness" })]} onAct={vi.fn()} />);
    for (const said of ["a merge or a push to the default branch or harness", "only branch protection on the default branch or harness", "build on another branch yet, so a wave with a base"]) expect(html).toContain(said);
    const [plain] = of([wave("proposed")]);
    expect(plain.ifYouWait).toBe("Nothing runs until you start it. It goes as far as open pull requests; Gossamr stops a merge or a push to the default branch it sees, and only branch protection makes that certain.");
    expect(renderToStaticMarkup(<WaveRows waves={[wave("proposed")]} onAct={vi.fn()} />)).not.toContain("build on another branch yet");
  });

  it("is offered only Decline in Needs you when it has a base, says first that it can't start yet, and never starts by key or button", () => {
    const act = vi.spyOn(useWorkstreams.getState(), "actOnWave").mockResolvedValue(true);
    useWorkstreams.setState({ actOnWave: act });
    const [need] = of([wave("proposed", { base: "harness" })]);
    expect(need).toMatchObject({ kind: "wave", primary: { id: "dismiss", label: "Decline" }, secondary: [] });
    expect(need.ifYouWait.startsWith(WAVE_BASE_NOT_YET)).toBe(true);
    expect(need.ifYouWait).not.toContain("until you start it");
    const approve = keyPlan(need, "approve");
    expect(approve?.type).not.toBe("ask");
    if (approve && approve.type !== "open") approve.run();
    expect(act).not.toHaveBeenCalled();
    const decline = keyPlan(need, "dismiss");
    expect(decline?.type).toBe("do");
    (decline as { run(): void }).run();
    expect(act.mock.calls).toEqual([["w-proposed", "decline"]]);
    contextDeps.needAct(need, need.primary.id);
    expect(act.mock.calls, "its button declines it too").toEqual([["w-proposed", "decline"], ["w-proposed", "decline"]]);
    act.mockClear();
    const [plain] = of([wave("proposed")]);
    expect(plain).toMatchObject({ primary: { id: "approve", label: "Start wave" }, secondary: [{ id: "dismiss", label: "Decline" }] });
    (keyPlan(plain, "dismiss") as { run(): void }).run();
    expect(act.mock.calls, "a wave with no base still declines by key").toEqual([["w-proposed", "decline"]]);
    act.mockRestore();
  });

  it("says up front that a wave with a base can't start yet and why, and offers Decline but no Start", () => {
    const act = vi.fn();
    const html = renderToStaticMarkup(<WaveRows waves={[wave("proposed", { base: "harness" })]} onAct={act} />);
    const text = html.replace(/<[^>]+>/g, "").replace(/&#x27;/g, "'");
    expect(text).toContain(`Can't start yet. ${WAVE_BASE_NOT_YET} Both entries are planned.`);
    expect(html).toContain("data-wave-not-yet");
    expect(html).not.toContain("Start wave");
    expect(html.match(/<button/g)).toHaveLength(1);
    expect(html).toContain("Decline");
    const plain = renderToStaticMarkup(<WaveRows waves={[wave("proposed")]} onAct={act} />);
    expect(plain).not.toContain("data-wave-not-yet");
    expect(plain).not.toContain("start yet");
    expect(plain.match(/<button[^>]*>/g)?.length).toBe(2);
    expect(plain).toContain("Start wave");
  });

  it("says in the workstream too that a wave with a base can't start yet, beside its link to Needs you", () => {
    const listed = (w: Wave) => renderToStaticMarkup(<WaveRows waves={[w]} needs={of([w])} onAct={vi.fn()} />).replace(/&#x27;/g, "'");
    const html = listed(wave("proposed", { base: "harness" }));
    expect(html.replace(/<[^>]+>/g, "")).toContain(`Can't start yet. ${WAVE_BASE_NOT_YET}Decide in Needs you`);
    expect(html).not.toContain("Both entries are planned.");
    expect(html.match(/<button/g)).toHaveLength(1);
    expect(listed(wave("proposed"))).not.toContain("start yet");
  });

  it("is turned down by the mock's Start when it has a base, which it keeps", async () => {
    const b = new MockBackend();
    b.waves = [wave("proposed", { base: "harness" })];
    await expect(b.wavesAct("w-proposed", "start")).rejects.toThrow("The pipeline can't build on another branch yet");
    expect(await b.wavesList()).toMatchObject([{ state: "proposed", base: "harness" }]);
    await b.wavesAct("w-proposed", "decline");
    expect((await b.wavesList())[0].state).toBe("declined");
  });

  it("is turned down by the mock's Start while its agents would run on Codex, and starts on a Claude login or one that was removed", async () => {
    const b = new MockBackend();
    const ws = await b.workstreamsOpen({ connectionId: "mock", externalId: "CA-401", key: "CA-401" });
    const on = (instanceId: string) => b.workstreamsSetModel(ws.id, { instanceId, model: "default" });
    const codex = (await b.providerAdd("codex", "Codex work")).instanceId;
    const claude = (await b.providerAdd("claude", "Claude work", "~/.claude-work")).instanceId;
    b.waves = ["a", "b", "c"].map((id) => wave("proposed", { id, workstream: ws.id }));
    await on(codex);
    await expect(b.wavesAct("a", "start")).rejects.toThrow("Waves run on Claude, and this workstream's agents run on Codex work. Pick a Claude login for this workstream's agents, then start the wave.");
    expect((await b.wavesList())[0]).toMatchObject({ state: "proposed", decidedAt: null, said: expect.stringContaining("Waves run on Claude") });
    await on(claude);
    await b.wavesAct("a", "start");
    await b.workstreamsSetModel(ws.id, null);
    await b.wavesAct("b", "start");
    await on(codex);
    (b as unknown as { providers: { remove(id: string): void } }).providers.remove(codex);
    await b.wavesAct("c", "start");
    expect((await b.wavesList()).map((w) => w.state)).toEqual(["running", "running", "running"]);
  });

  it("links a wave waiting in Needs you to its need there, without its buttons or its text, and keeps the rest as they were", () => {
    const waves = [wave("proposed"), wave("blocked"), wave("interrupted"), wave("running")];
    const html = renderToStaticMarkup(<WaveRows waves={waves} needs={of(waves)} onAct={vi.fn()} />);
    expect(html.match(/<button/g)).toHaveLength(3);
    expect(html.match(/Decide in Needs you/g)).toHaveLength(3);
    for (const key of ["wave:w-proposed", "wave:w-blocked", "wave:w-interrupted"]) expect(html).toContain(`data-wave-need="${key}"`);
    for (const gone of ["Start wave", "Decline", "Resume wave", "Both entries are planned.", "only branch protection", "Nothing is sent to its agent"]) expect(html).not.toContain(gone);
    for (const said of ["H1. Cart, H2. Pay in acme/webshop", "Pip proposes it", "Blocked", "Cut short", "Running"]) expect(html).toContain(said);
  });

  it("is kept by the mock, which starts or declines a wave once and resumes only one cut short", async () => {
    const b = new MockBackend();
    b.waves = [wave("proposed"), wave("interrupted")];
    await expect(b.wavesAct("w-interrupted", "start")).rejects.toThrow("already started or declined");
    await b.wavesAct("w-proposed", "decline");
    await expect(b.wavesAct("w-proposed", "start")).rejects.toThrow("already started or declined");
    await b.wavesAct("w-interrupted", "resume");
    expect((await b.wavesList()).map((w) => w.state)).toEqual(["declined", "running"]);
  });

  it("offers Resume wave on a blocked wave, says why it is blocked, and the mock resumes it", async () => {
    const html = renderToStaticMarkup(<WaveRows waves={[wave("blocked")]} onAct={vi.fn()} />);
    expect(html).toContain("Blocked");
    expect(html).toContain("Resume wave");
    expect(blockedText({ unreported: true })).toBe("Its agent gave no report. Resume to have it finish.");
    expect(blockedText({ blocked: true, unreported: false })).toContain("Its agent reported a blocker. Clear it, then resume");
    const b = new MockBackend();
    b.waves = [wave("blocked"), wave("done")];
    await b.wavesAct("w-blocked", "resume");
    await expect(b.wavesAct("w-done", "resume")).rejects.toThrow("cut short or is blocked");
    expect((await b.wavesList()).map((w) => w.state)).toEqual(["running", "done"]);
  });
});

describe("a waiting wave in the Work list", () => {
  it("names each wave waiting in a workstream by what it needs and its plan", () => {
    const waves = [wave("proposed"), wave("blocked", { plan: "docs/plan-2.md" }), wave("interrupted", { plan: "docs/plan-3.md" }), wave("running"), wave("proposed", { id: "w-gone", workstream: "ws-gone" })];
    expect(wavesWaitingSaid(of(waves), waves, "ws-1")).toEqual(["Wave proposed: docs/plan.md", "Wave blocked: docs/plan-2.md", "Wave cut short: docs/plan-3.md"]);
    expect(wavesWaitingSaid(of(waves), waves, "ws-gone")).toEqual([]);
    expect(wavesWaitingSaid(of(waves), waves, null)).toEqual(["Wave proposed: docs/plan.md"]);
  });

  it("says something else waits too, after the waves, and nothing when no wave waits", () => {
    const waves = [wave("proposed")];
    const paused = { workstreamId: "ws-1", target: { type: "workstream" } } as const;
    expect(wavesWaitingSaid([...of(waves), paused], waves, "ws-1")).toEqual(["Wave proposed: docs/plan.md", "Open it to see what else needs you."]);
    expect(wavesWaitingSaid([paused], waves, "ws-1")).toEqual([]);
  });

  it("says a proposed wave's plan in a workstream with no agent, in place of telling you to open it", () => {
    const waves = [wave("proposed", { plan: "docs/plans/release-2-checkout-and-payments.md" })];
    const list = of(waves);
    const noop = () => undefined;
    const html = renderToStaticMarkup(
      <AgentsScreen
        runs={[]}
        status="ready"
        error={null}
        filters={{ needs: true }}
        needed={needsScope(list)}
        needsYou={list.length}
        wavesWaiting={(id) => wavesWaitingSaid(list, waves, id)}
        selectedId={null}
        stopping={false}
        opened={new Set()}
        now={Date.parse("2026-12-01T10:00:00Z")}
        ticketTitle={() => null}
        on={{ openWorkstream: noop } as unknown as AgentsActions}
        workstreams={[VIEW]}
      />,
    );
    expect(html).toContain("Wave proposed: docs/plans/release-2-checkout-and-payments.md");
    expect(html).not.toContain("Open it to see what needs you.");
  });

  it("says a wave on the host that was cut may still have agents running, and names the steps that may have written", () => {
    const cut = wave("interrupted", { prep: "wf-0123abcd", workflow: "wf-0123abce", unsure: ["Open PR"], said: "Its host stopped." });
    expect(cutText(cut)).toContain("Interrupted. Its agents may still be running, and nothing watches or answers them until you resume it.");
    expect(cutText(cut)).toContain("These steps may have written to GitHub before it stopped: Open PR. Check them there: Resume runs them again.");
    expect(cutText(wave("interrupted"))).toBe("Nothing is sent to its agent until you resume it. Resume picks the wave up where it stopped.");
    const [need] = of([cut]);
    expect(need.why).toBe("The wave building H1. Cart, H2. Pay in acme/webshop stopped before it ended. Its agents may still be running. Its host stopped.");
    expect(need.ifYouWait).toContain("Nothing watches or answers its agents until you resume it. These steps may have written to GitHub before it stopped: Open PR.");
    const html = renderToStaticMarkup(<WaveRows waves={[cut]} onAct={vi.fn()} />);
    expect(html).toContain("Its host stopped.");
    expect(html).toContain("Resume wave");
  });

  it("shows what the prep chose, and offers no Resume for a blocked wave on the host, whose workflow ended", async () => {
    const args = { prs: [{ id: "T01", title: "Cart", branch: "feat/cart" }], checks: ["cargo test"] };
    expect(prepText(args)).toBe("The prep chose T01 on feat/cart, checked with cargo test.");
    expect(prepText(null)).toBeNull();
    const blocked = wave("blocked", { prep: "wf-0123abcd", workflow: "wf-0123abce", args });
    const html = renderToStaticMarkup(<WaveRows waves={[blocked]} onAct={vi.fn()} />);
    expect(html).toContain(HOST_BLOCKED.replace("'", "&#x27;"));
    expect(html).toContain("The prep chose T01 on feat/cart");
    expect(html).not.toContain("Resume wave");
    expect(of([blocked])).toEqual([]);
    const b = new MockBackend();
    b.waves = [blocked, wave("proposed")];
    await expect(b.wavesAct(blocked.id, "resume")).rejects.toThrow("This wave's workflow ended");
    await b.wavesAct("w-proposed", "start");
    const started = (await b.wavesList()).find((w) => w.id === "w-proposed");
    expect(started?.args?.prs?.map((pr) => pr.branch)).toEqual(["feat/h1-cart", "feat/h2-pay"]);
    expect(started?.calls.map((c) => c.label)).toEqual(["Prepare the wave", "Implement"]);
  });

  it("lists each call of a wave on the host with its role, provider and login, marks one whose limits aren't enforced, and opens its agent", () => {
    const call = { run: "wf-0123abce", session: "s-1", ended: false, limitsNotEnforced: false };
    const calls = [
      { ...call, key: "agent-1", kind: "agent", label: "Review", role: "agent-pr-pipeline:reviewer", provider: "Codex", login: "Work", runId: "r-7", limitsNotEnforced: true },
      { ...call, key: "pipeline-1", kind: "pipeline", label: "Open PR", role: null, provider: null, login: null, session: null, runId: null, ended: true },
    ];
    expect(calls.map(callText)).toEqual(["Review (reviewer), on Codex, Work", "Open PR, a step"]);
    const interrupted = wave("interrupted", { prep: "wf-0123abcd", workflow: "wf-0123abce", calls });
    for (const html of [renderToStaticMarkup(<WaveRows waves={[interrupted]} onAct={vi.fn()} />), renderToStaticMarkup(<WaveRows waves={[interrupted]} needs={of([interrupted])} onAct={vi.fn()} />)]) {
      expect(html).toContain("Agents and steps (2)");
      expect(html.match(/data-limits-not-enforced/g)).toHaveLength(1);
      expect(html).toContain("Limits not enforced");
      expect(html).toContain("didn&#x27;t end");
      expect(html).not.toContain(">running<");
    }
    expect([wave("running"), wave("stopped"), wave("failed"), wave("interrupted")].map((w) => callState({ ended: false }, w.state))).toEqual(["running", "stopped", "didn't end", "didn't end"]);
    expect(callState({ ended: true }, "running")).toBe("ended");
    expect(renderToStaticMarkup(<WaveRows waves={[wave("running")]} onAct={vi.fn()} />)).not.toContain("Agents and steps");
  });

  it("opens a call's agent while it is on Agents, offers Restore once it is archived, and nothing once it is deleted", () => {
    const r7 = [{ id: "r-7" }];
    expect(callAgent("r-7", r7, [])).toBe("open");
    expect(callAgent("r-7", [], r7)).toBe("restore");
    expect(callAgent("r-7", [], [])).toBeNull();
    expect(callAgent(null, r7, r7)).toBeNull();
    const call = { run: "wf-0123abce", key: "agent-1", kind: "agent", label: "Review", role: null, provider: null, login: null, session: "s-1", runId: "r-7", limitsNotEnforced: false, ended: true };
    const deleted = renderToStaticMarkup(<WaveRows waves={[wave("done", { prep: "wf-0123abcd", workflow: "wf-0123abce", calls: [call] })]} onAct={vi.fn()} />);
    expect(deleted).toContain("Review");
    expect(deleted).not.toMatch(/data-wave-call-(run|restore)/);
  });

  it("offers Stop wave on a wave on the host while it runs, is cut or failed and can resume, and none once it ended for good", () => {
    const host = { prep: "wf-0123abcd", workflow: "wf-0123abce" };
    const offered = (w: Wave) => actionsOf(w)?.map(([action]) => action) ?? [];
    expect(offered(wave("running", host))).toEqual(["stop"]);
    expect(offered(wave("interrupted", { ...host, resumable: true }))).toEqual(["resume", "stop"]);
    expect(offered(wave("failed", { ...host, resumable: true }))).toEqual(["resume", "stop"]);
    for (const ended of [wave("failed", host), wave("stopped", host), wave("done", host), wave("blocked", host)]) expect(offered(ended)).toEqual([]);
    expect(offered(wave("running")), "a wave started as one agent is stopped from its run").toEqual([]);
  });

  it("puts a failed wave on the host that can resume in Needs you with Resume and Stop, and says what its changed workflow dropped", () => {
    const failed = wave("failed", { prep: "wf-0123abcd", workflow: "wf-0123abce", resumable: true, said: "Its workflow failed: no prs to build", forget: ["Bot status"] });
    const [need] = of([failed]);
    expect(need).toMatchObject({ title: "A wave failed", primary: { id: "resume" }, secondary: [{ id: "stop", label: "Stop wave" }] });
    expect(need.why).toContain("no prs to build");
    expect(need.ifYouWait).toContain("no longer asks for these steps that started: Bot status. Resume goes on without them.");
    expect(of([{ ...failed, resumable: false }])).toEqual([]);
    const html = renderToStaticMarkup(<WaveRows waves={[failed]} onAct={vi.fn()} />);
    for (const said of [HOST_FAILED, "Resume wave", "Stop wave", "Bot status"]) expect(html).toContain(said.replace("'", "&#x27;"));
    const [cut] = of([wave("interrupted", { prep: "wf-0123abcd", resumable: true })]);
    expect(cut.secondary).toEqual([{ id: "stop", label: "Stop wave" }]);
  });

  it("names the steps a failed wave on the host may have written, which its Resume runs again, in Needs you and on its card", () => {
    const failed = wave("failed", { prep: "wf-0123abcd", workflow: "wf-0123abce", resumable: true, said: "The runner stopped.", unsure: ["Open PR"] });
    const [need] = of([failed]);
    expect(need.ifYouWait).toContain("These steps may have written to GitHub before it stopped: Open PR. Check them there first: Resume runs them again.");
    const html = renderToStaticMarkup(<WaveRows waves={[failed]} onAct={vi.fn()} />);
    expect(html).toContain("These steps may have written to GitHub before it stopped: Open PR. Check them there: Resume runs them again.");
  });

  it("stops a wave from its need's Stop wave, and the mock ends it for good and refuses its Resume as the desktop does", async () => {
    const act = vi.spyOn(useWorkstreams.getState(), "actOnWave").mockResolvedValue(true);
    const [need] = of([wave("interrupted", { prep: "wf-0123abcd", resumable: true })]);
    contextDeps.needAct(need, "stop");
    expect(act).toHaveBeenCalledWith("w-interrupted", "stop");
    act.mockRestore();
    const b = new MockBackend();
    b.waves = [wave("running", { prep: "wf-0123abcd" }), wave("failed", { id: "f", prep: "wf-0123abcd", resumable: true }), wave("failed", { id: "g", prep: "wf-0123abcd" }), wave("running", { id: "r" })];
    await b.wavesAct("w-running", "stop");
    expect((await b.wavesList())[0]).toMatchObject({ state: "stopped", said: "You stopped this wave. A script step it had started runs to its end.", resumable: false });
    await expect(b.wavesAct("w-running", "resume")).rejects.toThrow("This wave's workflow ended");
    await expect(b.wavesAct("w-running", "stop")).rejects.toThrow("This wave's workflow ended");
    await expect(b.wavesAct("g", "resume")).rejects.toThrow("This wave's workflow ended");
    await expect(b.wavesAct("r", "stop")).rejects.toThrow("Stop this wave's agent from its run.");
    await b.wavesAct("f", "resume");
    expect((await b.wavesList())[1]).toMatchObject({ state: "running", resumable: false });
  });
});

describe("a wave's pull requests after it landed", () => {
  const landed = wave("done", {
    prep: "wf-0123abcd",
    landing: [
      { pr: "H1", number: 12, merged: true, said: "Merged as 5a5a5a5.", sha: SHA, blocked: null },
      { pr: "H2", number: 13, merged: false, said: "You merge it: CI is green doesn't hold: ci failed.", sha: SHA, blocked: "CI is green" },
    ],
  });

  it("shows each on the wave's card: merged, or what blocked it", () => {
    const html = renderToStaticMarkup(<WaveRows waves={[landed]} onAct={vi.fn()} />);
    expect(html).toContain('data-landed="true"');
    expect(html).toContain("#12: Merged as 5a5a5a5.");
    expect(html).toContain("#13: You merge it: CI is green doesn&#x27;t hold: ci failed.");
  });

  it("puts what is left to you in Needs you, with Merge left to you, until you dismiss it", () => {
    const [need] = of([landed]);
    expect(need).toMatchObject({ key: "land:w-done", kind: "waveLand", title: "Merge #13 yourself", why: "#13: CI is green doesn't hold: ci failed.", primary: { id: "dismiss" } });
    expect(need.ifYouWait).toContain("Gossamr merges none of them. Merge each here at the head the wave verified: only a merge here counts as you landing a wave in acme/webshop.");
    expect(keyPlan(need, "dismiss")).toMatchObject({ type: "do" });
    expect(needs({ workstreams: [VIEW], runs: [], proposals: [], dismissed: new Set(["land:w-done"]), waves: [landed] })).toEqual([]);
    const all = wave("done", { prep: "wf-0123abcd", landing: [{ pr: "H1", number: 12, merged: true, said: "Merged as 5a5a5a5.", sha: SHA, blocked: null }] });
    expect(of([all])).toEqual([]);
  });

  it("offers your own Merge only for one not merged whose verified head Gossamr kept, and asks you to confirm that head", () => {
    const row = (landing: Wave["landing"][number], asking = false) =>
      renderToStaticMarkup(<LandingRowView landing={landing} asking={asking} busy={false} onAsk={vi.fn()} onCancel={vi.fn()} onConfirm={vi.fn()} />);
    const [merged, left] = landed.landing;
    expect(row(left)).toContain('data-wave-merge="H2"');
    expect(row(left)).toContain(">Merge #13<");
    expect(row(merged)).not.toContain("data-wave-merge");
    expect(row({ ...left, sha: null })).not.toContain("data-wave-merge");
    expect(row({ ...left, number: null })).not.toContain("data-wave-merge");
    const asking = row(left, true);
    expect(asking).toContain('aria-label="Merge #13"');
    expect(asking).toContain("c0ffee0</code>, the head its test agent reported as passing?");
    expect(asking).toContain("“CI is green” doesn&#x27;t hold for it.");
    expect(asking).toContain("Gossamr squash-merges it only while that is still its head and it merges into the default branch.");
    expect(row({ ...left, blocked: null }, true)).not.toContain("data-merge-blocked");
    expect(asking).toContain(">Yes, merge #13<");
    expect(asking).not.toContain("data-wave-merge");
    expect(renderToStaticMarkup(<WaveRows waves={[landed]} onAct={vi.fn()} />)).toContain('data-wave-merge="H2"');
  });

  it("are merged by the mock only at the verified head, and only that records your landing in the repo", async () => {
    const b = new MockBackend();
    b.waves = [structuredClone(landed)];
    await expect(b.waveMerge("w-done", "H2", "d00d")).rejects.toThrow("isn't the verified head");
    await expect(b.waveMerge("w-done", "H1", SHA)).rejects.toThrow("doesn't wait for your merge");
    b.waves[0].landing[1].sha = null;
    await expect(b.waveMerge("w-done", "H2", SHA)).rejects.toThrow("kept no verified head");
    expect(await b.landingSettings(GITHUB_CONNECTION)).toEqual([]);
    b.waves[0].landing[1].sha = SHA;
    expect(await b.waveMerge("w-done", "H2", SHA)).toMatchObject({ merged: true, said: "You merged it as 1000000.", blocked: null });
    expect((await b.landingSettings(GITHUB_CONNECTION))[0]).toMatchObject({ repo: "acme/webshop", mode: "person" });
    expect((await b.landingSettings(GITHUB_CONNECTION))[0].personLandedAt).not.toBeNull();
    expect(of(await b.wavesList())).toEqual([]);
  });

  it("says in Needs you where each can be merged: here where Merge is offered, on GitHub for the rest", () => {
    const left = landed.landing[1];
    const none = { ...left, pr: "H3", number: 14, sha: null, blocked: null };
    expect(of([wave("done", { prep: "wf-1", landing: [none] })])[0].ifYouWait).toBe("Gossamr merges none of them. Merge them on GitHub, which doesn't count as you landing a wave in acme/webshop.");
    expect(of([wave("done", { prep: "wf-1", landing: [left, none] })])[0].ifYouWait).toBe(
      "Gossamr merges none of them. Merge #13 here at the head the wave verified: only a merge here counts as you landing a wave in acme/webshop. Merge the rest on GitHub.",
    );
  });

  it("are in the mock opened with mockWaves=landing, so the sample shows Merge", async () => {
    const b = new MockBackend({ waves: "landing" });
    const [w] = await b.wavesList();
    expect(w.landing.map((l) => [l.pr, l.merged, !!l.sha])).toEqual([["H1", true, false], ["H2", false, true], ["H3", false, false]]);
    expect(renderToStaticMarkup(<WaveRows waves={[w]} onAct={vi.fn()} />).match(/data-wave-merge=/g)).toHaveLength(1);
    expect(await new MockBackend().wavesList()).toEqual([]);
  });

  it("asks with Cancel focused, as a plain choice, and a held key never confirms the merge", () => {
    const buttons: { props: Record<string, unknown> }[] = [];
    const walk = (node: unknown): void => {
      if (Array.isArray(node)) return node.forEach(walk);
      if (!isValidElement(node)) return;
      const props = node.props as Record<string, unknown>;
      if (node.type === Button) buttons.push({ props });
      walk(props.children);
    };
    walk(LandingRowView({ landing: landed.landing[1], asking: true, busy: false, onAsk: vi.fn(), onCancel: vi.fn(), onConfirm: vi.fn() }));
    const [yes, cancel] = buttons;
    expect(yes.props.children).toBe("Yes, merge #13");
    expect([yes.props.autoFocus, yes.props.variant, cancel.props.autoFocus]).toEqual([undefined, "plain", true]);
    const held = { repeat: true, preventDefault: vi.fn() };
    (yes.props.onKeyDown as (e: typeof held) => void)(held);
    expect(held.preventDefault).toHaveBeenCalled();
    const pressed = { repeat: false, preventDefault: vi.fn() };
    (yes.props.onKeyDown as (e: typeof pressed) => void)(pressed);
    expect(pressed.preventDefault).not.toHaveBeenCalled();
  });
});
