import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MockBackend } from "../backend/mock";
import { GRANT_ROOT_WHY } from "../backend/mockRuns";
import { failureHelp } from "./failureHelp";
import { HandedOverBox, resumePress } from "./HandedOver";
import { PermissionItemView } from "./PermissionRequests";
import { PERMISSIONS_WARNING, canAllow, denyOnlyWhy } from "./permissionLogic";

const backend = () => new MockBackend({ runs: { seed: "codex" } });
const runOf = (b: MockBackend, key: string) => b.runs.list().find((r) => r.item?.key === key)!;
const ENTITIES: Record<string, string> = { "&quot;": '"', "&#x27;": "'", "&lt;": "<", "&gt;": ">", "&amp;": "&" };
const shown = (html: string) => html.replace(/<[^>]+>/g, "").replace(/&quot;|&#x27;|&lt;|&gt;|&amp;/g, (e) => ENTITIES[e]);
const markup = (request: Parameters<typeof PermissionItemView>[0]["request"]) => renderToStaticMarkup(<PermissionItemView name="The agent" request={request} answering={null} onAnswer={() => {}} onTakeOver={() => {}} />);
const item = (request: Parameters<typeof PermissionItemView>[0]["request"]) => shown(markup(request));
const buttonsOf = (html: string) => [...html.matchAll(/<button[^>]*>([\s\S]*?)<\/button>/g)].map((m) => shown(m[1]).trim());
/** The labels of its buttons. */
const buttons = (request: Parameters<typeof PermissionItemView>[0]["request"]) => [...markup(request).matchAll(/<button[^>]*>(.*?)<\/button>/g)].map((m) => shown(m[1]));

describe("Codex's approvals in Needs you", () => {
  it("shows a file change's paths and diff, and offers Allow", () => {
    const [request] = runOf(backend(), "CA-407").permissions!;
    expect(canAllow(request)).toBe(true);
    const text = item(request);
    expect(text).toContain("src/cart/shipping.ts");
    expect(text).toContain("+export const SHIPPING = 0;");
    expect(text).toContain("src/cart/free.ts");
    expect(buttons(request)).toEqual(["Allow", "Deny"]);
  });

  it("offers only Deny for a change that asks for a folder, and says the harness's reason", () => {
    const [request] = runOf(backend(), "WEB-100").permissions!;
    expect(canAllow(request)).toBe(false);
    expect(denyOnlyWhy(request)).toBe(`It ${GRANT_ROOT_WHY}.`);
    const text = item(request);
    expect(text).toContain("for the rest of the session. Codex offers no narrower Allow");
    expect(buttons(request)).toEqual(["Deny", "Take over in Terminal"]);
  });

  it("offers only Deny for a change whose changes the harness never saw, even with nothing else to hide", () => {
    const [request] = runOf(backend(), "SUP-13").permissions!;
    expect(canAllow({ ...request, denyOnly: false })).toBe(false);
    expect(denyOnlyWhy(request)).toBe("It names changes the agent never showed, so not all it asks is shown: it can only be denied.");
  });

  it("says a request for more permissions is for this turn", () => {
    const [request] = runOf(backend(), "DEVOPS-472").permissions!;
    expect(PERMISSIONS_WARNING).toContain("for the rest of this turn");
    expect(item(request)).toContain(PERMISSIONS_WARNING);
  });

  it("hands a Codex run over with Codex's own resume, from a request it can only deny", async () => {
    const b = backend();
    await b.runsTakeOver(runOf(b, "WEB-100").id);
    expect(b.runs.attachCommands).toEqual(["codex resume"]);
  });

  it("refuses an Allow of a request the harness takes only a deny of", async () => {
    const b = backend();
    const run = runOf(b, "WEB-100");
    await expect(b.runsAnswerPermission(run.id, "perm-32", "allow")).rejects.toThrow("for the rest of the session");
  });
});

describe("a Codex version the harness can't drive", () => {
  it("fails the run naming the version last seen, and offers Take over only where its session started", () => {
    const b = backend();
    for (const key of ["DEVOPS-473", "WEB-101"]) {
      const run = runOf(b, key);
      expect(run.error).toContain("This Codex version is not supported");
      expect(run.error).toContain("Gossamr last saw Codex 0.180.0 installed");
      expect(failureHelp(run)!.detail).toContain("Gossamr last saw Codex 0.180.0 installed.");
    }
    expect(failureHelp(runOf(b, "DEVOPS-473"))).toMatchObject({ kind: "versionNotSupported", primary: { label: "Take over in Terminal", act: "terminal" }, retry: false });
    expect(failureHelp(runOf(b, "WEB-101"))).toMatchObject({ kind: "versionNotSupported", primary: { act: "pip" }, retry: false });
  });

  it("takes over a run whose session opened with Codex's resume, and refuses one whose session never opened", async () => {
    const b = backend();
    await b.runsTakeOver(runOf(b, "DEVOPS-473").id);
    await expect(b.runsTakeOver(runOf(b, "WEB-101").id)).rejects.toThrow("Its session never started");
    expect(b.runs.attachCommands).toEqual(["codex resume"]);
    expect(runOf(b, "DEVOPS-473").handedOver).toBe(true);
  });
});

describe("Resume here on a Codex run handed over to Terminal", () => {
  it("asks whether you took it back first, and takes it back only on yes", async () => {
    const b = backend();
    const run = runOf(b, "DEVOPS-473");
    await b.runsTakeOver(run.id);
    const handed = runOf(b, "DEVOPS-473");
    expect(handed.handedOver).toBe(true);
    expect(buttonsOf(renderToStaticMarkup(<HandedOverBox run={handed} onAttach={() => {}} />))).toEqual(["Resume here", "Open in Terminal"]);
    expect(resumePress(false, "resumeHere")).toEqual({ asking: true, takeBack: false });
    expect(resumePress(true, "notYet")).toEqual({ asking: false, takeBack: false });
    expect(resumePress(false, "yes")).toEqual({ asking: false, takeBack: false });
    expect(resumePress(true, "yes")).toEqual({ asking: false, takeBack: true });
    // Nothing took it back on the way.
    expect(runOf(b, "DEVOPS-473").handedOver).toBe(true);
  });
});
