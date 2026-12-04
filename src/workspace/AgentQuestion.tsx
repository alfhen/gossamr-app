import { useId, useLayoutEffect, useRef, useState } from "react";
import { ownKey } from "./agentKeys";

const overflows = (el: { scrollHeight: number; clientHeight: number }) => el.scrollHeight > el.clientHeight;

const CLAMP = { 3: "line-clamp-3", 8: "line-clamp-8" } as const;

/**
 * An agent's question, whole: folded to `lines` lines where space is short, with Show all to read the rest in place. The
 * button shows only when the fold hides something, so nothing is ever cut without a way to it.
 */
export function AgentQuestion({ text, lines, className = "" }: { text: string; lines: keyof typeof CLAMP; className?: string }) {
  const [open, setOpen] = useState(false);
  const [cut, setCut] = useState(false);
  const box = useRef<HTMLQuoteElement>(null);
  const id = useId();
  useLayoutEffect(() => {
    const el = box.current;
    if (!el || open) return;
    const measure = () => setCut(overflows(el));
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const watch = new ResizeObserver(measure);
    watch.observe(el);
    return () => watch.disconnect();
  }, [open, text]);
  return (
    <>
      <q ref={box} id={id} data-agent-question data-folded={open ? undefined : "true"} className={`whitespace-pre-wrap [overflow-wrap:anywhere] [quotes:none] ${open ? "block" : CLAMP[lines]} ${className}`}>
        {text}
      </q>
      {(open || cut) && (
        <button
          type="button"
          aria-expanded={open}
          aria-controls={id}
          aria-label={open ? "Show less of the agent's question" : "Show all of the agent's question"}
          onClick={(ev) => (ev.stopPropagation(), setOpen(!open))}
          onKeyDown={ownKey}
          className="justify-self-start rounded-md text-xs font-semibold text-ws-ink2 hover:underline focus-visible:outline-2 focus-visible:outline-ws-pip"
        >
          {open ? "Show less" : "Show all"}
        </button>
      )}
    </>
  );
}
