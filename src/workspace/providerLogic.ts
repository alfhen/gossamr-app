import type { Backend } from "../backend/types";
import type { Driver } from "../lib/models";
import { providerKind, providerKinds } from "../lib/providerKinds";
import type { ConnectionInfo } from "../types";

const SLUG_LIMIT = 40;

/** The folder a name suggests: "Claude work" gives `~/.claude-work`, after the CLI's program. Empty until the name has a letter or digit, and for a CLI with no login folder. */
export function suggestedFolder(driver: Driver, name: string): string {
  const kind = providerKind(driver);
  if (!kind?.folder) return "";
  const own = name.trim().toLowerCase().replace(new RegExp(`^${kind.label.toLowerCase()}\\b`), "");
  const slug = own.replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, SLUG_LIMIT).replace(/-+$/, "");
  return slug ? `~/.${kind.binary}-${slug}` : "";
}

/** The usual setup can be added once per driver, so it is offered only while no instance of the driver uses it. */
export const usualSetupOffered = (connections: readonly Pick<ConnectionInfo, "kind" | "driver" | "configDir">[], driver: Driver) =>
  !connections.some((c) => c.kind === "provider" && c.driver === driver && !c.configDir);

/** What a person types to run `command` on an instance's login: the folder variable in front, quoted as the desktop probe shows it. */
function inFolder(driver: Driver, command: string, folder?: string): string {
  const variable = providerKind(driver)?.folder?.variable;
  if (!folder || !variable) return command;
  const plain = /^[A-Za-z0-9._~/-]*$/.test(folder);
  const value = plain ? folder : folder.startsWith("~/") ? `~/'${folder.slice(2)}'` : `'${folder}'`;
  return `${variable}=${value} ${command}`;
}

/** The provider table's sign-in command for the login; null for a driver it doesn't have. */
export const signInCommand = (driver: Driver, folder?: string) => {
  const command = providerKind(driver)?.signIn;
  return command ? inFolder(driver, command, folder) : null;
};
/** Null where the CLI has no sign-out command. */
export const signOutCommand = (driver: Driver, folder?: string) => {
  const command = providerKind(driver)?.signOut;
  return command ? inFolder(driver, command, folder) : null;
};

/** The login a ready provider's message names: "alf@acme.com", "ChatGPT". */
const AUTHENTICATED = "Authenticated · ";

/** None where the CLI can't say who is signed in (agy), whose ready message names no one. */
export const accountOf = (c: Pick<ConnectionInfo, "status">) => (c.status?.state === "ready" && c.status.message.startsWith(AUTHENTICATED) ? c.status.message.slice(AUTHENTICATED.length) : null);

/**
 * What a provider's Account line says. "Not signed in" is only for an answer that found no login; an instance that is off
 * or couldn't be checked keeps the login Rust last saw, and says nothing when it never saw one.
 */
export function accountLine(c: Pick<ConnectionInfo, "enabled" | "status">): string | null {
  const s = c.status;
  if (!s) return "Not checked yet";
  if (c.enabled && s.state === "notSignedIn") return "Not signed in";
  return accountOf(c) ?? s.account;
}

/** Whether Gossamr knows a login is in the instance's folder, so the sign-out command is worth showing. */
export const hasLogin = (c: Pick<ConnectionInfo, "enabled" | "status">) => c.status !== null && !(c.enabled && c.status.state === "notSignedIn") && (accountOf(c) ?? c.status.account) !== null;

/** "Your shell sets A and B. Claude personal doesn't use them." */
export function ignoredLine(c: Pick<ConnectionInfo, "displayName" | "status">): string | null {
  const names = c.status?.ignored ?? [];
  if (names.length === 0) return null;
  const list = names.length === 1 ? names[0] : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
  return `Your shell sets ${list}. ${c.displayName} doesn't use ${names.length === 1 ? "it" : "them"}.`;
}

/** What a provider's detail says it is used for. */
export function usedForLine(c: Pick<ConnectionInfo, "driver" | "displayName">): string {
  const kind = providerKind(c.driver);
  const beta = kind?.beta ? `${c.displayName} is in beta. ` : "";
  if (kind && !kind.runsPip) return `${beta}Agents run on ${c.displayName} ${kind.agents} Pip runs on Claude.`;
  return `${beta}Pip and new agents run on ${c.displayName} when you pick it. Agents already running keep going if you turn it off.`;
}

/** Shows an instance's folder in Finder; a refusal or a failure goes to `report`. */
export async function revealProviderFolder(backend: Pick<Backend, "providerRevealFolder">, instanceId: string, report: (what: string, error: unknown) => void): Promise<void> {
  try {
    await backend.providerRevealFolder(instanceId);
  } catch (e) {
    report("Couldn't show the folder", e);
  }
}

/** The login a run is on, as the run's cards and its failure help name it. `signIn` is the command for a login in its own folder. */
export interface RunInstance {
  name: string;
  driver: Driver;
  signIn: string | null;
}

export const DEFAULT_INSTANCE = "claude";

/** Whether a run's provider can resume its session in Terminal, so Open in Terminal and Take over are offered. agy can't. */
export const opensInTerminal = (instance: Pick<RunInstance, "driver">) => providerKind(instance.driver)?.resumesInTerminal ?? false;

/** What a run whose state is unclear says to do. */
export const unclearHint = (instance: Pick<RunInstance, "driver">) => (opensInTerminal(instance) ? "Open in Terminal to look" : "Gossamr can't tell what this session is doing");

/**
 * The driver an instance id names when its row isn't there (not read yet, or removed): ids are made from their driver's
 * id (`gemini`, `codex_2`), and the default Claude's is `claude`. Unknown when the table hasn't come or names none.
 */
export function driverOfId(instanceId: string): Driver {
  return providerKinds().find((k) => instanceId === k.id || new RegExp(`^${k.id}_\\d+$`).test(instanceId))?.id ?? (instanceId === DEFAULT_INSTANCE ? "claude" : instanceId);
}

/** The provider row `instanceId` names, or its id alone when the row is gone. The probe's own fix is the sign-in command when it has one. */
export function instanceOf(connections: readonly Pick<ConnectionInfo, "kind" | "instanceId" | "displayName" | "driver" | "configDir" | "status">[], instanceId: string): RunInstance {
  const row = connections.find((c) => c.kind === "provider" && c.instanceId === instanceId);
  if (!row) return { name: instanceId === DEFAULT_INSTANCE ? "Claude" : instanceId, driver: driverOfId(instanceId), signIn: null };
  const driver = row.driver ?? "claude";
  return { name: row.displayName, driver, signIn: row.status?.fix ?? (row.configDir ? signInCommand(driver, row.configDir) : null) };
}
