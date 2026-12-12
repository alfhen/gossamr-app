import { create } from "zustand";
import { useTabs } from "./tabsStore";

interface ConnectionsUi {
  /** The instance whose detail Settings shows; the first one when unset or gone. */
  selected: string | null;
  select(connectionId: string | null): void;
  /** The login the Add a GitHub Project form starts with, while it is open. */
  addingProject: string | null;
  openAddProject(login: string): void;
  closeAddProject(): void;
}

export const useConnectionsUi = create<ConnectionsUi>((set) => ({
  selected: null,
  select: (selected) => set({ selected }),
  addingProject: null,
  openAddProject: (addingProject) => set({ addingProject }),
  closeAddProject: () => set({ addingProject: null }),
}));

/** A text box in a connection's detail. */
export const FIELD = "min-w-0 rounded-lg border border-ws-sep2 bg-ws-win px-3 py-1.5 font-normal outline-none focus:border-ws-accent";

// The form lives in Settings, so leaving Settings closes it, as it did when it was the section's own state.
useTabs.subscribe((s, prev) => {
  if (prev.route === "settings" && s.route !== "settings" && useConnectionsUi.getState().addingProject != null) useConnectionsUi.getState().closeAddProject();
});
