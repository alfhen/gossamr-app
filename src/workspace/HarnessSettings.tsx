import { useEffect, useState } from "react";
import type { HarnessAction, HarnessServer, HarnessStatus } from "../types";
import { useBackend } from "../backend/useBackend";
import { Button } from "../components/Button";

const WORD: Record<HarnessStatus["state"], string> = { starting: "Starting", running: "Running", stopped: "Stopped", failed: "Failed" };
const COULD_NOT: Record<HarnessAction, string> = {
  start: "Couldn't start the harness. Try again.",
  restart: "Couldn't restart the harness. Try again.",
  stop: "Couldn't stop the harness. Try again.",
};

/** Whether the harness runs, its build, and what you can do about it. */
export function HarnessSection() {
  const backend = useBackend();
  const [status, setStatus] = useState<HarnessStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [unread, setUnread] = useState(false);
  const [asks, setAsks] = useState(0);
  const [failed, setFailed] = useState<HarnessAction | null>(null);
  useEffect(() => {
    if (!backend) return;
    let live = true;
    const read = () =>
      backend.harnessStatus().then(
        (next) => {
          if (!live) return;
          setStatus(next);
          setUnread(false);
        },
        () => live && setUnread(true),
      );
    void read();
    const off = backend.onHarnessChanged(() => void read());
    return () => {
      live = false;
      off();
    };
  }, [backend, asks]);
  const act = (action: HarnessAction) => {
    if (!backend) return;
    setBusy(true);
    setFailed(null);
    backend
      .harnessStatus(action)
      .then(setStatus, () => setFailed(action))
      .finally(() => setBusy(false));
  };
  if (unread && !status) {
    return (
      <div data-harness className="flex flex-wrap items-center gap-2">
        <span className="text-ws-ink2">Gossamr couldn't ask how the harness stands.</span>
        <Button onClick={() => setAsks((n) => n + 1)}>Try again</Button>
      </div>
    );
  }
  const home = (server: HarnessServer | null, token?: string) => {
    if (!backend) return Promise.reject(new Error("no backend"));
    setBusy(true);
    setFailed(null);
    return backend
      .harnessHome(server, token)
      .then(setStatus)
      .finally(() => setBusy(false));
  };
  return (
    <div className="grid gap-5">
      <HarnessView status={status} busy={busy} failed={failed} unread={unread} onRetry={() => setAsks((n) => n + 1)} onAction={act} />
      {status && <WhereAgentsRun status={status} busy={busy} onHome={home} />}
    </div>
  );
}

const FIELD = "min-w-0 rounded-lg border border-ws-sep2 bg-ws-win px-3 py-1.5 font-normal outline-none placeholder:text-ws-ink3 focus:border-ws-accent";

/** This Mac or your own server, reached over SSH. `onHome` rejects with why a move didn't happen. */
export function WhereAgentsRun({ status, busy, onHome }: { status: HarnessStatus; busy: boolean; onHome(server: HarnessServer | null, token?: string): Promise<void> }) {
  const [form, setForm] = useState<{ host: string; socket: string; token: string } | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const move = (server: HarnessServer | null, token?: string) => {
    setProblem(null);
    onHome(server, token).then(
      () => setForm(null),
      (e: unknown) => setProblem(e instanceof Error ? e.message : String(e)),
    );
  };
  return (
    <div data-where-agents-run className="grid gap-2.5 border-t border-ws-sep pt-4">
      <h3 className="m-0 text-sm font-semibold">Where agents run</h3>
      {status.server ? (
        <>
          <p className="m-0">
            Agents run on <span className="font-mono">{status.server.host}</span>. Pip's turns run there too, on the server's own logins.
          </p>
          <p className="m-0 text-ws-ink2">
            Agents started on this Mac wait there until you move back. Pip starts each conversation afresh after a move.
          </p>
          <div className="flex flex-wrap gap-2">
            <Button disabled={busy} onClick={() => move(null)}>
              Move agents back to this Mac
            </Button>
          </div>
        </>
      ) : form ? (
        <form
          aria-label="Your own server"
          className="grid gap-3"
          onSubmit={(ev) => {
            ev.preventDefault();
            if (!busy) move({ host: form.host.trim(), socket: form.socket.trim() }, form.token);
          }}
        >
          <p className="m-0 text-ws-ink2">
            On the server, run <code>harness token first</code>, then <code>harness serve</code>. Gossamr reaches it over SSH with your keys, so <code>ssh</code> to it must work
            without a password.
          </p>
          <label className="grid gap-1 text-sm font-semibold">
            Server
            <input value={form.host} disabled={busy} onChange={(ev) => setForm({ ...form, host: ev.target.value })} placeholder="you@build-box" autoComplete="off" autoCapitalize="off" spellCheck={false} className={FIELD} />
          </label>
          <label className="grid gap-1 text-sm font-semibold">
            Harness socket on the server
            <input value={form.socket} disabled={busy} onChange={(ev) => setForm({ ...form, socket: ev.target.value })} placeholder="/home/you/.local/share/gossamr-harness/harness.sock" autoComplete="off" autoCapitalize="off" spellCheck={false} className={`${FIELD} font-mono`} />
            <span className="text-sm font-normal text-ws-ink3">The path <code>harness serve</code> prints.</span>
          </label>
          <label className="grid gap-1 text-sm font-semibold">
            Token
            <input type="password" value={form.token} disabled={busy} onChange={(ev) => setForm({ ...form, token: ev.target.value })} autoComplete="off" autoCapitalize="off" spellCheck={false} className={`${FIELD} font-mono`} />
            <span className="text-sm font-normal text-ws-ink3">What <code>harness token first</code> printed. Gossamr keeps it in the Keychain.</span>
          </label>
          {problem && (
            <p role="alert" className="selectable m-0 text-sm text-ws-blocked [overflow-wrap:anywhere]">
              {problem}
            </p>
          )}
          <div className="flex flex-wrap gap-2">
            <Button type="submit" disabled={busy || !form.host.trim() || !form.socket.trim()}>
              Move agents there
            </Button>
            <Button variant="quiet" onClick={() => setForm(null)}>
              Cancel
            </Button>
          </div>
        </form>
      ) : (
        <>
          <p className="m-0">Agents run on this Mac.</p>
          <div className="flex flex-wrap gap-2">
            <Button disabled={busy} onClick={() => setForm({ host: "", socket: "", token: "" })}>
              Use your own server
            </Button>
          </div>
        </>
      )}
      {problem && !form && (
        <p role="alert" className="selectable m-0 text-sm text-ws-blocked [overflow-wrap:anywhere]">
          {problem}
        </p>
      )}
    </div>
  );
}

/** `failed` is the action whose call didn't come back, and `unread` a later read that failed, so the status shown is the one from before. */
export function HarnessView({
  status,
  busy,
  failed = null,
  unread = false,
  onRetry,
  onAction,
}: {
  status: HarnessStatus | null;
  busy: boolean;
  failed?: HarnessAction | null;
  unread?: boolean;
  onRetry?(): void;
  onAction(action: HarnessAction): void;
}) {
  /** Both stop every agent the harness runs, so each asks first. */
  const [asking, setAsking] = useState<"stop" | "restart" | null>(null);
  if (!status) return <p className="m-0 text-ws-ink2">Checking…</p>;
  const running = status.state === "running";
  return (
    <div data-harness className="grid gap-2.5">
      <p className="m-0 text-ws-ink2">
        {status.server ? "The harness on your server runs your agents. Start and stop it there." : "The harness runs your agents beside Gossamr, and keeps them running when you quit."}
      </p>
      <p className="m-0">
        <span data-harness-state>{WORD[status.state]}</span>
        {status.build && <span className="text-ws-ink2">, build {status.build}</span>}
        {status.update && status.bundledBuild && <span className="text-ws-ink2">. Gossamr has build {status.bundledBuild}.</span>}
      </p>
      {status.mock && (
        <p data-harness-mock className="m-0" role="note">
          Agents run on a mock script, not on Claude. Nothing they say is real.
        </p>
      )}
      {status.message && (
        <p className="m-0 text-ws-ink2" role={status.state === "failed" ? "alert" : undefined}>
          {status.message}
        </p>
      )}
      {unread && (
        <div className="flex flex-wrap items-center gap-2" role="alert">
          <span className="text-ws-ink2">Gossamr couldn't ask how the harness stands now.</span>
          <Button onClick={onRetry}>Try again</Button>
        </div>
      )}
      {failed && (
        <p className="m-0 text-ws-ink2" role="alert">
          {COULD_NOT[failed]}
        </p>
      )}
      {status.server ? (
        status.state === "failed" && (
          <div className="flex flex-wrap gap-2">
            <Button disabled={busy} onClick={() => onAction("start")}>
              Try again
            </Button>
          </div>
        )
      ) : asking ? (
        <div className="flex flex-wrap items-center gap-2">
          <span>{asking === "stop" ? "This stops every agent the harness runs." : "Restarting stops every agent the harness runs."}</span>
          <Button
            destructive
            disabled={busy}
            onClick={() => {
              setAsking(null);
              onAction(asking);
            }}
          >
            {asking === "stop" ? "Stop all" : "Restart"}
          </Button>
          <Button variant="quiet" onClick={() => setAsking(null)}>
            Cancel
          </Button>
        </div>
      ) : (
        <div className="flex flex-wrap gap-2">
          {status.update && (
            <Button disabled={busy} onClick={() => setAsking("restart")}>
              Restart the harness to update
            </Button>
          )}
          {(status.state === "stopped" || (status.state === "failed" && !status.update)) && (
            <Button disabled={busy} onClick={() => onAction("start")}>
              {status.state === "failed" ? "Try again" : "Start the harness"}
            </Button>
          )}
          {running && (
            <Button destructive disabled={busy} onClick={() => setAsking("stop")}>
              Stop all agents and the harness
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
