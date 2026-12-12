import { beforeEach, describe, expect, it } from "vitest";
import { projectLogin } from "./connectionsLogic";
import { useConnectionsUi } from "./connectionsUi";
import { useTabs } from "./tabsStore";

describe("the Add a GitHub Project form", () => {
  beforeEach(() => {
    useTabs.setState({ route: "workspace" });
    useConnectionsUi.getState().closeAddProject();
  });

  it("starts on the first GitHub connection's login, or none", () => {
    expect(projectLogin([{ kind: "jira", workspace: "acme.atlassian.net" }, { kind: "github", workspace: "ada" }, { kind: "github", workspace: "bob" }])).toBe("ada");
    expect(projectLogin([{ kind: "jira", workspace: "acme.atlassian.net" }])).toBe("");
  });

  it("stays open while Settings shows and closes when you leave Settings", () => {
    useConnectionsUi.getState().openAddProject("ada");
    useTabs.getState().openSettings("connections");
    expect(useConnectionsUi.getState().addingProject).toBe("ada");
    useTabs.getState().openSettings("watching");
    expect(useConnectionsUi.getState().addingProject).toBe("ada");
    useTabs.getState().setRoute("workspace");
    expect(useConnectionsUi.getState().addingProject).toBeNull();
  });
});
