/**
 * Whether Pip asked `ask` since a run began asking (`askingSince`), so it is that run's question passed on: Needs you lists
 * the run's alone, and answering the run answers it (`passes_on` in `src-tauri/src/domain/workstream.rs`). The audit keeps
 * whole seconds.
 */
export const passesOn = (ask: { at: string }, askingSince: string): boolean => Date.parse(ask.at) >= Math.floor(Date.parse(askingSince) / 1000) * 1000;
