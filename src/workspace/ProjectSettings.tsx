import { useState, type ReactNode } from "react";
import { Button } from "../components/Button";
import { parseProject } from "./connectionsLogic";
import { FIELD } from "./connectionsUi";

/** Turns a failed save into its message, shown under the form. */
async function attempt(run: () => Promise<void>, setProblem: (p: string | null) => void, setBusy: (b: boolean) => void) {
  setBusy(true);
  setProblem(null);
  try {
    await run();
  } catch (e) {
    setProblem(e instanceof Error ? e.message : String(e));
  } finally {
    setBusy(false);
  }
}

function Problem({ text }: { text: string | null }): ReactNode {
  return text ? <p role="alert" className="m-0 text-sm text-ws-blocked">{text}</p> : null;
}

/** Adds a GitHub Project read through `gh` as `login`. A first read must work, so a missing scope shows here. */
export function AddProjectForm({ login, onAdd, onCancel }: { login: string; onAdd(login: string, owner: string, number: number): Promise<void>; onCancel(): void }) {
  const [who, setWho] = useState(login);
  const [where, setWhere] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const project = parseProject(where);
  return (
    <form
      aria-label="Add a GitHub Project"
      className="mt-3 grid gap-2 rounded-lg border border-ws-sep p-3 text-sm"
      onSubmit={(ev) => {
        ev.preventDefault();
        if (project && who.trim()) void attempt(() => onAdd(who.trim(), project.owner, project.number), setProblem, setBusy);
      }}
    >
      <h3 className="font-display m-0 text-base font-semibold">Add a GitHub Project</h3>
      <p className="m-0 text-ws-ink2">Gossamr reads it with the token gh holds for the login, and changes nothing on GitHub.</p>
      <input aria-label="GitHub login" placeholder="GitHub login" value={who} autoComplete="off" spellCheck={false} disabled={busy} onChange={(ev) => setWho(ev.target.value)} className={FIELD} />
      <input aria-label="Project" placeholder="owner/number, or the project's link" value={where} autoFocus autoComplete="off" spellCheck={false} disabled={busy} onChange={(ev) => setWhere(ev.target.value)} className={FIELD} />
      <Problem text={problem} />
      <div className="flex gap-2">
        <Button type="submit" variant="primary" size="sm" disabled={!project || !who.trim() || busy}>
          {busy ? "Adding…" : "Add project"}
        </Button>
        <Button variant="quiet" size="sm" disabled={busy} onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}

/** The single-select field whose options are the board's columns. Empty goes back to Status. */
export function ColumnsField({ field, onSave }: { field: string | undefined; onSave(field: string | null): Promise<void> }) {
  const [draft, setDraft] = useState(field ?? "");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const changed = draft.trim() !== (field ?? "");
  return (
    <form
      className="grid gap-1.5"
      onSubmit={(ev) => {
        ev.preventDefault();
        if (changed) void attempt(() => onSave(draft.trim() || null), setProblem, setBusy);
      }}
    >
      <p className="m-0">From {field ?? "Status"}, plus No Status for items with no value.</p>
      <div className="flex gap-2">
        <input aria-label="Field for the columns" placeholder="Status" value={draft} autoComplete="off" spellCheck={false} disabled={busy} onChange={(ev) => setDraft(ev.target.value)} className={`${FIELD} flex-1`} />
        <Button type="submit" variant="quiet" size="sm" disabled={!changed || busy}>
          Save
        </Button>
      </div>
      <Problem text={problem} />
    </form>
  );
}
