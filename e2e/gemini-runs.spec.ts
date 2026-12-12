import { expect, type Page, test } from "@playwright/test";
import { agentsHome, openAgents, openApp, openRunOf, runSheet } from "./support/app";

const card = (page: Page, key: string) => agentsHome(page).locator("article[data-run-id]").filter({ hasText: key }).first();
const requestOn = (page: Page, key: string) => card(page, key).locator("[data-permission-request]").first();
const settings = (page: Page) => page.locator("aside", { has: page.getByRole("navigation", { name: "Workspace" }) }).getByRole("button", { name: "Settings" }).click();

test.beforeEach(async ({ page }) => {
  await openApp(page, "runs=gemini");
});

test("a Gemini request in Needs you says Deny ends this turn, and the run stops after a deny", async ({ page }) => {
  await openAgents(page);
  const ask = requestOn(page, "CA-407");
  await expect(ask).toContainText("git push -u origin ca-407-send-time-7d8f");
  await expect(ask.getByRole("button", { name: "Allow" })).toBeVisible();
  await ask.evaluate((el) => el.scrollIntoView({ block: "center" }));
  await ask.getByRole("button", { name: "Deny ends this turn" }).click();
  await expect(card(page, "CA-407")).toHaveAttribute("data-state", "stopped");
});

test("a Gemini run agy found signed out says so and names agy as the sign-in", async ({ page }) => {
  await openAgents(page);
  await openRunOf(page, "WEB-100");
  const sheet = runSheet(page);
  await expect(sheet).toContainText("Gemini isn't signed in.");
  await expect(sheet.locator("code").filter({ hasText: /^agy$/ })).toBeVisible();
});

test("Settings shows Gemini as Beta with agy's own words, and adds it only once, with no folder", async ({ page }) => {
  await settings(page);
  await page.getByRole("listitem", { name: "Gemini connection" }).click();
  const details = page.getByRole("region", { name: "Gemini details" });
  await expect(details).toContainText("Beta");
  await expect(details).toContainText("agy can't say who is signed in.");
  await expect(details).toContainText("Agents run on Gemini with its own agy settings.");
  await page.getByRole("button", { name: "+ Add" }).click();
  await page.getByRole("menuitem", { name: /Gemini/ }).click();
  const form = page.getByRole("form", { name: "Add Gemini" });
  await expect(form).toContainText("Gemini has one login, your usual setup, so you add it once.");
  await expect(form).toContainText("You already have Gemini.");
  await expect(form.getByRole("textbox", { name: /folder|home/i })).toHaveCount(0);
  await form.getByRole("textbox", { name: "Name" }).fill("Gemini again");
  await expect(form.getByRole("button", { name: "Add Gemini" })).toBeDisabled();
});
