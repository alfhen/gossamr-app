import { describe, expect, it, vi } from "vitest";
import type { AuthStatus } from "./backend/auth";
import { JiraBackend } from "./backend/jira";
import { rootFlow, type Phase } from "./Root";

const status = vi.hoisted(() => ({ now: {} as AuthStatus }));
vi.mock("./backend/auth", async (orig) => ({ ...(await orig<object>()), auth: { status: async () => status.now } }));
vi.mock("./backend/jira", () => ({ JiraBackend: class {} }));
vi.mock("./backend/mock", () => ({ MockBackend: class {} }));
vi.mock("./workspace/Workspace", () => ({ Workspace: () => null }));
vi.mock("./components/Setup", () => ({ Setup: () => null }));
vi.mock("@tauri-apps/plugin-notification", () => ({ isPermissionGranted: async () => true, requestPermission: async () => "granted" }));

async function landsOn(now: AuthStatus): Promise<Phase> {
  status.now = now;
  const phases: Phase[] = [];
  await rootFlow((p) => phases.push(p), null).checkAuth();
  return phases[phases.length - 1];
}

describe("where the desktop app opens", () => {
  it("opens the workspace on your own data with GitHub alone", async () => {
    const phase = await landsOn({ site: null, me: null, github: "ada" } as AuthStatus);
    expect(phase.name === "app" && phase.backend instanceof JiraBackend).toBe(true);
  });

  it("shows the first-run screen with nothing connected", async () => {
    expect((await landsOn({ site: null, me: null, github: null } as AuthStatus)).name).toBe("setup");
  });
});
