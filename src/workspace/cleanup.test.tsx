import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MockBackend } from "../backend/mock";
import type { Run, RunState } from "../types";
import { bulkCleanup, cleanable, cleanupReason, cleanupReport, loginLeftIn } from "./cleanupLogic";
import type { ConnectionInfo } from "../types";
import { RunCleanupView } from "./RunCleanup";
import { useRuns } from "./runsStore";
import { useToasts } from "./toasts";

const NOW = Date.parse("2026-09-30T12:00:00Z");
const DAY = 86_400_000;
const base = new MockBackend().runs.list()[0];
const run = (state: RunState, over: Partial<Run> = {}): Run => ({ ...base, id: `r-${state}`, state, shortId: "1000a000", worktreeRemovedAt: null, endedAt: new Date(NOW - DAY).toISOString(), lastProgressAt: new Date(NOW - DAY).toISOString(), ...over });
const nothing = { change: null };

describe("when cleaning up is offered", () => {
  it("is for finished runs that still have a worktree and a session", () => {
    for (const state of ["done", "failed", "stopped"] as const) expect(cleanable(run(state))).toBe(true);
    for (const state of ["queued", "launching", "working", "needsAnswer", "needsPermission", "systemBlocked", "unknown"] as const) expect(cleanable(run(state))).toBe(false);
    expect(cleanable(run("done", { shortId: null }))).toBe(false);
    expect(cleanable(run("done", { worktreeRemovedAt: "2026-09-29T00:00:00Z" }))).toBe(false);
  });

  it("needs a settled pull request or an age over 14 days", () => {
    const r = run("done");
    expect(cleanupReason(r, NOW, nothing)).toBeNull();
    expect(cleanupReason(r, NOW, { change: { state: "open" } })).toBeNull();
    expect(cleanupReason(r, NOW, { change: { state: "merged" } })).toBe("Its pull request is merged.");
    expect(cleanupReason(r, NOW, { change: { state: "closed" } })).toBe("Its pull request is closed.");
    const old = (days: number) => run("done", { endedAt: new Date(NOW - days * DAY).toISOString() });
    expect(cleanupReason(old(14), NOW, nothing)).toBeNull();
    expect(cleanupReason(old(15), NOW, nothing)).toBe("It ended more than 14 days ago.");
    expect(cleanupReason(run("working"), NOW, { change: { state: "merged" } })).toBeNull();
  });

  it("is offered together when one is old", () => {
    const fresh = run("done");
    const stale = run("stopped", { id: "r-stale", endedAt: new Date(NOW - 20 * DAY).toISOString() });
    expect(bulkCleanup([fresh], NOW)).toBeNull();
    expect(bulkCleanup([fresh, stale, run("working", { id: "w" })], NOW)?.runs).toEqual([fresh, stale]);
    expect(bulkCleanup([run("done", { worktreeRemovedAt: "2026-09-01T00:00:00Z" }), { ...stale, worktreeRemovedAt: "2026-09-01T00:00:00Z" }], NOW)).toBeNull();
  });

  it("reports what was removed and what was kept, in the words it was given", () => {
    expect(cleanupReport(3, [])).toBe("Removed 3 worktrees.");
    expect(cleanupReport(1, ["has unpushed commits"])).toBe("Removed 1 worktree. 1 kept: has unpushed commits");
  });
});

describe("the clean up section of the run sheet", () => {
  const view = (over: Partial<Parameters<typeof RunCleanupView>[0]> = {}) =>
    renderToStaticMarkup(<RunCleanupView run={{ worktreeRemovedAt: null }} login="Claude" reason="Its pull request is merged." asking={false} busy={false} refused={null} onAsk={vi.fn()} onCancel={vi.fn()} onConfirm={vi.fn()} {...over} />);

  it("says why, says that git removes it and what stays, and asks before removing", () => {
    expect(view()).toContain("Its pull request is merged.");
    expect(view()).toContain("Removes this agent&#x27;s worktree and branch with git, never forced.");
    expect(view()).toContain("commits that aren&#x27;t pushed or merged, stay");
    expect(view()).not.toContain("claude rm");
    expect(view()).toContain(">Clean up</button>");
    const asking = view({ asking: true });
    expect(asking).toContain("Remove the worktree?");
    expect(asking).toContain("Yes, remove it");
    expect(asking).not.toContain(">Clean up</button>");
  });

  it("says the same whichever login the run was on, and when that login is unknown", () => {
    for (const login of ["Codex", "Claude work", null]) expect(view({ login, refused: "not merged" })).toBe(view({ refused: "not merged" }));
  });

  it("shows why a worktree was kept as it was said, naming no one", () => {
    const html = view({ refused: "worktree has 2 unpushed commits" });
    expect(html).toContain("It was kept: worktree has 2 unpushed commits");
    expect(html).not.toContain("Claude kept it");
  });

  it("offers to try again for an earlier session that was kept, once the worktree is gone", () => {
    const kept = { worktreeRemovedAt: "2026-09-30T00:00:00Z", earlierSessions: [{ shortId: "a0000001", removed: true }, { shortId: "a0000002", removed: false }] };
    const html = view({ run: kept, reason: null, refused: "worktree has 1 unpushed commit" });
    expect(html).toContain("An earlier session of this run is still there.");
    expect(html).toContain("It was kept: worktree has 1 unpushed commit");
    expect(html).toContain("Try removing again");
    expect(view({ run: { ...kept, earlierSessions: [{ shortId: "a0000001", removed: true }] }, reason: null })).not.toContain("Try removing again");
    expect(cleanable(run("done", { worktreeRemovedAt: kept.worktreeRemovedAt, earlierSessions: kept.earlierSessions }))).toBe(true);
    expect(cleanable(run("done", { worktreeRemovedAt: kept.worktreeRemovedAt, earlierSessions: [] }))).toBe(false);
  });

  it("is absent when there is no reason, and a note once the worktree is gone", () => {
    expect(view({ reason: null })).toBe("");
    const gone = view({ run: { worktreeRemovedAt: "2026-09-30T00:00:00Z" }, reason: null });
    expect(gone).toContain("The worktree and its branch were removed");
    expect(gone).not.toContain("Clean up</button>");
    expect(gone).not.toContain("left in that login");
  });

  it("names the login whose folder the session was left in when git removed the worktree of a removed instance", () => {
    const html = view({ run: { worktreeRemovedAt: "2026-09-30T00:00:00Z", sessionsLeft: true }, reason: null, login: "Claude work" });
    expect(html).toContain("The session was left in Claude work&#x27;s folder.");
  });

  it("says that login's folder when the login the session was left in is removed", () => {
    const html = view({ run: { worktreeRemovedAt: "2026-09-30T00:00:00Z", sessionsLeft: true }, reason: null, login: null });
    expect(html).toContain("The session was left in that login&#x27;s folder.");
  });
});

describe("cleaning up through the store", () => {
  let backend: MockBackend;
  beforeEach(async () => {
    useToasts.getState().clear();
    backend = new MockBackend();
    useRuns.getState().init(backend);
    await new Promise((r) => setTimeout(r, 0));
  });

  it("removes a finished run's worktree and keeps the run", async () => {
    const done = useRuns.getState().runs.find((r) => r.state === "done")!;
    expect(await useRuns.getState().cleanup(done.id)).toEqual({ type: "removed" });
    await new Promise((r) => setTimeout(r, 0));
    const after = useRuns.getState().runs.find((r) => r.id === done.id)!;
    expect([after.state, !!after.worktreeRemovedAt]).toEqual(["done", true]);
  });

  it("hands back a refusal untouched and leaves the run alone", async () => {
    const done = useRuns.getState().runs.find((r) => r.state === "done")!;
    backend.runs.unpushed.add(done.id);
    const result = await useRuns.getState().cleanup(done.id);
    expect(result?.type).toBe("refused");
    expect(useRuns.getState().runs.find((r) => r.id === done.id)!.worktreeRemovedAt).toBeFalsy();
  });

  it("tallies a bulk clean-up and toasts a failure instead of throwing", async () => {
    const finished = useRuns.getState().runs.filter(cleanable);
    expect(finished.length).toBeGreaterThan(1);
    backend.runs.unpushed.add(finished[0].id);
    const { removed, refused } = await useRuns.getState().cleanupAll(finished.map((r) => r.id));
    expect([removed, refused.length]).toEqual([finished.length - 1, 1]);
    const working = useRuns.getState().runs.find((r) => r.state === "working")!;
    expect(await useRuns.getState().cleanup(working.id)).toBeNull();
    expect(useToasts.getState().toasts.slice(-1)[0]?.text).toContain("Couldn't clean it up");
  });
});

describe("the mock settings", () => {
  it("ignores removed settings sent by an older client", async () => {
    const backend = new MockBackend();
    const older = { maxRuns: 2, terminal: "iTerm", draftOnFinish: false, reportResult: true, wallClockMinutes: 30, tokenCap: 100 } as const;
    await backend.runsSetSettings(older);
    expect(await backend.runsSettings()).toEqual({ maxRuns: 2, terminal: "iTerm", notifications: "workstream", permissions: "auto" });
  });

  it("govern how many runs run at once: another waits for a slot", async () => {
    const backend = new MockBackend({ runs: { seed: "empty" } });
    await backend.runsSetSettings({ maxRuns: 1, terminal: "terminal" });
    const spec = { role: "investigator", repo: "acme/storefront", clonePath: "/Users/sample/Gossamr/agents/acme/storefront", base: "main", brief: "Look into it." };
    const first = backend.runs.start({ ...spec, name: "ca-401-slot-a" }, { connectionId: "mock", externalId: "CA-401", key: "CA-401" });
    backend.runs.advance(first.id);
    const second = backend.runs.start({ ...spec, name: "ca-402-slot-b" }, { connectionId: "mock", externalId: "CA-402", key: "CA-402" });
    expect(second).toMatchObject({ state: "queued", slotWaitSince: expect.any(String) });
  });

  it("clamps like the backend and returns what it kept", async () => {
    const backend = new MockBackend();
    const saved = await backend.runsSetSettings({ maxRuns: 40, terminal: "iTerm" });
    expect(saved).toEqual({ maxRuns: 6, terminal: "iTerm", notifications: "workstream", permissions: "auto" });
    expect(await backend.runsSettings()).toEqual(saved);
  });
});

describe("the login a cleaned-up run's session is left in", () => {
  const login = (instanceId: string, driver: string, displayName: string) => ({ kind: "provider", id: instanceId, instanceId, driver, displayName }) as ConnectionInfo;
  const on = (instanceId: string) => ({ runsOn: { instanceId, model: "m" } });

  it("is the run's own login while it is listed", () => {
    expect(loginLeftIn(on("c1"), [login("c1", "claude", "Claude work")])).toBe("Claude work");
    expect(loginLeftIn(on("x1"), [login("x1", "codex", "Codex")])).toBe("Codex");
  });

  it("is not named once it is removed, or while the logins can't be read", () => {
    expect(loginLeftIn(on("x1"), [login("claude", "claude", "Claude")])).toBeNull();
    expect(loginLeftIn(on("x1"), [])).toBeNull();
  });

  it("is Claude for a run that records no login", () => {
    expect(loginLeftIn({}, [])).toBe("Claude");
  });
});
