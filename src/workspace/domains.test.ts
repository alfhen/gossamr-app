import { describe, expect, it } from "vitest";
import type { ConnectionInfo, WatchState, WorkContainer } from "../types";
import { allContainers } from "../workspaceStore";
import { codeWatch, drawerConnectionOf, domainOfConnection, domainOfKind, githubConnections, isJira, isWorkConnection, primaryConnection, primaryConnectionInfo, workConnections, workContainers, workWatch } from "./domains";
import { railSplit } from "./watchLogic";

const container = (connectionId: string, key: string): WorkContainer => ({ ref: { connectionId, externalId: key }, key, name: key, workflow: null }) as unknown as WorkContainer;
const state = (connectionId: string): WatchState => ({ connectionId, chosen: true, needsChoice: false, catalogSize: null, watches: [{ container: { connectionId, externalId: "acme/webshop" }, pinned: true, source: "manual", addedAt: "", inaccessible: false, key: "acme/webshop", name: "webshop", cachedItems: 0 }] });

describe("work and code containers", () => {
  it("classifies connections by kind, and by id before they have loaded", () => {
    expect(domainOfKind("github")).toBe("code");
    expect(domainOfKind("jira")).toBe("work");
    expect(domainOfKind("mock")).toBe("work");
    expect(domainOfConnection([{ id: "github:ada", kind: "github" }], "github:ada")).toBe("code");
    expect(domainOfConnection([], "github:ada")).toBe("code");
    expect(domainOfConnection([], "jira:site:me")).toBe("work");
    expect(isWorkConnection("mock")).toBe(true);
    expect(isWorkConnection("github:ada")).toBe(false);
    expect(workConnections([{ kind: "jira" }, { kind: "github" }, { kind: "mock" }]).map((c) => c.kind)).toEqual(["jira", "mock"]);
  });

  it("gives a provider the model domain, so it is neither a ticket connection nor a code one", () => {
    expect(domainOfKind("provider")).toBe("model");
    expect(domainOfConnection([{ id: "claude", kind: "provider" }], "claude")).toBe("model");
    const rows = [{ kind: "jira" as const }, { kind: "provider" as const }, { kind: "github" as const }, { kind: "mock" as const }];
    expect(workConnections(rows).map((c) => c.kind)).toEqual(["jira", "mock"]);
    expect(githubConnections(rows).map((c) => c.kind)).toEqual(["github"]);
    expect(codeWatch([state("claude"), state("github:ada")]).map((w) => w.connectionId)).toEqual(["github:ada"]);
  });

  it("keeps a provider id out of the ticket domain before the connections have loaded", () => {
    for (const id of ["claude", "claude_2", "codex"]) {
      expect(isWorkConnection(id)).toBe(false);
      expect(domainOfConnection([], id)).toBe("model");
    }
    expect(workWatch([state("claude"), state("jira:site:me")]).map((w) => w.connectionId)).toEqual(["jira:site:me"]);
    expect(isWorkConnection("jira")).toBe(true);
  });

  it("tells Jira, the sample included, from GitHub and from a provider", () => {
    expect(["jira", "mock", "github", "provider"].map(isJira)).toEqual([true, true, false, false]);
  });

  it("keeps repositories out of the containers the rail, filters and switcher are made of", () => {
    const mixed = [container("mock", "CA"), container("github:ada", "acme/webshop"), container("mock", "WEB")];
    expect(workContainers(mixed).map((c) => c.key)).toEqual(["CA", "WEB"]);
    const containers = Object.fromEntries(mixed.map((c) => [`${c.ref.connectionId}:${c.key}`, c]));
    expect(allContainers({ containers }).map((c) => c.key)).toEqual(["CA", "WEB"]);
  });

  it("never gives a pinned repository a badge in the rail", () => {
    const mixed = [container("mock", "CA"), container("github:ada", "acme/webshop")];
    const split = railSplit(mixed, [state("github:ada")], null);
    expect([...split.badges, ...split.rest].map((c) => c.key)).toEqual(["CA"]);
    expect(split.badges.map((c) => c.key)).toEqual(["CA"]);
  });

  it("splits what is watched by domain", () => {
    const both = [state("mock"), state("github:ada")];
    expect(workWatch(both).map((w) => w.connectionId)).toEqual(["mock"]);
    expect(codeWatch(both).map((w) => w.connectionId)).toEqual(["github:ada"]);
  });
});

describe("the primary connection", () => {
  const conn = (id: string, kind: string, enabled = true) => ({ id, kind, enabled }) as ConnectionInfo;

  it("is the first Jira connection when there is one", () => {
    expect(primaryConnection([conn("github:ada", "github"), conn("jira:a", "jira"), conn("jira:b", "jira")])).toBe("jira:a");
  });

  it("is the first one that is on when there are several", () => {
    expect(primaryConnection([conn("jira:a", "jira", false), conn("jira:b", "jira")])).toBe("jira:b");
    expect(primaryConnection([conn("jira:a", "jira", false), conn("jira:b", "jira", false)])).toBe("jira:a");
  });

  it("gives the row of the primary, not the first row, when the first Jira is off", () => {
    expect(primaryConnectionInfo([conn("jira:a", "jira", false), conn("jira:b", "jira")])?.id).toBe("jira:b");
  });

  it("is a GitHub Project when there is no Jira connection, and the Jira one when there are both", () => {
    expect(primaryConnection([conn("github:ada", "github"), conn("ghproject:acme/7:ada", "githubProject")])).toBe("ghproject:acme/7:ada");
    expect(primaryConnection([conn("ghproject:acme/7:ada", "githubProject"), conn("jira:a", "jira")])).toBe("jira:a");
    expect(primaryConnection([conn("jira:a", "jira", false), conn("ghproject:acme/7:ada", "githubProject")])).toBe("ghproject:acme/7:ada");
  });

  it("is none without a tracker", () => {
    expect(primaryConnection([conn("github:ada", "github"), conn("claude", "provider")])).toBeUndefined();
  });
});

describe("the connection picked in Pip's drawer", () => {
  const conn = (id: string, enabled = true) => ({ id, kind: "jira", enabled }) as ConnectionInfo;

  it("counts when it is one of several Jira connections that are on", () => {
    expect(drawerConnectionOf([conn("a"), conn("b")], "b")).toBe("b");
  });

  it("is ignored when only one Jira is on, or the pick is off or gone", () => {
    expect(drawerConnectionOf([conn("a"), conn("b", false)], "a")).toBeNull();
    expect(drawerConnectionOf([conn("a"), conn("b", false), conn("c")], "b")).toBeNull();
    expect(drawerConnectionOf([conn("a"), conn("c")], "gone")).toBeNull();
  });
});
