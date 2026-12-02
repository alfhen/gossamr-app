import { useEffect, useState } from "react";
import { useBackend } from "../backend/useBackend";
import { Button } from "../components/Button";
import { loginOf, reviewBotProblem } from "../lib/landing";
import type { LandingMode, RepoLanding } from "../types";
import { FIELD } from "./connectionsUi";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A watched repo's landing settings: who merges a wave's pull requests, and the review bot whose approval counts. */
export function RepoLandingPanel({ connectionId, repo, onClose }: { connectionId: string; repo: string; onClose(): void }) {
  const backend = useBackend();
  const [saved, setSaved] = useState<RepoLanding | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!backend) return;
    let live = true;
    backend.landingSettings(connectionId).then(
      (rows) => live && setSaved(rows.find((r) => r.repo === repo.toLowerCase()) ?? { repo, mode: "person", reviewBot: null, personLandedAt: null }),
      (e) => live && setProblem(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [backend, connectionId, repo]);
  if (!backend) return null;
  const save = (mode: LandingMode, reviewBot: string | null) => {
    setBusy(true);
    setProblem(null);
    backend
      .setLandingSettings(connectionId, repo, mode, reviewBot)
      .then(() => setSaved((s) => ({ repo, mode, reviewBot, personLandedAt: s?.personLandedAt ?? null })), (e) => setProblem(errorText(e)))
      .finally(() => setBusy(false));
  };
  return <LandingForm repo={repo} owner={loginOf(connectionId)} saved={saved} busy={busy} problem={problem} onSave={save} onClose={onClose} />;
}

export interface LandingFormProps {
  repo: string;
  owner: string;
  saved: RepoLanding | null;
  busy: boolean;
  problem: string | null;
  onSave(mode: LandingMode, reviewBot: string | null): void;
  onClose(): void;
}

export function LandingForm({ repo, owner, saved, busy, problem, onSave, onClose }: LandingFormProps) {
  const [mode, setMode] = useState<LandingMode>(saved?.mode ?? "person");
  const [bot, setBot] = useState(saved?.reviewBot ?? "");
  useEffect(() => {
    setMode(saved?.mode ?? "person");
    setBot(saved?.reviewBot ?? "");
  }, [saved]);
  const typed = bot.trim();
  const shown = problem ?? (typed ? reviewBotProblem(typed, owner) : null) ?? (mode === "allFive" && !typed ? "Name the review bot first. Without its approval nothing merges by itself." : null);
  const radio = (value: LandingMode, label: string) => (
    <label className="flex items-center gap-2">
      <input type="radio" name={`landing-${repo}`} checked={mode === value} disabled={busy} onChange={() => setMode(value)} />
      <span>{label}</span>
    </label>
  );
  return (
    <form
      aria-label={`Landing in ${repo}`}
      className="col-span-3 grid gap-2 rounded-[10px] border border-ws-sep p-3 text-sm"
      onSubmit={(e) => {
        e.preventDefault();
        if (!shown || problem) onSave(mode, typed || null);
      }}
    >
      <fieldset className="m-0 grid gap-1 border-0 p-0">
        <legend className="mb-1 font-semibold">Who merges a wave's pull requests</legend>
        {radio("person", "I merge")}
        {radio("allFive", "Merge when all five hold")}
      </fieldset>
      <p className="m-0 text-ws-ink3">
        All five: the head is the commit that was verified, the changed paths pass the gates on the default branch, CI is green, the review bot approved that commit, and the merge-safety check says safe. Until you have merged a wave here yourself, every wave waits for you.
      </p>
      <input aria-label="Review bot" placeholder="Review bot, like coderabbitai[bot]" value={bot} autoComplete="off" spellCheck={false} disabled={busy} onChange={(e) => setBot(e.target.value)} className={FIELD} />
      {shown && (
        <p className="m-0 text-ws-blocked" role="alert">
          {shown}
        </p>
      )}
      <p className="m-0 text-ws-ink3">Agents use gh as you, so one could still merge by itself. Branch protection that applies to admins, and a separate GitHub account for agents, close that.</p>
      <div className="flex gap-2">
        <Button type="submit" variant="primary" size="sm" disabled={busy || !saved || (!!shown && !problem)}>
          Save
        </Button>
        <Button variant="plain" size="sm" onClick={onClose}>
          Close
        </Button>
      </div>
    </form>
  );
}
