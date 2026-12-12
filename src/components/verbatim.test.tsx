import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { AddModelField } from "./AddModelField";
import { SearchField } from "./SearchField";
import { PaletteView } from "../workspace/Palette";

const inputOf = (html: string) => html.match(/<input[^>]*>/)?.[0] ?? "";

const expectVerbatim = (input: string) => {
  expect(input).toMatch(/autoCorrect="off"/i);
  expect(input).toMatch(/autoCapitalize="off"/i);
  expect(input).toMatch(/spellCheck="false"/i);
};

describe("text that must arrive as typed", () => {
  it("a search field is neither corrected nor capitalised", () => {
    expectVerbatim(inputOf(renderToStaticMarkup(<SearchField value="wave-scratch" onChange={vi.fn()} aria-label="Search repositories" />)));
  });

  it("a search field still lets its caller turn spelling back on", () => {
    expect(inputOf(renderToStaticMarkup(<SearchField value="" onChange={vi.fn()} spellCheck />))).toMatch(/spellCheck="true"/i);
  });

  it("the command palette's query is neither corrected nor capitalised", () => {
    expectVerbatim(inputOf(renderToStaticMarkup(<PaletteView query="" results={[]} active={0} onQuery={vi.fn()} onActive={vi.fn()} onRun={vi.fn()} onClose={vi.fn()} />)));
  });

  it("a model id is neither corrected nor capitalised", () => {
    expectVerbatim(inputOf(renderToStaticMarkup(<AddModelField field="m" value="" busy={false} problem={null} onChange={vi.fn()} onSubmit={vi.fn()} />)));
  });
});
