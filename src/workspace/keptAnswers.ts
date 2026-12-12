import type { Run } from "../types";

/** What was typed for each question, kept while its card is closed and opened again; keyed by run and question so a new question starts empty. */
const keptAnswers = new Map<string, string>();
/** What was typed for a question that closed unanswered, and when it closed: the same question asked again soon gets it back. */
const setAside = new Map<string, { text: string; at: number }>();
/**
 * How long text typed for a question that closed unsent comes back if the run asks the same question again: an agent
 * whose ask ended asks it again within seconds, and the person is still typing.
 */
export const KEEP_ACROSS_MS = 30_000;
/** The question as the key holds it: the same words asked again with other spacing are the same question. */
const questionOf = (needs: string | null | undefined) => (needs ?? "").trim().replace(/\s+/g, " ");
export const answerKey = (run: Pick<Run, "id" | "needs">) => `${run.id}:${questionOf(run.needs)}`;
export const keptAnswer = (key: string) => keptAnswers.get(key);
export const setKeptAnswer = (key: string, text: string) => void keptAnswers.set(key, text);
export const dropKeptAnswer = (key: string) => void (keptAnswers.delete(key), setAside.delete(key));
/** Keeps `text` as the answer to `run`'s question (what typing does), so the card shows it when it is drawn again. */
export const keepAnswer = (run: Run, text: string) => setKeptAnswer(answerKey(run), text);

/** What the answer box starts from for `key`: what is kept, else what was set aside for the same question in the last `KEEP_ACROSS_MS`, which is kept again. */
export function answerFor(key: string, now = Date.now()): string | undefined {
  const kept = keptAnswers.get(key);
  if (kept !== undefined) return kept;
  const aside = setAside.get(key);
  setAside.delete(key);
  if (!aside || now - aside.at >= KEEP_ACROSS_MS) return undefined;
  keptAnswers.set(key, aside.text);
  return aside.text;
}

const ofRun = (runId: string) => (k: string) => k.startsWith(`${runId}:`);

/** Forget everything kept for a run (tests, and when it no longer needs an answer). */
export function forgetKeptAnswers(runId?: string) {
  for (const map of [keptAnswers, setAside]) for (const k of [...map.keys()]) if (!runId || ofRun(runId)(k)) map.delete(k);
}

// A permission request asked over an open question hides it without closing it.
const WAITING = new Set<Run["state"]>(["needsAnswer", "stopped", "needsPermission"]);
const ENDED = new Set<Run["state"]>(["done", "failed"]);

/**
 * Forgets what was kept for every run in `runs` that is no longer waiting for an answer, so a later question, even the
 * same words, starts from its own draft. A run that is still going sets it aside instead, for the same question asked
 * again within `KEEP_ACROSS_MS`. Called on each runs load, with or without a card on screen.
 */
export function forgetSettledAnswers(runs: readonly Pick<Run, "id" | "state">[], now = Date.now()) {
  for (const [k, aside] of setAside) if (now - aside.at >= KEEP_ACROSS_MS) setAside.delete(k);
  for (const r of runs) {
    if (WAITING.has(r.state)) continue;
    if (ENDED.has(r.state)) {
      forgetKeptAnswers(r.id);
      continue;
    }
    for (const [k, text] of [...keptAnswers]) {
      if (!ofRun(r.id)(k)) continue;
      keptAnswers.delete(k);
      if (text.trim()) setAside.set(k, { text, at: now });
    }
  }
}
