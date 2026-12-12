import { invoke } from "@tauri-apps/api/core";
import type { ProbeSnapshot } from "../types";

export interface Site {
  cloudId: string;
  name: string;
  url: string;
}

export interface Account {
  accountId: string;
  name: string;
  avatarUrl: string | null;
}

export interface AuthStatus {
  site: Site | null;
  me: Account | null;
  email: string | null;
  /** `YYYY-MM-DD`, as the person said when they pasted the token. */
  expiresOn: string | null;
  /** The GitHub login of a person with no Jira site or GitHub Project yet. */
  github?: string | null;
}

/** What the Connect Jira sheet sends. */
export interface TokenSignIn {
  site: string;
  /** Only when the site wouldn't give it. */
  cloudId?: string;
  email: string;
  token: string;
  expiresOn: string;
  /** What Settings calls a new connection; the site's name when empty. */
  name?: string;
}

export const auth = {
  status: () => invoke<AuthStatus>("auth_status"),
  cloudId: (site: string) => invoke<string | null>("jira_cloud_id", { site }),
  connect: (input: TokenSignIn, instanceId?: string) => invoke<AuthStatus>("jira_connect", { input, instanceId }),
};

/** What the first-run screen asks of `gh`, before any connection exists. */
export const firstRun = {
  github: () => invoke<ProbeSnapshot>("first_run_github"),
  /** Connects the login gh is using, turns it back on if it was off, then reads what the app is signed in to. */
  githubConnect: async () => {
    const connected = await invoke<{ instanceId: string; enabled: boolean }>("github_connect", { login: null });
    if (!connected.enabled) await invoke("connection_set_enabled", { instanceId: connected.instanceId, enabled: true });
    return invoke<AuthStatus>("auth_status");
  },
  openTerminal: () => invoke<void>("first_run_open_terminal"),
};
