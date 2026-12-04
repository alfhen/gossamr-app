/**
 * Whether `ask` passes on run `runId`'s question, as Pip said when it asked (`ask_person`'s `run`): while that run waits,
 * Needs you lists the run's alone, and answering the run answers it (`passes_on` in `src-tauri/src/domain/workstream.rs`).
 * A question that names no run is never one.
 */
export const passesOn = (ask: { run?: string | null }, runId: string): boolean => !!ask.run && ask.run === runId;
