import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MockBackend } from "../backend/mock";
import { GEMINI_UNCHECKED } from "../backend/mockProviders";
import { STOPPED_AFTER_DENY } from "../backend/mockRuns";
import { canSwitch } from "./connectionsLogic";
import { failureHelp } from "./failureHelp";
import { PermissionItemView } from "./PermissionRequests";
import { instanceOf } from "./providerLogic";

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

  it("are not handed over to Terminal, since agy has no resume there", async () => {
    const b = backend();
    const run = runOf(b, "CA-407");
    await expect(b.runsAttach(run.id)).rejects.toThrow("agy has no command to resume a session in Terminal, so this run stays in Gossamr.");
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

describe("a provider this build doesn't know", () => {
  it("can't be turned on from its row", () => {
    const row = { id: "llama", instanceId: "llama", kind: "provider" as const, driver: "llama", error: "This Gossamr doesn't know the provider “llama”." };
    expect(canSwitch(row)).toBe(false);
    expect(canSwitch({ ...row, driver: "gemini", error: null })).toBe(true);
  });
});
