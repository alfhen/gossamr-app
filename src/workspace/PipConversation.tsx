import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type RefObject } from "react";
import { useAutoHeight } from "../components/autoHeight";
import { Markdown } from "../components/Markdown";
import { draftsForTurn, targetOf } from "../lib/proposals";
import { REMOVED_TURN } from "../backend/claude";
import { useClaude, type Turn } from "../claudeStore";
import { filesIn } from "../lib/attachments";
import { runRef } from "../lib/runNames";
import { labelsByRun } from "../lib/workstreamStage";
import { workstreamOfConversation } from "../lib/conversations";
import { MAX_IMAGES, defaultQuestion } from "../lib/pipImages";
import type { ConnectionInfo, ItemRef, PipQuestion, Proposal, Workstream, WorkstreamView } from "../types";
import { LiveDraftPreview } from "./DraftPreview";
import { PIP_INPUT_ID, PIP_ROOT, stepDraftCards, upToNewestDraft } from "./draftKeys";
import { PipRunStrip } from "./PipRunCard";
import { upToTimeline } from "./timelineKeys";
import { AttachButton, AttachedThumbs, TurnImages, type useAttachments } from "./PipImages";
import { currentContext } from "./pipHooks";
import { appliedState, usePip, type AppliedState, type PipAnswering } from "./pipStore";
import { useRuns } from "./runsStore";
import { useTabs, type Route } from "./tabsStore";
import { contextFor, useWorkstreams } from "./workstreamsStore";
import { maskSecrets } from "../lib/riskyText";
import { Button } from "../components/Button";
import { PipAvatar } from "./PipAvatar";
import { PipWorkSlot } from "./PipWork";
import { useWorkspace } from "../workspaceStore";
import { primaryConnection } from "./domains";
import { shownKeyOf } from "../lib/shownKey";

export { PIP_INPUT_ID };
/** The Pip pane's conversation when no workstream is in focus, and each workstream's own (`ws:<id>`). */
export { GENERAL_CONVERSATION, workstreamConversation } from "../lib/conversations";

const APPLIED: Record<AppliedState, { title: string; action: string | null }> = {
  applied: { title: "View updated", action: "Undo" },
  undone: { title: "View restored", action: "Redo" },
  changed: { title: "View updated", action: null },
  gone: { title: "View updated", action: null },
};

/** A filter Pip put on a tab, inside the answer that asked for it. */
export function AppliedCard({ note, state, onAct }: { note: string; state: AppliedState; onAct(): void }) {
  const { title, action } = APPLIED[state];
  return (
    <div role="status" className="flex items-center gap-2 rounded-[10px] border border-ws-pip bg-ws-pip-soft px-2.5 py-1.5 text-ws-pip">
      <span aria-hidden>◉</span>
      <div className="grid min-w-0">
        <b>{title}</b>
        <span className="truncate text-sm font-normal text-ws-ink2">{state === "changed" ? `${note} · You changed it since` : note}</span>
      </div>
      {action && (
        <Button variant="pip" size="sm" className="ml-auto shrink-0" onClick={onAct}>
          {action}
        </Button>
      )}
    </div>
  );
}

function LiveApplied({ requestId }: { requestId: string }) {
  const applied = usePip((s) => s.applied[requestId]);
  const tabs = useTabs((s) => s.tabs);
  if (!applied) return null;
  const state = appliedState(applied, tabs);
  return <AppliedCard note={applied.note} state={state} onAct={() => (state === "applied" ? usePip.getState().undoApplied(requestId) : usePip.getState().redoApplied(requestId))} />;
}

const WAKE_LINE = /^\[Event\] (?:run (\S+)|a run) \(\w+\) ([^;]+)/;
const WAKE_STATE: Record<string, string> = { Done: "finished", Failed: "failed", Stopped: "stopped" };

/** What a wake turn's muted line says, in parts: the run it names (by its label, else its short id) and that run's id, so the line can link to it. */
export interface WakeParts {
  /** "run R2", "a run", or null when the prompt has no event lines. */
  who: string | null;
  /** The id of the run named, when the event names one. */
  runId: string | null;
  /** What follows the run: " finished", " finished and 1 more". */
  rest: string;
}

/** The parts of a wake turn's header, from the turn's event lines (`WAKE_LINE`). */
export function wakeParts(prompt: string, labels: ReadonlyMap<string, string>): WakeParts {
  const events = prompt
    .split("\n")
    .map((l) => WAKE_LINE.exec(l.trim()))
    .filter((m): m is RegExpExecArray => m !== null);
  if (!events.length) return { who: null, runId: null, rest: "" };
  const state = (s: string) => WAKE_STATE[s.trim()] ?? "needs you";
  const [, id, first] = events[0];
  const more = events.length > 1 ? ` and ${events.length - 1} more` : "";
  return { who: id ? `run ${labels.get(id) ?? runRef({ id })}` : "a run", runId: id ?? null, rest: ` ${state(first)}${more}` };
}

/**
 * The muted line a wake turn opens with in place of a question: "Pip picked this up: run R2 finished", the run named by
 * its label in its workstream (`labels`), else its short id, from the turn's event lines.
 */
export function wakeHeader(prompt: string, labels: ReadonlyMap<string, string>): string {
  const { who, rest } = wakeParts(prompt, labels);
  return who ? `Pip picked this up: ${who}${rest}` : "Pip picked this up";
}

/**
 * Opens the run a wake turn is about: its sheet opens over the screen the person is on.
 */
export function openWakeRun(runId: string) {
  useRuns.getState().openRun(runId, { stay: true });
}

function WakeHeader({ turn }: { turn: Turn }) {
  const runs = useRuns((s) => s.runs);
  const { who, runId, rest } = wakeParts(turn.prompt, labelsByRun(runs));
  return (
    <p data-wake-header className="m-0 flex flex-wrap items-center gap-x-1.5 text-sm text-ws-ink3">
      <span aria-hidden className="size-1.5 rounded-full bg-ws-pip" />
      {who === null ? (
        "Pip picked this up"
      ) : (
        <span>
          Pip picked this up:{" "}
          {runId && runs.some((r) => r.id === runId) ? (
            <button type="button" data-wake-run={runId} title="Show this run" onClick={() => openWakeRun(runId)} className="rounded-md text-ws-ink2 underline-offset-2 hover:text-ws-pip hover:underline focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ws-pip">
              {who}
            </button>
          ) : (
            who
          )}
          {rest}
        </span>
      )}
    </p>
  );
}

/** More than about three lines of a wake's answer is folded away behind Show more. */
const WAKE_LINES = 3;
const WAKE_CHARS = 240;
export const wakeIsLong = (text: string) => text.trim().split(/\n+/).length > WAKE_LINES || text.length > WAKE_CHARS;

export const overflows = (el: { scrollHeight: number; clientHeight: number }) => el.scrollHeight > el.clientHeight;

export const WAKE_FADE = "[mask-image:linear-gradient(to_bottom,black_70%,transparent)]";

/** A wake's answer, at most about three lines until the person asks for the rest. The fade shows only when the clip hides something. */
function WakeText({ id, text }: { id: string; text: string }) {
  const [open, setOpen] = useState(false);
  const [cut, setCut] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const long = wakeIsLong(text);
  const folded = long && !open;
  const panel = `wake-text-${id}`;
  useLayoutEffect(() => {
    const el = box.current;
    if (!el || !folded) {
      setCut(false);
      return;
    }
    const measure = () => setCut(overflows(el));
    measure();
    const watch = new ResizeObserver(measure);
    watch.observe(el);
    return () => watch.disconnect();
  }, [folded, text]);
  return (
    <div className="grid gap-0.5">
      <div ref={box} id={panel} data-wake-text data-clamped={folded ? "true" : undefined} data-overflows={folded && cut ? "true" : undefined} className={`ws-legacy text-ws-ink2 ${folded ? "max-h-[3lh] overflow-hidden" : ""} ${folded && cut ? WAKE_FADE : ""}`}>
        <Markdown text={text} />
      </div>
      {long && (
        <button type="button" aria-expanded={open} aria-controls={panel} aria-label={open ? "Show less of Pip's answer" : "Show more of Pip's answer"} onClick={() => setOpen(!open)} className="justify-self-start rounded-md text-xs font-semibold text-ws-ink2 hover:underline focus-visible:outline-2 focus-visible:outline-ws-pip">
          {open ? "Show less" : "Show more"}
        </button>
      )}
    </div>
  );
}

/** Why a wake turn ended without an answer, said quietly: the person wrote first, or stopped it. */
const setAside = (turn: Turn) => turn.kind === "wake" && turn.status === "failed" && (turn.error === REMOVED_TURN || turn.error === "Stopped");

/** One question and Pip's answer to it, with the drafts the answer made. `afterQueued` says a queued turn waits behind another queued one. A wake has no question: a muted line says what woke Pip. */
export function TurnView({ turn, proposals, afterQueued = false }: { turn: Turn; proposals: Proposal[]; afterQueued?: boolean }) {
  const drafts = draftsForTurn(proposals, turn.requestId);
  const working = turn.status === "running" && !turn.text;
  if (turn.kind === "wake") {
    return (
      <div data-turn-kind="wake" data-turn-status={turn.status} className="grid gap-1">
        <WakeHeader turn={turn} />
        {turn.steps.length > 0 && (
          <ul className="m-0 grid list-none gap-1 p-0 text-sm text-ws-ink2">
            {turn.steps.map((s, i) => (
              <li key={i} className="flex items-center gap-1.5">
                <span className="size-1.5 rounded-full bg-ws-done" />
                {s}
              </li>
            ))}
          </ul>
        )}
        <PipWorkSlot working={working} line="Reading what happened" since={turn.startedAt ?? turn.at} />
        {turn.text && <WakeText id={turn.requestId} text={turn.text} />}
        {drafts.map((p) => (
          <LiveDraftPreview key={p.id} proposal={p} />
        ))}
        {setAside(turn) && <p className="m-0 text-sm text-ws-ink3">Set aside</p>}
        {turn.status === "failed" && !setAside(turn) && (
          <p role="alert" className="m-0 rounded-md bg-ws-blocked-soft px-3 py-2 text-ws-blocked">
            {turn.error ?? "Pip stopped"}
          </p>
        )}
      </div>
    );
  }
  return (
    <div data-turn-kind="user" data-turn-status={turn.status} className="grid gap-2">
      {turn.images && <TurnImages images={turn.images} />}
      {!turn.images && !!turn.imageCount && (
        <p className="m-0 justify-self-end text-xs text-ws-ink3">
          {turn.imageCount === 1 ? "1 image was sent with this; it isn't kept." : `${turn.imageCount} images were sent with this; they aren't kept.`}
        </p>
      )}
      <div data-user-bubble className="max-w-[85%] justify-self-end rounded-[14px_14px_4px_14px] bg-ws-accent-soft px-3 py-1.5 whitespace-pre-wrap text-ws-ink shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--color-ws-accent)_26%,transparent)] [overflow-wrap:anywhere]">
        {maskSecrets(turn.shown ?? turn.prompt)}
        {turn.quote && <blockquote className="m-0 mt-1 line-clamp-2 border-l-2 border-ws-accent/40 pl-2 text-sm text-ws-ink2">{maskSecrets(turn.quote)}</blockquote>}
      </div>
      {turn.status === "queued" && (
        <div className="flex items-center justify-end gap-1.5 text-sm text-ws-ink3">
          <span>{afterQueued ? "Queued, runs after the question before it" : "Queued, runs after the current answer"}</span>
          <Button variant="quiet" size="sm" iconOnly aria-label="Remove this question" title="Remove this question" onClick={() => useClaude.getState().remove(turn.requestId)}>
            ×
          </Button>
        </div>
      )}
      {turn.steps.length > 0 && (
        <ul className="m-0 grid list-none gap-1 p-0 text-sm text-ws-ink2">
          {turn.steps.map((s, i) => (
            <li key={i} className="flex items-center gap-1.5">
              <span className="size-1.5 rounded-full bg-ws-done" />
              {s}
            </li>
          ))}
        </ul>
      )}
      <PipWorkSlot working={working} line={`Looking at ${turn.looking ?? "the screen"}`} since={turn.startedAt ?? turn.at} />
      {turn.text && (
        <div className="grid grid-cols-[22px_minmax(0,1fr)] gap-2">
          <span aria-hidden className="pt-0.5">
            <PipAvatar size={22} />
          </span>
          <div data-pip-answer className="ws-legacy min-w-0">
            <Markdown text={turn.text} />
          </div>
        </div>
      )}
      <LiveApplied requestId={turn.requestId} />
      {drafts.map((p) => (
        <LiveDraftPreview key={p.id} proposal={p} />
      ))}
      {turn.status === "failed" && turn.error === REMOVED_TURN && <p className="m-0 justify-self-end text-sm text-ws-ink3">Removed before it started</p>}
      {turn.status === "failed" && turn.error !== REMOVED_TURN && (
        <p role="alert" className="m-0 rounded-md bg-ws-blocked-soft px-3 py-2 text-ws-blocked">
          {turn.error ?? "Pip stopped"}
        </p>
      )}
    </div>
  );
}

/** Whether a draft is about `ticket`. */
const onTicket = (p: Proposal, ticket: ItemRef) => {
  const target = targetOf(p.intent);
  // The key is for display only: a moved or renamed ticket keeps its id.
  return target?.externalId === ticket.externalId && target.connectionId === ticket.connectionId;
};

/** Drafts split for a pane about one ticket: those on it, shown, and the rest, folded away. With no ticket, all are shown. */
export function draftsForTicket(drafts: readonly Proposal[], ticket: ItemRef | null): { shown: Proposal[]; others: Proposal[] } {
  if (!ticket) return { shown: [...drafts], others: [] };
  return { shown: drafts.filter((p) => onTicket(p, ticket)), others: drafts.filter((p) => !onTicket(p, ticket)) };
}

/** The row that folds a ticket pane's drafts on other tickets: "+3 drafts on other tickets". */
export const otherTicketsRow = (n: number) => `+${n} draft${n === 1 ? "" : "s"} on other tickets`;

/**
 * Drafts still waiting that no question in this conversation made, such as ones from before a restart. In a pane about
 * one ticket (`ticket`), that ticket's drafts are listed and the rest fold into one row, so the conversation isn't pushed
 * below drafts about other work.
 */
export function EarlierDrafts({ proposals, turns, ticket = null }: { proposals: Proposal[]; turns: Turn[]; ticket?: ItemRef | null }) {
  const [unfolded, setUnfolded] = useState(false);
  const asked = new Set(turns.map((t) => t.requestId));
  const unasked = (p: Proposal) => !(p.origin.type === "chat" && asked.has(p.origin.requestId));
  const waiting = proposals.filter((p) => p.state.type === "pending" && unasked(p));
  /** The drafts this section has shown waiting. */
  const shown = useRef(new Set<string>());
  for (const p of waiting) shown.current.add(p.id);
  // A draft that waited here and was retired (another move of the ticket was approved, say) stays, collapsed with why,
  // rather than vanishing from under the person.
  const retired = proposals.filter((p) => p.state.type === "retired" && shown.current.has(p.id)).sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  if (!waiting.length && !retired.length) return null;
  const { shown: listed, others } = draftsForTicket([...waiting, ...retired], ticket);
  return (
    <section aria-label="Drafts" className="grid gap-1.5">
      <h3 className="m-0 text-sm font-semibold text-ws-ink2">
        Drafts waiting <span className="font-normal">{waiting.length}</span>
      </h3>
      {listed.map((p) => (
        <LiveDraftPreview key={p.id} proposal={p} />
      ))}
      {others.length > 0 && (
        <Button variant="plain" size="sm" className="justify-self-start" data-other-tickets aria-expanded={unfolded} onClick={() => setUnfolded(!unfolded)}>
          <span aria-hidden>{unfolded ? "▾ " : "▸ "}</span>
          {otherTicketsRow(others.length)}
        </Button>
      )}
      {unfolded &&
        others.map((p) => (
          <LiveDraftPreview key={p.id} proposal={p} />
        ))}
    </section>
  );
}

const NO_TURNS: Turn[] = [];

/** Whether a turn in this conversation is still being answered. */
export function useAnswering(conversation: string): boolean {
  return useClaude((s) => (s.byTicket[conversation]?.turns ?? NO_TURNS).some((t) => t.status === "running"));
}

/**
 * The one sentence a workstream's empty conversation opens with: what it is for.
 */
export function workstreamIntro(workstream: Pick<Workstream, "itemKey" | "title"> | null): string {
  const key = workstream?.itemKey ?? null;
  const title = workstream?.title?.trim() || null;
  const rest = key && (title === key || title?.startsWith(`${key} `)) ? title.slice(key.length).trim() : title;
  const name = rest ? (key ? `${shownKeyOf(key)} ${rest}` : rest) : key ? shownKeyOf(key) : "this workstream";
  return `Everything for ${name} stays here: its agents, drafts and our conversation.`;
}

/** What General's empty conversation opens with: about tickets only when there is a tracker to hold them. */
export const generalIntro = (tracker: boolean): string =>
  tracker ? "Ask me about a ticket, or tell me what to show or draft." : "Ask me about your workstreams and repositories, or tell me what to show or draft.";

/** Whether General may talk of tickets. Until the connections load it assumes a tracker, as the workspace does. */
export const talksOfTickets = (s: { connections: readonly ConnectionInfo[]; connectionsLoaded: boolean }): boolean => !s.connectionsLoaded || primaryConnection(s.connections) !== undefined;

export const useGeneralIntro = (): string => generalIntro(useWorkspace(talksOfTickets));

/**
 * The conversation itself: running agents, drafts left from before, then each question with its answer. Up and down move
 * between its draft cards.
 */
export function PipConversation({ conversation, proposals, bodyRef, ticket = null }: { conversation: string; proposals: Proposal[]; bodyRef?: RefObject<HTMLDivElement | null>; /** The ticket a pane is about, whose drafts it lists ahead of the rest. */ ticket?: ItemRef | null }) {
  const turns = useClaude((s) => s.byTicket[conversation]?.turns) ?? NO_TURNS;
  const workstreamId = workstreamOfConversation(conversation);
  const workstream = useWorkstreams((s) => (workstreamId ? (s.list.find((v) => v.workstream.id === workstreamId)?.workstream ?? null) : null));
  const firstQueued = turns.find((t) => t.status === "queued")?.requestId;
  const ownRef = useRef<HTMLDivElement>(null);
  const ref = bodyRef ?? ownRef;
  const intro = useGeneralIntro();

  useEffect(() => {
    ref.current?.scrollTo({ top: ref.current.scrollHeight });
  }, [turns, proposals]);

  return (
    <div ref={ref} data-pip-conversation-body onKeyDown={(ev) => stepDraftCards(ev, ev.currentTarget)} className="grid min-h-0 flex-1 content-start gap-4 overflow-auto px-3 pt-3 pb-4">
      <PipRunStrip workstream={workstreamId} />
      <EarlierDrafts key={ticket ? `${ticket.connectionId}:${ticket.key}` : ""} proposals={proposals} turns={turns} ticket={ticket} />
      {turns.length === 0 &&
        (workstreamId ? (
          <p data-empty-workstream className="m-0 text-ws-ink2">
            {workstreamIntro(workstream)}
          </p>
        ) : (
          <p className="m-0 text-ws-ink2">{intro}</p>
        ))}
      {turns.map((t) => (
        <TurnView key={t.requestId} turn={t} proposals={proposals} afterQueued={t.status === "queued" && t.requestId !== firstQueued} />
      ))}
    </div>
  );
}

/**
 * What the agents are doing, under the composer: updated as runs move, and never a turn in the conversation. It is not a live
 * region: it changes with every run that moves, which the toasts and Needs you already say once, and a screen reader reads it where it is.
 */
export function ComposerFooter({ text }: { text: string }) {
  return (
    <p data-composer-footer className="m-0 -mt-1 px-3 pb-2 text-xs text-ws-ink3">
      {text}
    </p>
  );
}

/** The input's hint: what the next question will be about. */
export function placeholderFor(s: { images: boolean; quote: boolean; itemKey: string | null; route: Route; runOpen: boolean; workstream?: boolean }): string {
  if (s.images) return "Say what to look at, or just ask…";
  if (s.quote) return "Ask about the selected text…";
  if (s.itemKey) return `Ask about ${shownKeyOf(s.itemKey)}…`;
  if (s.runOpen) return "Ask about this run…";
  if (s.route === "agents") return s.workstream ? "Ask about this workstream…" : "Ask about your workstreams and agents…";
  return "Ask about what you're looking at…";
}

interface ComposerProps {
  conversation: string;
  /** Images waiting to go with the next question; the pane owns them so a drop anywhere on it lands here. */
  attached: ReturnType<typeof useAttachments>;
  /** What the working line names while Pip answers. */
  looking: string;
  /** What the placeholder suggests asking about. */
  scene: Omit<Parameters<typeof placeholderFor>[0], "images" | "quote">;
  /** A muted line under the input, such as "4 agents working · 2 need you". */
  footer?: string | null;
}

/** Text typed but not sent, per conversation, so moving to another workstream neither carries it along nor loses it. */
const unsentInput = new Map<string, string>();

/** Remember what is typed in `conversation`; an empty input leaves nothing behind. */
export function keepUnsentInput(conversation: string, text: string): void {
  if (text) unsentInput.set(conversation, text);
  else unsentInput.delete(conversation);
}

/** What was left unsent in `conversation`, empty if nothing. */
export function unsentInputOf(conversation: string): string {
  return unsentInput.get(conversation) ?? "";
}

/**
 * Whether a key in the composer sends the question: Enter alone or with Cmd or Ctrl. Shift+Enter and Option+Enter make a new
 * line, and an Enter that ends an input method's composition (keyCode 229 in Safari's WebView) only commits the characters.
 */
export function sendsOnEnter(ev: { key: string; shiftKey: boolean; altKey: boolean; keyCode?: number; nativeEvent?: { isComposing?: boolean } }): boolean {
  return ev.key === "Enter" && !ev.shiftKey && !ev.altKey && !ev.nativeEvent?.isComposing && ev.keyCode !== 229;
}

/**
 * Where the composer's next message goes: the workstream's conversation or General, the question Pip asked there that is
 * still open, and that question's `seq` when the person chose to answer it. Only then does the message answer it; reaching
 * the workstream by selecting its row never does.
 */
export function addressOf(view: WorkstreamView | null, answering: PipAnswering | null): { to: string; question: PipQuestion | null; answers: number | null } {
  const question = view?.pipAsk ?? null;
  const chosen = !!question && !!view && !!answering && answering.workstream === view.workstream.id && answering.seq === question.seq;
  return { to: view ? `Workstream: ${view.workstream.title}` : "General", question, answers: chosen ? question.seq : null };
}

/** The line over the input that says where the message goes and whether it answers Pip, with the way to change that. */
function ComposerAddress({ view, to, question, answers, onAnswer }: ReturnType<typeof addressOf> & { view: WorkstreamView | null; onAnswer(): void }) {
  const said = question ? `“${question.question.length > 140 ? `${question.question.slice(0, 139)}…` : question.question}”` : null;
  if (answers !== null && said)
    return (
      <div data-composer-to="answer" className="mx-3 mb-2 grid gap-0.5 rounded-md border border-ws-pip bg-ws-pip-soft px-2.5 py-1 text-sm text-ws-ink2">
        <div className="flex items-center gap-2">
          <p className="m-0 min-w-0 flex-1 truncate font-semibold text-ws-ink">Your answer to Pip in {to}</p>
          <Button variant="quiet" size="sm" className="shrink-0" title="Send it as a new message instead. The question stays open." onClick={() => usePip.getState().dropAnswer()}>
            Not an answer
          </Button>
        </div>
        <p data-composer-question className="m-0 line-clamp-2 [overflow-wrap:anywhere]">{said}</p>
      </div>
    );
  return (
    <div data-composer-to="new" className="mx-3 mb-1 grid gap-0.5 text-xs text-ws-ink2">
      <p className="m-0 min-w-0 truncate">New message to {to}</p>
      {view && said && (
        <div className="flex items-center gap-2">
          <p data-composer-question className="m-0 min-w-0 flex-1 truncate">Pip's question stays open: {said}</p>
          <Button size="sm" className="shrink-0" onClick={onAnswer}>
            Answer it
          </Button>
        </div>
      )}
    </div>
  );
}

/** Where a question is written: the quoted text, attached images and the input with Ask or Stop. */
export function Composer({ conversation, attached, looking, scene, footer = null }: ComposerProps) {
  const sessionId = useClaude((s) => s.byTicket[conversation]?.sessionId ?? null);
  const running = useAnswering(conversation);
  const quote = usePip((s) => s.quote);
  const prefill = usePip((s) => s.prefill);
  const [input, setInput] = useState(() => unsentInputOf(conversation));
  const field = useRef<HTMLTextAreaElement>(null);
  const wsId = workstreamOfConversation(conversation);
  const view = useWorkstreams((s) => (wsId ? (s.list.find((v) => v.workstream.id === wsId) ?? null) : null));
  const answering = usePip((s) => s.answering);
  const address = addressOf(view, answering);
  // A choice to answer belongs to the workstream it was made in: coming back to it later, by selecting its row, is a new message.
  useEffect(() => {
    const chosen = usePip.getState().answering;
    if (chosen && chosen.workstream !== wsId) usePip.getState().dropAnswer();
  }, [wsId]);
  useAutoHeight(field, input);
  // Where the caret goes once a line break typed by hand is drawn. Set as the render commits, before the next key is
  // handled: set any later, keys typed after the break would land at the end and the caret would jump back before them.
  const caretAfterBreak = useRef<number | null>(null);
  useLayoutEffect(() => {
    if (caretAfterBreak.current === null) return;
    field.current?.setSelectionRange(caretAfterBreak.current, caretAfterBreak.current);
    caretAfterBreak.current = null;
  }, [input]);
  // What the input holds as last drawn on screen: set after the render commits, so a render React throws away saves nothing.
  const inputNow = useRef(input);
  useEffect(() => {
    inputNow.current = input;
  }, [input]);
  const inputOf = useRef(conversation);
  // The input is about the conversation it was typed in: keep it there and show what the new one left unsent.
  useEffect(() => {
    if (inputOf.current === conversation) return;
    keepUnsentInput(inputOf.current, inputNow.current);
    inputOf.current = conversation;
    setInput(unsentInputOf(conversation));
  }, [conversation]);
  useEffect(() => () => keepUnsentInput(inputOf.current, inputNow.current), []);
  useEffect(() => {
    document.getElementById(PIP_INPUT_ID)?.focus();
  }, []);

  useEffect(() => {
    if (!prefill) return;
    setInput((now) => (prefill.append ? now + prefill.text : prefill.text));
    usePip.getState().clearPrefill();
    document.getElementById(PIP_INPUT_ID)?.focus();
  }, [prefill]);

  // While Pip answers, a new question waits its turn behind the answer instead of being refused.
  const ask = (prompt: string, answers: number | null = null) => {
    const count = attached.images.length;
    const text = prompt.trim() || (count ? defaultQuestion(count) : "");
    if (!text) return;
    setInput("");
    const images = attached.take();
    const pip = usePip.getState();
    const about = pip.quote ?? undefined;
    pip.clearQuote();
    if (answers !== null) pip.dropAnswer();
    void useClaude.getState().ask(conversation, text, sessionId, contextFor(conversation, pip.pinned ?? currentContext()), { looking: pip.pinned ? "your question" : looking, quote: about, images, ...(answers !== null ? { answers } : {}) });
  };

  const submit = (ev: FormEvent) => {
    ev.preventDefault();
    ask(input, address.answers);
  };

  // A question asked from outside the composer lands here, as if typed and sent.
  const asking = usePip((s) => s.asking);
  useEffect(() => {
    if (!asking || asking.conversation !== conversation) return;
    usePip.getState().clearAsking();
    ask(asking.text);
  }, [asking]);

  return (
    <>
      {quote && (
        <div className="mx-3 mb-2 flex items-start gap-2 rounded-md border border-ws-pip bg-ws-pip-soft px-2.5 py-1 text-sm text-ws-ink2">
          <span className="line-clamp-2 min-w-0 flex-1 [overflow-wrap:anywhere]">“{quote}”</span>
          <Button variant="quiet" size="sm" iconOnly className="shrink-0" aria-label="Forget the selected text" onClick={() => usePip.getState().clearQuote()}>
            ×
          </Button>
        </div>
      )}
      <AttachedThumbs images={attached.images} onRemove={attached.remove} />
      <ComposerAddress
        {...address}
        view={view}
        onAnswer={() => {
          if (view && address.question) usePip.getState().answer(view.workstream.id, address.question.seq);
          field.current?.focus();
        }}
      />
      <form onSubmit={submit} className="flex items-end gap-2 p-3">
        <AttachButton disabled={attached.images.length >= MAX_IMAGES} onFiles={(files) => void attached.add(files)} />
        {/* fitHeight measures with flex growth off, so the text box takes its width from this wrapper, not from the row. */}
        <div className="min-w-0 flex-1">
          <textarea
            ref={field}
            id={PIP_INPUT_ID}
            rows={1}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (sendsOnEnter(e)) {
                e.preventDefault();
                ask(input, address.answers);
                return;
              }
              // Chromium inserts nothing on Option+Enter, so the break goes in by hand, where the caret is.
              if (e.key === "Enter" && e.altKey && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                const el = e.currentTarget;
                const at = el.selectionStart;
                const next = `${input.slice(0, at)}\n${input.slice(el.selectionEnd)}`;
                caretAfterBreak.current = at + 1;
                setInput(next);
                return;
              }
              upToNewestDraft(e, input, e.currentTarget.closest(PIP_ROOT) ?? document) || upToTimeline(e, input, e.currentTarget.closest(PIP_ROOT) ?? document);
            }}
            onPaste={(e) => {
              const files = filesIn(e.clipboardData).filter((f) => f.type === "" || f.type.startsWith("image/"));
              if (!files.length) return;
              e.preventDefault();
              void attached.add(files);
            }}
            aria-label="Ask Pip"
            placeholder={placeholderFor({ ...scene, images: attached.images.length > 0, quote: !!quote })}
            autoComplete="off"
            className="block max-h-40 w-full resize-none overflow-y-auto rounded-2xl bg-ws-side px-3 py-1.5 leading-normal shadow-[var(--well-shade),inset_0_0_0_1px_var(--color-ws-sep)] focus:shadow-[var(--well-shade),inset_0_0_0_1px_var(--color-ws-pip)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ws-pip"
          />
        </div>
        {running && (
          <Button onClick={() => useClaude.getState().cancel(conversation)}>
            Stop
          </Button>
        )}
        <Button variant="pipSolid" type="submit" disabled={!input.trim() && !attached.images.length}>
          {address.answers !== null ? "Answer" : "Ask"}
        </Button>
      </form>
      {footer && <ComposerFooter text={footer} />}
    </>
  );
}
