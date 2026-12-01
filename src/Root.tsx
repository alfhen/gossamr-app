import { isTauri } from "@tauri-apps/api/core";
import { Button } from "./components/Button";
import { isPermissionGranted, requestPermission } from "@tauri-apps/plugin-notification";
import { useEffect, useState } from "react";
import { Workspace } from "./workspace/Workspace";
import { auth, type AuthStatus } from "./backend/auth";
import { JiraBackend } from "./backend/jira";
import { MockBackend } from "./backend/mock";
import { mockOptionsFromUrl } from "./backend/mockWatch";
import { onSignedOut } from "./accountEvents";
import { accountKey, landing, resetAccountState } from "./accountState";
import type { Backend } from "./backend/types";
import { Setup } from "./components/Setup";
import { desktopFirstRun, type FirstRunApi } from "./backend/firstRun";
import { firstRunStateFromUrl, mockFirstRun } from "./backend/mockFirstRun";

type Phase =
  | { name: "loading" }
  | { name: "setup" }
  | { name: "app"; backend: Backend }
  | { name: "error"; message: string };

export function Root() {
  const [phase, setPhase] = useState<Phase>({ name: "loading" });
  const [firstRun] = useState<FirstRunApi | null>(() => {
    if (isTauri()) return desktopFirstRun;
    const state = firstRunStateFromUrl();
    return state ? mockFirstRun(state) : null;
  });

  const start = (status: AuthStatus | null) => {
    const signedIn = landing(status) === "workspace";
    resetAccountState(accountKey(status));
    const backend: Backend = signedIn ? new JiraBackend() : firstRun?.sampleBackend?.() ?? new MockBackend(mockOptionsFromUrl());
    if (signedIn) void askForNotifications();
    setPhase({ name: "app", backend });
  };

  const checkAuth = () => {
    setPhase({ name: "loading" });
    auth
      .status()
      .then((s) => (landing(s) === "workspace" ? start(s) : setPhase({ name: "setup" })))
      .catch((e) => setPhase({ name: "error", message: `Couldn't check your sign-ins: ${e}` }));
  };

  const signedOut = () => {
    resetAccountState(null);
    checkAuth();
  };

  useEffect(() => {
    if (!isTauri()) return firstRun ? setPhase({ name: "setup" }) : start(null);
    checkAuth();
  }, []);

  useEffect(() => onSignedOut(signedOut), []);

  switch (phase.name) {
    case "loading":
      return <div className="grid h-full place-items-center bg-win text-ink-3">Loading…</div>;
    case "error":
      return (
        <div className="grid h-full place-items-center bg-win px-6">
          <div className="grid max-w-[480px] gap-3 text-center">
            <p className="selectable text-blocked">{phase.message}</p>
            <div className="flex justify-center gap-3">
              <Button variant="primary" onClick={checkAuth}>
                Try again
              </Button>
              <Button variant="quiet" onClick={() => start(null)}>
                Use sample data
              </Button>
            </div>
          </div>
        </div>
      );
    case "setup":
      return firstRun && <Setup api={firstRun} onSignedIn={(s) => start(isTauri() ? s : null)} onUseSampleData={() => start(null)} />;
    case "app":
      return <Workspace backend={phase.backend} />;
  }
}

async function askForNotifications() {
  try {
    if (!(await isPermissionGranted())) await requestPermission();
  } catch {
    // The inbox works without notifications; the user can enable them later in System Settings.
  }
}
