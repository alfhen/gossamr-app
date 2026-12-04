import type { PermissionKind } from "../types";
import { inputFields, type Seg } from "./permissionInput";

/** Text as React text, never HTML or Markdown; a character a terminal would hide is a marked placeholder. */
function Segs({ segs }: { segs: Seg[] }) {
  return (
    <>
      {segs.map((seg, i) =>
        "hidden" in seg ? (
          <span key={i} data-hidden-char role="img" aria-label={seg.label} className="rounded border border-ws-warn px-0.5 text-ws-warn">
            {seg.hidden}
          </span>
        ) : (
          <span key={i}>{seg.text}</span>
        ),
      )}
    </>
  );
}

/** Lines as lines, each with its own mark in front when it is removed (−) or added (+). `said`: a line whose own text carries its mark, which a screen reader is told. */
function Lines({ lines, mark, said, tone = "" }: { lines: Seg[][]; mark?: "−" | "+"; said?: "−" | "+" | null; tone?: string }) {
  return (
    <>
      {lines.map((line, i) => (
        // Each line keeps to its own box, with room for one mark above and below: what stacks higher can't draw over the lines around it.
        <div key={i} data-line={mark ?? said ?? ""} className={`min-h-[1lh] overflow-hidden leading-[1.9] ${tone}`}>
          {mark && (
            <span aria-hidden className="select-none pr-1">
              {mark}
            </span>
          )}
          {(mark ?? said) && <span className="sr-only">{(mark ?? said) === "−" ? "Removed: " : "Added: "}</span>}
          <Segs segs={line} />
        </div>
      ))}
    </>
  );
}

/**
 * The whole input a request would pass the agent, every field by its name, so nothing an Allow gives is out of sight: no
 * hover, no click, no cut, no scrolling in its own box.
 */
export function RequestInput({ kind, input }: { kind: PermissionKind; input: unknown }) {
  const fields = inputFields(kind, input);
  // A request with no fields at all says so, in a box that can be read and counted as seen like any other.
  if (!fields.length)
    return input != null && typeof input === "object" ? (
      <p data-request-input className="m-0 rounded-md border border-ws-sep bg-ws-bar px-2.5 py-1.5 text-sm text-ws-ink2">
        This request has no input.
      </p>
    ) : null;
  return (
    // No height cap: a box that scrolled could keep the end of a command out of sight while Allow is in reach.
    <dl data-request-input className="selectable m-0 grid gap-2 rounded-md border border-ws-sep bg-ws-bar px-2.5 py-1.5">
      {fields.map((field, i) => (
        <div key={i} data-input-field className="grid gap-0.5">
          <dt className="font-mono text-xs whitespace-pre-wrap text-ws-ink3">
            <Segs segs={field.name} />
            {"valueType" in field && field.valueType && <span className="font-sans"> ({field.valueType})</span>}
          </dt>
          <dd className="m-0 font-mono text-sm break-words whitespace-pre-wrap text-ws-ink [tab-size:4]">
            {field.type === "text" ? (
              <Lines lines={field.lines} />
            ) : field.type === "diff" ? (
              field.lines.map((line, j) => <Lines key={j} lines={[line.segs]} said={line.mark} tone={line.mark === "+" ? "text-ws-done" : line.mark === "−" ? "text-ws-blocked" : ""} />)
            ) : (
              <>
                <Lines lines={field.removed} mark="−" tone="text-ws-blocked" />
                <Lines lines={field.added} mark="+" tone="text-ws-done" />
              </>
            )}
          </dd>
        </div>
      ))}
    </dl>
  );
}
