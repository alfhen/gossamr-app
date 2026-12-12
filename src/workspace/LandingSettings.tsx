import { useEffect, useState } from "react";
import { useBackend } from "../backend/useBackend";
import { Button } from "../components/Button";
import { Segmented } from "../components/Segmented";
import { landingFormProblem } from "../lib/landing";
import type { LandingMode, RepoLanding } from "../types";
import { FIELD } from "./connectionsUi";
import { VERBATIM } from "../components/verbatim";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Why a save failed, and what was sent: it shows only while the form still holds that. */
export interface SaveProblem {
  text: string;
  mode: LandingMode;
  bot: string;
}

/** A watched repo's landing settings: who merges a wave's pull requests, and the review bot whose approval counts. */
export function RepoLandingPanel({ connectionId, repo, onClose }: { connectionId: string; repo: string; onClose(): void }) {
  const backend = useBackend();
  const [saved, setSaved] = useState<RepoLanding | null>(null);
  const [problem, setProblem] = useState<SaveProblem | null>(null);
  const [loadFailed, setLoadFailed] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!backend) return;
    let live = true;
    backend.landingSettings(connectionId).then(
      (rows) => live && setSaved(rows.find((r) => r.repo === repo.toLowerCase()) ?? { repo, mode: "person", reviewBot: null, personLandedAt: null }),
      (e) => live && setLoadFailed(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [backend, connectionId, repo]);
  if (!backend) return null;
  const save = (mode: LandingMode, bot: string) => {
    setBusy(true);
    setProblem(null);
    const reviewBot = bot || null;
    backend
      .setLandingSettings(connectionId, repo, mode, reviewBot)
      .then(
        () => setSaved((s) => ({ repo, mode, reviewBot, personLandedAt: s?.personLandedAt ?? null })),
        (e) => setProblem({ text: errorText(e), mode, bot }),
      )
      .finally(() => setBusy(false));
  };
  return <LandingForm repo={repo} saved={saved} busy={busy} problem={problem} loadFailed={loadFailed} onSave={save} onClose={onClose} />;
}

export interface LandingFormProps {
  repo: string;
  saved: RepoLanding | null;
  busy: boolean;
  problem: SaveProblem | null;
  loadFailed?: string | null;
  onSave(mode: LandingMode, bot: string): void;
  onClose(): void;
}

export function LandingForm({ repo, saved, busy, problem, loadFailed = null, onSave, onClose }: LandingFormProps) {
  // Nothing in the app calls `Core::land` yet, so whatever was saved, you merge.
  const mode: LandingMode = "person";
  const [bot, setBot] = useState(saved?.reviewBot ?? "");
  useEffect(() => {
    setBot(saved?.reviewBot ?? "");
  }, [saved]);
  const typed = bot.trim();
  const local = landingFormProblem(mode, typed);
  const failed = problem && problem.mode === mode && problem.bot === typed ? problem.text : null;
  const shown = local ?? failed ?? loadFailed;
  // Until the saved settings arrive, loading them would overwrite whatever you typed.
  const locked = busy || !saved;
  return (
    <form
      aria-label={`Who merges in ${repo}`}
      className="col-span-3 grid gap-2 rounded-[10px] border border-ws-sep p-3 text-sm"
      onSubmit={(e) => {
        e.preventDefault();
        if (!local) onSave(mode, typed);
      }}
    >
      <Segmented
        kind="radio"
        label="Who merges a wave's pull requests"
        value={mode}
        onChange={() => undefined}
        options={[
          { value: "person", label: "I merge", disabled: locked },
          { value: "allFive", label: "Merge when all five hold", disabled: true, title: "Not available yet" },
        ]}
      />
      <p className="m-0 text-ws-ink3">
        Gossamr doesn't merge by itself yet. You merge each wave's pull requests.{saved?.mode === "allFive" && " You chose “Merge when all five hold” here before. It isn't on, and Save puts this repo on “I merge”."}
      </p>
      <p className="m-0 text-ws-ink3">
        Once Gossamr can merge, all five must hold: the head is the commit that was verified, the changed paths pass the gates on the default branch, CI is green, the review bot approved that commit, and the merge-safety verdict is safe. Until you have merged a wave here yourself, every wave will wait for you.
      </p>
      <input aria-label="Review bot" placeholder="Review bot, like coderabbitai[bot]" value={bot} {...VERBATIM} disabled={locked} onChange={(e) => setBot(e.target.value)} className={FIELD} />
      {shown && (
        <p className="m-0 text-ws-blocked" role="alert">
          {shown}
        </p>
      )}
      <p className="m-0 text-ws-ink3">Agents use gh as you, so one could still merge by itself. Branch protection that applies to admins, and a separate GitHub account for agents, close that.</p>
      <div className="flex gap-2">
        <Button type="submit" variant="primary" size="sm" disabled={locked || !!local}>
          Save
        </Button>
        <Button variant="plain" size="sm" onClick={onClose}>
          Close
        </Button>
      </div>
    </form>
  );
}
