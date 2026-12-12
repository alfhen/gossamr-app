import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { MockBackend } from "../backend/mock";
import { reviewBotProblem } from "../lib/landing";
import type { RepoLanding } from "../types";
import { LandingForm, type SaveProblem } from "./LandingSettings";

const SAVED: RepoLanding = { repo: "acme/webshop", mode: "person", reviewBot: null, personLandedAt: null };
const form = (saved: RepoLanding | null, problem: SaveProblem | null = null) =>
  renderToStaticMarkup(<LandingForm repo="acme/webshop" saved={saved} busy={false} problem={problem} onSave={vi.fn()} onClose={vi.fn()} />);
const saveDisabled = (html: string) => /<button type="submit"[^>]*disabled=""/.test(html);

describe("a repo's landing settings", () => {
  it("start on I merge, as one choice of two, and say that Gossamr doesn't merge by itself yet", () => {
    const html = form(SAVED);
    expect(html).toContain('role="radiogroup"');
    expect(html).toMatch(/role="radio" aria-checked="true"[^>]*>I merge</);
    expect(html).toContain("Gossamr doesn&#x27;t merge by itself yet. You merge each wave&#x27;s pull requests.");
    expect(html).toContain("Once Gossamr can merge, all five must hold");
    expect(html).toContain("the merge-safety verdict is safe");
    expect(html).toContain("Until you have merged a wave here yourself, every wave will wait for you.");
    expect(html).toContain("Branch protection that applies to admins");
  });

  it("can't be edited until the saved settings have loaded, so loading them overwrites nothing you typed", () => {
    const loading = form(null);
    expect(loading.match(/<button type="button"[^>]*role="radio"[^>]*disabled=""|<button type="button"[^>]*disabled=""[^>]*role="radio"/g)?.length ?? 0).toBe(2);
    expect(loading).toMatch(/<input aria-label="Review bot"[^>]*disabled=""/);
    expect(saveDisabled(loading)).toBe(true);
    const loaded = form(SAVED);
    expect(loaded).not.toMatch(/<input aria-label="Review bot"[^>]*disabled=""/);
    expect(loaded).toMatch(/role="radio" aria-checked="true"(?![^>]*disabled)[^>]*>I merge</);
  });

  it("offer no merging by itself, and show a repo saved with it earlier as one you merge, saying so", () => {
    expect(form(SAVED)).toMatch(/role="radio" aria-checked="false"[^>]*disabled=""[^>]*>Merge when all five hold</);
    const earlier = form({ ...SAVED, mode: "allFive", reviewBot: "coderabbitai[bot]" });
    expect(earlier).toMatch(/role="radio" aria-checked="true"[^>]*>I merge</);
    expect(earlier).toMatch(/role="radio" aria-checked="false"[^>]*disabled=""[^>]*>Merge when all five hold</);
    expect(earlier).toContain("You chose “Merge when all five hold” here before. It isn&#x27;t on");
    expect(form(SAVED)).not.toContain("here before");
  });

  it("take only an app's login as the review bot, and never github-actions[bot]", () => {
    expect(reviewBotProblem("coderabbitai[bot]")).toBeNull();
    expect(reviewBotProblem("coderabbitai")).toContain("isn't an app's login");
    expect(reviewBotProblem("GitHub-Actions[bot]")).toContain("Any workflow");
    expect(reviewBotProblem("not a login")).toContain("isn't a GitHub login");
    expect(form({ ...SAVED, reviewBot: "ada" })).toContain("isn&#x27;t an app&#x27;s login");
  });

  it("show a failed save only while the form holds what was sent, and its own checks first", () => {
    const sent: SaveProblem = { text: "gh holds that account", mode: "person", bot: "helper-app[bot]" };
    const holding = form({ ...SAVED, reviewBot: "helper-app[bot]" }, sent);
    expect(holding).toContain("gh holds that account");
    expect(saveDisabled(holding)).toBe(false);
    const edited = form({ ...SAVED, reviewBot: "coderabbitai[bot]" }, sent);
    expect(edited).not.toContain("gh holds that account");
    const wrong = form({ ...SAVED, reviewBot: "ada" }, { ...sent, bot: "ada" });
    expect(wrong).toContain("isn&#x27;t an app&#x27;s login");
    expect(wrong).not.toContain("gh holds that account");
    expect(saveDisabled(wrong)).toBe(true);
  });

  it("are kept per repo by the mock, which refuses merging by itself with no review bot", async () => {
    const b = new MockBackend();
    await expect(b.setLandingSettings("github:ada", "acme/webshop", "allFive", null)).rejects.toThrow("Name the review bot first");
    await expect(b.setLandingSettings("github:ada", "acme/webshop", "person", "ADA")).rejects.toThrow("isn't an app's login");
    await expect(b.setLandingSettings("github:ada", "acme/webshop", "allFive", "github-actions[bot]")).rejects.toThrow("Any workflow");
    await b.setLandingSettings("github:ada", "Acme/Webshop", "allFive", "coderabbitai[bot]");
    expect(await b.landingSettings("github:ada")).toEqual([{ repo: "acme/webshop", mode: "allFive", reviewBot: "coderabbitai[bot]", personLandedAt: null }]);
    expect(await b.landingSettings("github:bob")).toEqual([]);
  });
});
