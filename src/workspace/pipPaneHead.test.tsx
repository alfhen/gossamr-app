import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { WorkstreamView } from "../types";
import { ConversationLine, conversationTip } from "./PipPane";
import { conversationTitle } from "./workstreamsStore";

const KEY = "PVTI_lADOBx9kQs4AxYz7zgRm1abc123";
const view = (itemKey: string | null, connectionId: string, title: string) =>
  ({
    stage: "intake",
    runs: [],
    workstream: { id: "ws-1", connectionId, itemKey, repo: null, title, pipSession: null, pausedReason: null, notes: null, createdAt: "2026-12-01T00:00:00Z", closedAt: null, basis: null },
  }) as unknown as WorkstreamView;

describe("the Pip pane's head", () => {
  it("names a project item's workstream by its short id and keeps the whole id for the tooltip", () => {
    const ws = view(KEY, "ghproject:acme/7:ada", `${KEY} Import fails`);
    expect(conversationTitle(ws)).toBe("Workstream: …abc123 Import fails");
    expect(conversationTip(ws)).toBe(`This workstream's own conversation with Pip. Workstream: …abc123 Import fails · ${KEY}`);
    const html = renderToStaticMarkup(<ConversationLine conversation="ws:ws-1" workstream={ws} />);
    expect(html).toContain("Workstream: …abc123 Import fails</span>");
  });

  it("names a Jira ticket's workstream by its key as before, with no key added to the tooltip", () => {
    const ws = view("CA-401", "mock", "CA-401 Retry the payment");
    expect(conversationTitle(ws)).toBe("Workstream: CA-401 Retry the payment");
    expect(conversationTip(ws)).toBe("This workstream's own conversation with Pip. Workstream: CA-401 Retry the payment");
  });
});
