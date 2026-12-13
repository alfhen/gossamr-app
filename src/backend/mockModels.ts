import type { ConnectionInfo, ModelChoice, ModelDefaults, ModelOption } from "../types";
import { providerKind } from "../lib/providerKinds";
import WAVE_ROLES from "./waveRoles.json";
import { DEFAULT_MODEL, EFFORTS, MODEL_ID_LIMIT, defaultModelDefaults, modelList, validModelId, type Driver } from "../lib/models";

const NOT_A_PROVIDER = "This isn't a provider. Reopen Settings.";
const CUSTOM_MODEL_LIMIT = 20;

/** Model lists and Settings defaults for the mock's provider instances, checked the way the desktop backend checks them. */
export class MockModels {
  private custom = new Map<string, string[]>();
  private defaults: ModelDefaults = defaultModelDefaults();
  private roles = new Map<string, ModelChoice>();

  constructor(private readonly driverOf: (instanceId: string) => Driver | null) {}

  list(instanceId: string): ModelOption[] {
    this.require(instanceId);
    return modelList(this.custom.get(instanceId) ?? [], this.driverOf(instanceId) ?? "claude");
  }

  add(instanceId: string, model: string): ModelOption[] {
    this.require(instanceId);
    if (!validModelId(model)) throw new Error(`A model id uses letters, digits and . _ - [ ], starts with a letter or digit, and is at most ${MODEL_ID_LIMIT} characters.`);
    if (this.list(instanceId).some((m) => m.id.toLowerCase() === model.toLowerCase())) return this.list(instanceId);
    const added = this.custom.get(instanceId) ?? [];
    if (added.length >= CUSTOM_MODEL_LIMIT) throw new Error(`Keep it to ${CUSTOM_MODEL_LIMIT} added models. Remove one from config.json first.`);
    this.custom.set(instanceId, [...added, model]);
    return this.list(instanceId);
  }

  get(): ModelDefaults {
    return structuredClone(this.defaults);
  }

  set(next: ModelDefaults): ModelDefaults {
    this.check("Pip", next.pip);
    this.check("this run", next.agents);
    this.defaults = structuredClone(next);
    return this.get();
  }

  /** Throws when `choice` is not one agents can run on, with the words the desktop backend uses. */
  checkAgents(choice: ModelChoice) {
    this.check("this run", choice);
  }

  role(role: string): ModelChoice | null {
    return structuredClone(this.roles.get(role) ?? null);
  }

  /** A wave role's choice is an agent's, with an effort from the fixed list. A removed instance leaves it, as the desktop backend does. */
  setRole(role: string, choice: ModelChoice | null) {
    if (!WAVE_ROLES.includes(role)) throw new Error(`${role} isn't a role of a wave.`);
    if (!choice) return void this.roles.delete(role);
    const { effort, ...agents } = choice;
    this.check("this run", agents);
    if (effort != null && !(EFFORTS as readonly string[]).includes(effort)) throw new Error("Pick a model for this run.");
    this.roles.set(role, structuredClone(choice));
  }

  /** A removed instance takes the defaults that named it, and its added models. */
  forget(instanceId: string) {
    this.custom.delete(instanceId);
    for (const key of ["pip", "agents"] as const) if (this.defaults[key]?.instanceId === instanceId) this.defaults[key] = null;
  }

  private require(instanceId: string) {
    if (!this.driverOf(instanceId)) throw new Error(NOT_A_PROVIDER);
  }

  private check(what: string, choice: ModelChoice | null) {
    if (!choice) return;
    const forPip = what === "Pip";
    const listed = this.driverOf(choice.instanceId) && this.list(choice.instanceId).some((m) => m.id === choice.model);
    const effortOk = choice.effort == null || (forPip && (EFFORTS as readonly string[]).includes(choice.effort));
    if (!this.driverOf(choice.instanceId)) throw new Error(forPip ? "Pick which Claude Pip runs on." : "That instance was removed. Pick another.");
    if (!listed || !effortOk || (forPip && choice.model === DEFAULT_MODEL)) throw new Error(`Pick a model for ${what}.`);
  }
}

/** Why a wave role set to `choice` couldn't run now, in the desktop backend's words, from the provider rows. */
export function waveRoleProblem(choice: ModelChoice, rows: readonly ConnectionInfo[]): string | null {
  const row = rows.find((r) => r.kind === "provider" && r.instanceId === choice.instanceId);
  if (!row) return "That instance was removed. Pick another.";
  if (!row.enabled || row.status?.state === "off") return `Waits for ${row.displayName}, which is off.`;
  if (row.status?.state === "notFound") return `\`${providerKind(row.driver)?.binary ?? row.driver}\` isn't installed.`;
  if (row.status?.state === "notSignedIn") return `Waits until ${row.displayName} is signed in.`;
  return null;
}
