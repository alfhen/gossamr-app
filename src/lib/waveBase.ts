/** Why Start turns down a wave with a base, word for word as the desktop backend says it (`BASE_NOT_YET`). */
export const WAVE_BASE_NOT_YET = "The pipeline can't build on another branch yet, so a wave with a base can't start.";

/** The branches a wave's agent is stopped for pushing to: the default branch, and its base when it has one. */
export function waveGuarded(base: string | null): string {
  return base ? `the default branch or ${base}` : "the default branch";
}
