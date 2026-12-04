import { useEffect, useState, type ReactNode } from "react";
import { useBackend } from "../backend/useBackend";
import { Button } from "../components/Button";
import type { GhAccounts } from "../types";
import { AGENTS_GH, parseProject, pickLogin } from "./connectionsLogic";
import { FIELD } from "./connectionsUi";
import { VERBATIM } from "../components/verbatim";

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

/** Adds a GitHub Project read through `gh` as one of its logins. A first read must work, so a missing scope shows here. */
export function AddProjectForm({ login, onAdd, onCancel }: { login: string; onAdd(login: string, owner: string, number: number): Promise<void>; onCancel(): void }) {
  const backend = useBackend();
  const [found, setFound] = useState<GhAccounts | null>(null);
  const [who, setWho] = useState("");
  const [where, setWhere] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const project = parseProject(where);
  useEffect(() => {
    let live = true;
    backend?.githubAccounts().then(
      (accounts) => {
        if (!live) return;
        setFound(accounts);
        setWho(pickLogin(accounts, login));
      },
      (e) => live && setFound({ installed: true, accounts: [], message: `Couldn't ask gh: ${e instanceof Error ? e.message : String(e)}`, fix: null }),
    );
    return () => void (live = false);
  }, [backend, login]);
  const logins = found?.accounts.filter((a) => a.usable) ?? [];
  return (
    <form
      aria-label="Add a GitHub Project"
      className="mt-3 grid gap-2 rounded-lg border border-ws-sep p-3 text-sm"
      onSubmit={(ev) => {
        ev.preventDefault();
        if (project && who) void attempt(() => onAdd(who, project.owner, project.number), setProblem, setBusy);
      }}
    >
      <h3 className="font-display m-0 text-base font-semibold">Add a GitHub Project</h3>
      <p className="m-0 text-ws-ink2">Gossamr reads it with the token gh holds for the login, and changes it only through drafts you approve. {AGENTS_GH}</p>
      {found && logins.length === 0 ? (
        <p role="alert" className="m-0 text-sm text-ws-blocked">
          {found.message ?? "gh has no login on github.com that GitHub accepts."} {found.fix && <code>{found.fix}</code>}
        </p>
      ) : (
        <select aria-label="GitHub login" value={who} disabled={busy || !found} onChange={(ev) => setWho(ev.target.value)} className={FIELD}>
          {logins.map((a) => (
            <option key={a.login} value={a.login}>
              {a.login}
            </option>
          ))}
        </select>
      )}
      <input aria-label="Project" placeholder="owner/number, or the project's link" value={where} autoFocus {...VERBATIM} disabled={busy} onChange={(ev) => setWhere(ev.target.value)} className={FIELD} />
      <Problem text={problem} />
      <div className="flex gap-2">
        <Button type="submit" variant="primary" size="sm" disabled={!project || !who || busy}>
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
        <input aria-label="Field for the columns" placeholder="Status" value={draft} {...VERBATIM} disabled={busy} onChange={(ev) => setDraft(ev.target.value)} className={`${FIELD} flex-1`} />
        <Button type="submit" variant="quiet" size="sm" disabled={!changed || busy}>
          Save
        </Button>
      </div>
      <Problem text={problem} />
    </form>
  );
}
