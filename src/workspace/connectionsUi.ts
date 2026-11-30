import { create } from "zustand";

interface ConnectionsUi {
  /** The instance whose detail Settings shows; the first one when unset or gone. */
  selected: string | null;
  select(connectionId: string | null): void;
}

export const useConnectionsUi = create<ConnectionsUi>((set) => ({
  selected: null,
  select: (selected) => set({ selected }),
}));

/** A text box in a connection's detail. */
export const FIELD = "min-w-0 rounded-lg border border-ws-sep2 bg-ws-win px-3 py-1.5 font-normal outline-none focus:border-ws-accent";
