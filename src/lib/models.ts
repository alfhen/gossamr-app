import type { ModelChoice, ModelDefaults, ModelOption } from "../types";
import { providerKind, providerKinds } from "./providerKinds";

export const DEFAULT_MODEL = "default";
export const EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;

export const MODEL_ID_LIMIT = 100;
export const MODEL_ID_RULE = `Use letters, digits and . _ - [ ], starting with a letter or digit, up to ${MODEL_ID_LIMIT} characters.`;
const MODEL_ID = /^[A-Za-z0-9][A-Za-z0-9._\-[\]]*$/;

/** Letters, digits, `.`, `_`, `-`, `[` and `]`, starting with a letter or digit. The same rule Rust applies. */
export function validModelId(id: string): boolean {
  return id.length <= MODEL_ID_LIMIT && MODEL_ID.test(id);
}

/** A driver: a row's id in the harness's provider table (`providerKinds.ts`). */
export type Driver = string;

/** The driver's built-in list from the provider table, then the ids added to the instance, leaving out any that is already listed in some case. */
export function modelList(custom: string[], driver: Driver = "claude"): ModelOption[] {
  const list = [...(providerKind(driver)?.models ?? [{ id: DEFAULT_MODEL, label: "Default" }])];
  for (const id of custom) {
    if (validModelId(id) && !list.some((m) => m.id.toLowerCase() === id.toLowerCase())) list.push({ id, label: id });
  }
  return list;
}

export function defaultModelDefaults(): ModelDefaults {
  return {
    pip: { instanceId: "claude", model: "sonnet", effort: "medium" } satisfies ModelChoice,
    agents: { instanceId: "claude", model: DEFAULT_MODEL },
  };
}

/** Every built-in list of the provider table, for a place that has no instance's list at hand to label a model id. */
export const staticModels = (): ModelOption[] => providerKinds().flatMap((k) => k.models);
