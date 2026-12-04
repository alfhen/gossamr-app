import { describe, expect, it } from "vitest";
import { isProjectRef, keyTip, shownKey, shownKeyOf, shownTitleOf, wholeKey, wholeKeyOf } from "./shownKey";

const jira = { connectionId: "mock", externalId: "10042", key: "CA-402" };
const project = { connectionId: "ghproject:acme/7:ada", externalId: "PVTI_lADOBx9kQs4AxYz7zgRm1abc123", key: "PVTI_lADOBx9kQs4AxYz7zgRm1abc123" };

describe("shownKey", () => {
  it("shows a project item's node id as an ellipsis and its last six characters, with the whole id for the tooltip", () => {
    expect(isProjectRef(project)).toBe(true);
    expect(shownKey(project)).toBe("…abc123");
    expect(wholeKey(project)).toBe(project.key);
  });

  it("leaves any other key whole and gives it no tooltip", () => {
    expect(isProjectRef(jira)).toBe(false);
    expect(shownKey(jira)).toBe("CA-402");
    expect(wholeKey(jira)).toBeUndefined();
  });
});

describe("keyTip", () => {
  it("gives a project item's title and then its whole id, or the whole id alone", () => {
    expect(keyTip(project, "Fix the totals")).toBe(`Fix the totals · ${project.key}`);
    expect(keyTip(project, null)).toBe(project.key);
  });

  it("gives any other key its title alone, or nothing", () => {
    expect(keyTip(jira, "Fix the totals")).toBe("Fix the totals");
    expect(keyTip(jira, null)).toBeUndefined();
  });
});

describe("shownKeyOf", () => {
  it("cuts a project item's node id alone as shownKey cuts it, and leaves any other key whole", () => {
    expect(shownKeyOf(project.key)).toBe(shownKey(project));
    expect(wholeKeyOf(project.key)).toBe(project.key);
    expect(shownKeyOf("CA-402")).toBe("CA-402");
    expect(wholeKeyOf("CA-402")).toBeUndefined();
  });
});

describe("shownTitleOf", () => {
  it("cuts a project item's node id at the start of a workstream's title and keeps the rest", () => {
    expect(shownTitleOf(project.key, `${project.key} Import fails`)).toBe("…abc123 Import fails");
    expect(shownTitleOf(project.key, project.key)).toBe("…abc123");
  });

  it("leaves a Jira title, a renamed title and a title with no ticket as they are", () => {
    expect(shownTitleOf("CA-401", "CA-401 Welcome flow")).toBe("CA-401 Welcome flow");
    expect(shownTitleOf(project.key, "Import fails")).toBe("Import fails");
    expect(shownTitleOf(project.key, `${project.key}x Other`)).toBe(`${project.key}x Other`);
    expect(shownTitleOf(null, `${project.key} Import fails`)).toBe(`${project.key} Import fails`);
  });
});
