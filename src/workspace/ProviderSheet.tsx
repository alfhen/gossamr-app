import { useEffect, useRef, useState } from "react";
import { useBackend } from "../backend/useBackend";
import { Beta } from "../components/Beta";
import { Button } from "../components/Button";
import { Segmented } from "../components/Segmented";
import { nameProblem, NAME_LIMIT } from "../lib/connectionName";
import type { Driver } from "../lib/models";
import { driverLabel, providerKind } from "../lib/providerKinds";
import type { ConnectionInfo } from "../types";
import { useWorkspace } from "../workspaceStore";
import { ConnectFrame } from "./ConnectGithub";
import { useConnectionsUi } from "./connectionsUi";
import { accountOf, suggestedFolder, usualSetupOffered } from "./providerLogic";
import { useProviderUi } from "./providerUi";
import { messageOf, useToasts } from "./toasts";
import { VERBATIM } from "../components/verbatim";

const FIELD = "rounded-lg border border-ws-sep2 bg-ws-win px-3 py-1.5 font-normal outline-none placeholder:text-ws-ink3 focus:border-ws-accent";

type FolderChoice = "own" | "usual";

export interface ProviderFormValues {
  name: string;
  choice: FolderChoice;
  folder: string;
}

export interface ProviderFormProps {
  driver: Driver;
  values: ProviderFormValues;
  usualOffered: boolean;
  busy: boolean;
  error: string | null;
  onChange(patch: Partial<ProviderFormValues>): void;
  onSubmit(): void;
  onCancel(): void;
}

export function ProviderFormView({ driver, values, usualOffered, busy, error, onChange, onSubmit, onCancel }: ProviderFormProps) {
  const kind = providerKind(driver);
  const label = driverLabel(driver);
  const folderName = kind?.folder?.name ?? null;
  const folderLabel = folderName ? folderName[0].toUpperCase() + folderName.slice(1) : "";
  const problem = values.name.trim() ? nameProblem(values.name) : null;
  const usual = values.choice === "usual" || !folderName;
  const ready = values.name.trim() !== "" && problem === null && (usual ? usualOffered : values.folder.trim() !== "");
  return (
    <form
      aria-label={`Add ${label}`}
      onSubmit={(ev) => {
        ev.preventDefault();
        if (ready && !busy) onSubmit();
      }}
      className="grid gap-3.5"
    >
      <div>
        <h2 className="font-display m-0 flex items-center gap-2 text-lg font-semibold">
          Add {label}
          {kind?.beta && <Beta />}
        </h2>
        <p className="mt-1 mb-0 text-ws-ink2">{folderName ? `Each ${label} has its own ${folderName}, so its login, settings and history stay apart.` : `${label} has one login, your usual setup, so you add it once.`}</p>
      </div>
      <label className="grid gap-1 text-sm font-semibold">
        Name
        <input value={values.name} disabled={busy} autoFocus maxLength={NAME_LIMIT * 2} autoComplete="off" spellCheck={false} placeholder={`${label} work`} onChange={(ev) => onChange({ name: ev.target.value })} className={FIELD} />
        {problem && (
          <span role="status" className="font-normal text-ws-blocked">
            {problem}
          </span>
        )}
      </label>
      <div className="grid gap-2">
        {usualOffered && folderName && (
          <Segmented
            kind="radio"
            label={folderLabel}
            value={values.choice}
            onChange={(choice) => onChange({ choice })}
            options={[
              { value: "own", label: "Its own folder" },
              { value: "usual", label: "My usual setup" },
            ]}
          />
        )}
        {!usual ? (
          <label className="grid gap-1 text-sm font-semibold">
            {folderLabel}
            <input value={values.folder} disabled={busy} {...VERBATIM} placeholder={suggestedFolder(driver, `${label} work`)} onChange={(ev) => onChange({ folder: ev.target.value })} className={`${FIELD} font-mono text-sm`} />
            <span className="font-normal text-ws-ink3">Gossamr creates it if it doesn't exist.</span>
          </label>
        ) : usualOffered ? (
          <p className="m-0 text-sm text-ws-ink3">Uses the login {label} already has on this Mac.</p>
        ) : (
          <p role="status" className="m-0 text-sm text-ws-ink2">
            You already have {label}. It has one login, your usual setup.
          </p>
        )}
      </div>
      <p className="m-0 text-sm text-ws-ink3">Gossamr runs each agent on the login you pick. It never switches between logins by itself.</p>
      {error && (
        <p role="alert" className="selectable m-0 text-ws-blocked [overflow-wrap:anywhere]">
          {error}
        </p>
      )}
      <div className="flex justify-end gap-2">
        <Button variant="quiet" disabled={busy} onClick={onCancel}>
          Cancel
        </Button>
        <Button variant="primary" type="submit" disabled={!ready || busy}>
          {busy ? "Adding…" : `Add ${label}`}
        </Button>
      </div>
    </form>
  );
}

export interface SignInStepProps {
  row: ConnectionInfo | undefined;
  checking: boolean;
  copied: boolean;
  onCopy(command: string): void;
  onOpenTerminal(): void;
  onCheck(): void;
  onDone(): void;
}

export function SignInStepView({ row, checking, copied, onCopy, onOpenTerminal, onCheck, onDone }: SignInStepProps) {
  const label = driverLabel(row?.driver ?? "claude");
  const status = row?.status ?? null;
  const account = row ? accountOf(row) : null;
  // agy can't say who is signed in, so a ready Gemini is not called authenticated and keeps its sign-in.
  const kind = providerKind(row?.driver);
  const unchecked = status?.state === "ready" && kind?.checksSignIn === false;
  const command = status?.state === "notSignedIn" ? status.fix : unchecked ? (kind?.signIn ?? null) : null;
  const group = useRef<HTMLDivElement>(null);
  // The form's Name input is gone by now; with focus on the body, Escape would reach the page's handler instead of the sheet's.
  useEffect(() => group.current?.focus({ preventScroll: true }), []);
  return (
    <div ref={group} tabIndex={-1} aria-label={`Sign in to ${row?.displayName ?? label}`} role="group" className="grid gap-3.5 outline-none">
      <div>
        <h2 className="font-display m-0 text-lg font-semibold">{row?.displayName ?? label} is added</h2>
        {unchecked ? (
          <p role="status" className="mt-1 mb-0 text-ws-ink2">
            {status?.message} To sign in now, run this in Terminal.
          </p>
        ) : status?.state === "ready" ? (
          <p role="status" className="mt-1 mb-0 text-ws-ink">
            Authenticated · {account}
          </p>
        ) : (
          <p className="mt-1 mb-0 text-ws-ink2">{status?.state === "notSignedIn" && status.fix ? `Sign in as this ${label}. Run this in Terminal, then check again.` : (status?.message ?? "Checking…")}</p>
        )}
      </div>
      {command && (
        <div className="flex flex-wrap items-center gap-2">
          <code className="selectable rounded bg-ws-sel px-1.5 py-0.5 font-mono text-xs [overflow-wrap:anywhere]">{command}</code>
          <Button size="sm" onClick={() => onCopy(command)}>
            {copied ? "Copied" : "Copy"}
          </Button>
          <Button size="sm" onClick={onOpenTerminal}>
            Open Terminal
          </Button>
        </div>
      )}
      <div className="flex justify-end gap-2">
        {status?.state !== "ready" && (
          <Button disabled={checking} onClick={onCheck}>
            {status?.fix ? "I've run it, check again" : "Check again"}
          </Button>
        )}
        <Button variant="primary" onClick={onDone}>
          Done
        </Button>
      </div>
    </div>
  );
}

function AddProvider({ driver, onClose }: { driver: Driver; onClose(): void }) {
  const backend = useBackend();
  const connections = useWorkspace((s) => s.connections);
  const usualOffered = usualSetupOffered(connections, driver);
  const [values, setValues] = useState<ProviderFormValues>({ name: "", choice: providerKind(driver)?.folder ? "own" : "usual", folder: "" });
  const [folderTyped, setFolderTyped] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [added, setAdded] = useState<string | null>(null);
  const [checking, setChecking] = useState(false);
  const [copied, setCopied] = useState(false);

  const change = (patch: Partial<ProviderFormValues>) => {
    if (patch.folder !== undefined) setFolderTyped(true);
    const follows = patch.name !== undefined && patch.folder === undefined && !folderTyped;
    setValues((v) => ({ ...v, ...patch, ...(follows ? { folder: suggestedFolder(driver, patch.name ?? "") } : {}) }));
  };

  const submit = async () => {
    if (!backend) return;
    setBusy(true);
    setError(null);
    try {
      const row = await backend.providerAdd(driver, values.name.trim(), values.choice === "own" ? values.folder.trim() : undefined);
      await useWorkspace.getState().refreshConnections();
      useConnectionsUi.getState().select(row.id);
      setAdded(row.instanceId);
    } catch (e) {
      setError(messageOf(e));
    } finally {
      setBusy(false);
    }
  };

  const row = connections.find((c) => c.instanceId === added);
  const check = async () => {
    setChecking(true);
    try {
      await useWorkspace.getState().refreshConnections(true);
    } finally {
      setChecking(false);
    }
  };
  const copy = (command: string) =>
    navigator.clipboard?.writeText(command).then(
      () => {
        setCopied(true);
        setTimeout(() => setCopied(false), 2000);
      },
      () => useToasts.getState().push("Couldn't copy it. Select it and copy by hand."),
    );
  const openTerminal = () => added && backend?.connectionOpenTerminal(added).catch((e) => useToasts.getState().push(`Couldn't open Terminal: ${messageOf(e)}`));

  return (
    <ConnectFrame label={`Add ${driverLabel(driver)}`} takesEscape onClose={() => !busy && onClose()}>
      {added === null ? (
        <ProviderFormView driver={driver} values={values} usualOffered={usualOffered} busy={busy} error={error} onChange={change} onSubmit={() => void submit()} onCancel={onClose} />
      ) : (
        <SignInStepView row={row} checking={checking} copied={copied} onCopy={(c) => void copy(c)} onOpenTerminal={() => void openTerminal()} onCheck={() => void check()} onDone={onClose} />
      )}
    </ConnectFrame>
  );
}

/** The sheet opened from + Add or the palette. */
export function AddProviderDialog() {
  const driver = useProviderUi((s) => s.adding);
  const close = useProviderUi((s) => s.closeAdd);
  const ready = useWorkspace((s) => s.status === "ready");
  if (!driver || !ready) return null;
  return <AddProvider key={driver} driver={driver} onClose={close} />;
}
