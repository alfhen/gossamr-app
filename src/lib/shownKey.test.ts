import { describe, expect, it } from "vitest";
import { isProjectRef, shownKey, wholeKey } from "./shownKey";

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
