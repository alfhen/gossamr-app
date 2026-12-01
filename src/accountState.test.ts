import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { accountKey, isSignedIn, landing, resetAccountState } from "./accountState";
import type { AuthStatus } from "./backend/auth";
import { MockBackend } from "./backend/mock";
import { useClaude } from "./claudeStore";
import { usePip } from "./workspace/pipStore";
import { syncLine } from "./workspace/connectionsLogic";
import { useTabs } from "./workspace/tabsStore";
import { useToasts } from "./workspace/toasts";
import { useWorkspace } from "./workspaceStore";

function stubStorage(initial: Record<string, string> = {}) {
  const data = new Map(Object.entries(initial));
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
  });
}

afterEach(() => vi.unstubAllGlobals());

describe("per-account state", () => {
  beforeEach(async () => {
    stubStorage();
    resetAccountState("jira");
    await useWorkspace.getState().init(new MockBackend());
    useClaude.setState({ byTicket: { "CA-1": { turns: [], sessionId: "s" } } });
    usePip.setState({ filtered: { tabId: "t", before: { type: "open" }, beforeTitle: null, filter: { type: "open" }, note: "" } });
    useTabs.getState().openTab({ title: "Mine" });
    useToasts.getState().push("old");
  });

  it("keeps tabs for the same account but drops conversations, filters and the loaded workspace", () => {
    resetAccountState("jira");
    expect(useClaude.getState().byTicket).toEqual({});
    expect(usePip.getState().filtered).toBeNull();
    expect(useWorkspace.getState().status).toBe("idle");
    expect(useToasts.getState().toasts).toEqual([]);
    expect(useTabs.getState().tabs.length).toBeGreaterThan(1);
  });

  it("releases the object URLs of sent images when conversations are dropped", () => {
    const revoke = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    const turn = { requestId: "r", prompt: "p", steps: [], text: "", status: "done" as const, error: null };
    useClaude.setState({
      byTicket: { workspace: { sessionId: null, turns: [{ ...turn, images: [{ id: "a", url: "blob:a", width: 1, height: 1 }, { id: "b", url: "blob:b", width: 1, height: 1 }] }, turn] } },
    });
    resetAccountState("jira");
    expect(revoke.mock.calls.map(([u]) => u)).toEqual(["blob:a", "blob:b"]);
    revoke.mockRestore();
  });

  it("forgets everything about another account or a sign-out", () => {
    resetAccountState("jira:site:someone-else");
    expect(usePip.getState().filtered).toBeNull();
    expect(useTabs.getState().tabs).toHaveLength(1);
  });
});

describe("the account key with several Jira accounts", () => {
  const signedIn = (site: string, accountId: string): AuthStatus => ({
    site: { cloudId: site, name: `${site}.atlassian.net`, url: `https://${site}.atlassian.net` },
    me: { accountId, name: accountId, avatarUrl: null },
    email: `${accountId}@${site}.example`,
    expiresOn: "2027-10-30",
  });
  const none: AuthStatus = { site: null, me: null, email: null, expiresOn: null };

  it("is the same whichever Jira account the status names, so a second account keeps the tabs", () => {
    stubStorage();
    resetAccountState(accountKey(signedIn("acme", "ann")));
    useTabs.getState().openTab({ title: "Mine" });
    resetAccountState(accountKey(signedIn("beta", "bo")));
    expect(useTabs.getState().tabs.length).toBeGreaterThan(1);
  });

  it("reads the key stored before one key covered every Jira sign-in as the same account, so tabs and saved views stay", () => {
    stubStorage({ "gossamr-account": JSON.stringify({ id: "jira:c1:u1" }) });
    useTabs.getState().openTab({ title: "Mine" });
    resetAccountState(accountKey(signedIn("c1", "u1")));
    expect(useTabs.getState().tabs.length).toBeGreaterThan(1);
  });

  it("chooses the desktop backend for any signed-in status and the sample for none", () => {
    expect(isSignedIn(signedIn("beta", "bo"))).toBe(true);
    expect(isSignedIn(none)).toBe(false);
    expect(isSignedIn(null)).toBe(false);
    expect(accountKey(none)).not.toBe(accountKey(signedIn("acme", "ann")));
  });

  it("opens the workspace for Jira, a GitHub Project or GitHub alone, and the first-run screen for none", () => {
    const project: AuthStatus = { ...none, site: { cloudId: "acme/7", name: "Roadmap", url: "" }, me: { accountId: "ann", name: "ann", avatarUrl: null } };
    expect(landing(signedIn("acme", "ann"))).toBe("workspace");
    expect(landing(project)).toBe("workspace");
    expect(landing({ ...none, github: "ann" })).toBe("workspace");
    expect(landing(none)).toBe("setup");
    expect(landing({ ...none, github: null })).toBe("setup");
    expect(landing(null)).toBe("setup");
  });

  it("chooses the desktop backend for GitHub alone, with the same key as a Jira sign-in", () => {
    const github: AuthStatus = { ...none, github: "ann" };
    expect(isSignedIn(github)).toBe(true);
    expect(accountKey(github)).toBe(accountKey(signedIn("acme", "ann")));
  });
});

describe("the connection row", () => {
  const now = new Date("2026-09-30T12:00:00Z");
  it("says what the sync is doing", () => {
    expect(syncLine({ syncing: true, lastSyncAt: null, error: null }, now)).toEqual({ text: "Syncing…", tone: "busy" });
    expect(syncLine({ syncing: false, lastSyncAt: null, error: null }, now).text).toBe("Not synced yet");
    expect(syncLine({ syncing: false, lastSyncAt: "2026-09-30T11:55:00Z", error: null }, now)).toEqual({ text: "Last synced 5m ago", tone: "ok" });
    const failed = syncLine({ syncing: false, lastSyncAt: "2026-09-30T11:55:00Z", error: "HTTP 503" }, now);
    expect(failed.tone).toBe("error");
    expect(failed.text).toContain("HTTP 503");
    const blip = syncLine({ syncing: false, lastSyncAt: "2026-09-30T11:55:00Z", error: "timed out", transient: true }, now);
    expect(blip.tone).toBe("busy");
    expect(blip.text).toContain("trying again");
  });
});
