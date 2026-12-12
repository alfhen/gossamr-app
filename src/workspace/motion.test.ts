import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const css = readFileSync(new URL("./motion.css", import.meta.url), "utf8");

const fadesIn = (name: string) => {
  const at = css.indexOf(`@keyframes ${name} {`);
  const from = css.slice(at, css.indexOf("}", at));
  return /from\s*\{[^}]*opacity:\s*0;/.test(from);
};

describe("motion while the page is hidden", () => {
  it("drops every entrance that starts invisible, since WebKit holds a hidden page's animations at their first frame", () => {
    const entrances = [...css.matchAll(/^\.([\w-]+) \{\n\s*animation: ([\w-]+) /gm)].filter(([, , name]) => fadesIn(name)).map(([, cls]) => cls);
    expect(entrances).toEqual(["ws-peek-in", "ws-pop"]);
    const hidden = css.slice(css.indexOf(":root[data-page-hidden]"));
    const rule = hidden.slice(0, hidden.indexOf("}"));
    for (const cls of entrances) expect(rule).toContain(`.${cls}`);
    expect(rule).toContain("animation-duration: 0s;");
  });

  it("keeps the entrance's name while hidden, since changing it back replays the entrance of whatever is open", () => {
    const hidden = css.slice(css.indexOf(":root[data-page-hidden]"));
    const rule = hidden.slice(0, hidden.indexOf("}"));
    expect(rule).not.toMatch(/animation(-name)?:/);
  });
});
