import type { ProviderKind } from "../types";

let kinds: readonly ProviderKind[] = [];

/** Keeps the harness's provider table as the backend sent it. The page has no table of its own. */
export function setProviderKinds(next: readonly ProviderKind[]): void {
  kinds = next;
}

export const providerKinds = (): readonly ProviderKind[] => kinds;

/** The table's row for a driver id; undefined for one this build doesn't know. */
export const providerKind = (driver: string | null | undefined): ProviderKind | undefined => kinds.find((k) => k.id === driver);

/** What to call a driver: its label, or its id when the table doesn't have it. */
export const driverLabel = (driver: string): string => providerKind(driver)?.label ?? driver;
