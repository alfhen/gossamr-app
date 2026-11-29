import { useEffect, useState } from "react";
import { AGENT_STOPPING, RESUMED_HERE, type Run } from "../types";
import { Box, BoxTitle, Btn, CodeBox } from "./AgentSheet";
import { useRuns } from "./runsStore";

/** What a run handed over to Terminal offers in its sheet. */
export const HANDED_OVER_TEXT = "It is yours in Terminal now. Gossamr sends it no message until you resume it here.";
export const RESUME_ASK = "Did you quit it in Terminal? Gossamr starts it again here, and it can't work in both at once.";

/** A press in Resume here: the button itself, then "Yes, resume here" or "Not yet". */
export type ResumePress = "resumeHere" | "yes" | "notYet";

/**
 * What a press does: Resume here only asks whether you took the run back in Terminal, and only a yes to that question
 * takes it back. A yes with no question open does nothing.
 */
export function resumePress(asking: boolean, press: ResumePress): { asking: boolean; takeBack: boolean } {
  if (press === "resumeHere") return { asking: true, takeBack: false };
  return { asking: false, takeBack: press === "yes" && asking };
}

/**
 * A run handed over to Terminal: the provider's own resume command, to copy, Open in Terminal again, and Resume here,
 * which asks first whether you took it back.
 */
export function HandedOverBox({ run, onAttach }: { run: Run; onAttach(): void }) {
  const backend = useRuns((s) => s.backend);
  const [command, setCommand] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);
  const [refused, setRefused] = useState<string | null>(null);
  const [tries, setTries] = useState(0);
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let live = true;
    let again: ReturnType<typeof setTimeout> | undefined;
    setCommand(null);
    setRefused(null);
    // Asked again while the harness's own agent goes: the command is shown only once nothing else runs the session.
    const ask = () =>
      backend?.runsResumeCommand(run.id).then(
        (line) => live && (setCommand(line), setStopping(false)),
        (e: unknown) => {
          if (!live) return;
          const said = String(e instanceof Error ? e.message : e);
          const waits = said.includes(AGENT_STOPPING);
          setStopping(waits);
          // Any other reason, an agent that may still run among them, stays until the run changes.
          setRefused(waits ? null : said);
          if (waits) again = setTimeout(ask, 1000);
        },
      );
    void ask();
    return () => {
      live = false;
      clearTimeout(again);
    };
  }, [backend, run.id, run.lastDetail, tries]);
  const resume = async () => {
    setBusy(true);
    await useRuns.getState().takeBack(run.id);
    setBusy(false);
    setAsking(false);
  };
  const press = (pressed: ResumePress) => {
    const next = resumePress(asking, pressed);
    if (next.takeBack) return void resume();
    setAsking(next.asking);
  };
  return (
    <Box label="Handed over to Terminal">
      <BoxTitle icon="term" tone="plain">
        Handed over to Terminal
      </BoxTitle>
      <p className="m-0 text-sm text-ws-ink2">{HANDED_OVER_TEXT}</p>
      {command && <CodeBox text={command} what="the command" wrap />}
      {stopping && !command && <p className="m-0 text-sm text-ws-ink2">Stopping its agent…</p>}
      {refused && !command && (
        <p role="status" className="m-0 flex flex-wrap items-center gap-2 text-sm text-ws-ink2">
          <span className="min-w-0 [overflow-wrap:anywhere]">Couldn't show the command: {refused}</span>
          <Btn onClick={() => setTries((n) => n + 1)}>Retry</Btn>
        </p>
      )}
      {asking ? (
        <div role="group" aria-label="Resume here" className="grid gap-2">
          <p className="m-0 text-sm text-ws-ink">{RESUME_ASK}</p>
          <div className="flex flex-wrap gap-2">
            <Btn tone="primary" icon="play" disabled={busy} onClick={() => press("yes")}>
              {busy ? "Resuming…" : "Yes, resume here"}
            </Btn>
            <Btn disabled={busy} onClick={() => press("notYet")}>
              Not yet
            </Btn>
          </div>
        </div>
      ) : (
        <div className="flex flex-wrap gap-2">
          <Btn tone="primary" icon="play" onClick={() => press("resumeHere")}>
            Resume here
          </Btn>
          <Btn icon="term" onClick={onAttach}>
            Open in Terminal
          </Btn>
        </div>
      )}
    </Box>
  );
}

/** A run Resume here took back: it waits at rest for your message, which starts its next turn. */
export function ResumedHereBox({ run, answering }: { run: Run; answering: boolean }) {
  const [text, setText] = useState("");
  const ready = text.trim().length > 0 && !answering;
  const send = () => {
    if (!ready) return;
    void useRuns
      .getState()
      .answer(run.id, text)
      .then((ok) => ok && setText(""));
  };
  return (
    <Box label="Resumed here">
      <BoxTitle icon="play" tone="plain">
        Resumed here
      </BoxTitle>
      <p className="m-0 text-sm text-ws-ink2">{RESUMED_HERE}</p>
      <textarea
        aria-label="Your message"
        rows={3}
        value={text}
        disabled={answering}
        placeholder="Write your message"
        onChange={(ev) => setText(ev.target.value)}
        onKeyDown={(ev) => {
          if (ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) (ev.preventDefault(), send());
        }}
        className="w-full resize-y rounded-md border border-ws-sep2 bg-ws-win px-2.5 py-1.5 leading-normal text-ws-ink outline-offset-2 disabled:opacity-60"
      />
      <div>
        <Btn tone="primary" icon="play" disabled={!ready} title={text.trim() ? undefined : "Write a message first"} onClick={send}>
          {answering ? "Sending…" : "Send message"}
        </Btn>
      </div>
      <p className="m-0 text-xs text-ws-ink3">Only the agent sees your message; nothing goes to Jira.</p>
    </Box>
  );
}
