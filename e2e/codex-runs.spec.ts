import { expect, type Page, test } from "@playwright/test";
import { agentsHome, openAgents, openApp, openRunOf, runSheet } from "./support/app";

const card = (page: Page, key: string) => agentsHome(page).locator("article[data-run-id]").filter({ hasText: key }).first();
const requestOn = (page: Page, key: string) => card(page, key).locator("[data-permission-request]").first();

test.beforeEach(async ({ page }) => {
  await openApp(page, "runs=codex");
  await openAgents(page);
});

test("a Codex file change shows each path and its diff, with Allow and Deny", async ({ page }) => {
  const ask = requestOn(page, "CA-407");
  await expect(ask).toContainText("wants to change a file");
  await expect(ask).toContainText("src/cart/shipping.ts");
  await expect(ask).toContainText("-export const SHIPPING = 495;");
  await expect(ask).toContainText("+export const SHIPPING = 0;");
  await expect(ask).toContainText("src/cart/free.ts");
  await expect(ask.getByRole("button", { name: "Allow" })).toBeVisible();
  await expect(ask.getByRole("button", { name: "Deny" })).toBeVisible();
});

test("a Codex change that asks for a folder offers only Deny and says why, in the harness's words", async ({ page }) => {
  const ask = requestOn(page, "WEB-100");
  await expect(ask).toContainText("for the rest of the session. Codex offers no narrower Allow");
  await expect(ask.getByRole("button", { name: "Allow" })).toHaveCount(0);
  await ask.evaluate((el) => el.scrollIntoView({ block: "center" }));
  await ask.getByRole("button", { name: "Deny" }).click();
  await expect(card(page, "WEB-100").locator("[data-permission-request]")).toHaveCount(0);
});

test("a Codex change whose changes the harness never saw offers only Deny", async ({ page }) => {
  const ask = requestOn(page, "SUP-13");
  await expect(ask).toContainText("names changes the agent never showed");
  await expect(ask.getByRole("button", { name: "Allow" })).toHaveCount(0);
});

test("a Codex request for more permissions says it is for this turn", async ({ page }) => {
  await expect(requestOn(page, "DEVOPS-472")).toContainText("Allowing this gives the agent more access than it started with, for the rest of this turn.");
});

test("a run whose Codex version isn't supported names it, and Take over hands it to Terminal, which Resume here asks about first", async ({ page }) => {
  await openRunOf(page, "DEVOPS-473");
  const sheet = runSheet(page);
  await expect(sheet).toContainText("This Codex version isn't supported, so the agent stopped.");
  await expect(sheet).toContainText("Gossamr last saw Codex 0.180.0 installed.");
  await sheet.getByRole("button", { name: "Take over in Terminal" }).first().click();
  const box = sheet.getByRole("group", { name: "Handed over to Terminal" });
  await expect(box.locator("code")).toContainText("'resume'");
  await box.getByRole("button", { name: "Resume here" }).click();
  const ask = sheet.getByRole("group", { name: "Resume here" });
  await expect(ask).toContainText("Did you quit it in Terminal?");
  await ask.getByRole("button", { name: "Not yet" }).click();
  // Not taken back: it stays handed over until you say you took it back.
  await expect(ask).toHaveCount(0);
  await expect(box).toBeVisible();
});

test("Settings warns of a Codex version Gossamr was not tested on", async ({ page }) => {
  await page.locator("aside", { has: page.getByRole("navigation", { name: "Workspace" }) }).getByRole("button", { name: "Settings" }).click();
  await page.getByRole("listitem", { name: "Codex connection" }).click();
  await expect(page.getByRole("region", { name: "Codex details" })).toContainText("Codex 0.180.0 has not been tested with Gossamr.");
});
