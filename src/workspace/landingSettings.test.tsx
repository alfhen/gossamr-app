import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { MockBackend } from "../backend/mock";
import { reviewBotProblem } from "../lib/landing";
import type { RepoLanding } from "../types";
import { LandingForm } from "./LandingSettings";

const SAVED: RepoLanding = { repo: "acme/webshop", mode: "person", reviewBot: null, personLandedAt: null };
const form = (saved: RepoLanding) => renderToStaticMarkup(<LandingForm repo="acme/webshop" owner="ada" saved={saved} busy={false} problem={null} onSave={vi.fn()} onClose={vi.fn()} />);

describe("a repo's landing settings", () => {
  it("start on I merge and say every wave waits for you until you have merged one", () => {
    const html = form(SAVED);
    expect(html).toMatch(/checked=""[^>]*\/><span>I merge</);
    expect(html).toContain("Until you have merged a wave here yourself, every wave waits for you.");
    expect(html).toContain("Branch protection that applies to admins");
  });

  it("refuse your own account as the review bot, since agents act as you", () => {
    expect(reviewBotProblem("Ada", "ada")).toContain("your own account");
    expect(reviewBotProblem("coderabbitai[bot]", "ada")).toBeNull();
    expect(reviewBotProblem("not a login", "ada")).toContain("isn't a GitHub login");
    expect(form({ ...SAVED, reviewBot: "ada" })).toContain("your own account");
  });

  it("are kept per repo by the mock, which refuses merging by itself with no review bot", async () => {
    const b = new MockBackend();
    await expect(b.setLandingSettings("github:ada", "acme/webshop", "allFive", null)).rejects.toThrow("Name the review bot first");
    await expect(b.setLandingSettings("github:ada", "acme/webshop", "person", "ADA")).rejects.toThrow("your own account");
    await b.setLandingSettings("github:ada", "Acme/Webshop", "allFive", "coderabbitai[bot]");
    expect(await b.landingSettings("github:ada")).toEqual([{ repo: "acme/webshop", mode: "allFive", reviewBot: "coderabbitai[bot]", personLandedAt: null }]);
    expect(await b.landingSettings("github:bob")).toEqual([]);
  });
});
