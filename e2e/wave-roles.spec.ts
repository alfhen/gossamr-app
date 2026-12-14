import { expect, test, type Page } from "@playwright/test";
import { openApp } from "./support/app";

const QUERY = "runs=empty&mockRepos=6";

async function openSettings(page: Page) {
  await page.locator("aside", { has: page.getByRole("navigation", { name: "Workspace" }) }).getByRole("button", { name: "Settings" }).click();
  await expect(page.getByRole("heading", { name: "Settings", level: 1 })).toBeVisible();
}

const section = (page: Page) => page.locator("#settings-wave-roles");
const row = (page: Page, role: string) => section(page).locator(`[data-wave-role="${role}"]`);
const picker = (page: Page, role: string) => page.getByRole("button", { name: new RegExp(`^${role} runs on `) });

test("every wave role starts on the wave's own login, takes a login, model and effort of its own, and goes back", async ({ page }) => {
  await openApp(page, QUERY);
  await openSettings(page);
  await expect(section(page)).toContainText("A role whose login is off runs on the wave's own; one that can't run where you put it stops the wave's start, and the wave says which.");
  await expect(section(page).locator("[data-wave-role]")).toHaveCount(21);
  await expect(picker(page, "implementer")).toHaveAccessibleName("implementer runs on The wave's own login");
  await expect(row(page, "reviewer").getByRole("combobox")).toHaveCount(0);

  await picker(page, "reviewer").click();
  await page.getByRole("menu", { name: "reviewer runs on" }).getByRole("menuitemradio", { name: "Haiku" }).click();
  await expect(picker(page, "reviewer")).toHaveAccessibleName("reviewer runs on Claude · Haiku");
  await page.getByLabel("reviewer effort", { exact: true }).selectOption("high");
  await expect(picker(page, "implementer")).toHaveAccessibleName("implementer runs on The wave's own login");

  await page.locator("aside", { has: page.getByRole("navigation", { name: "Workspace" }) }).getByRole("button", { name: /^Inbox/ }).click();
  await openSettings(page);
  await expect(picker(page, "reviewer")).toHaveAccessibleName("reviewer runs on Claude · Haiku");
  await expect(page.getByLabel("reviewer effort", { exact: true })).toHaveValue("high");

  await row(page, "reviewer").getByRole("button", { name: "Put reviewer back on the wave's own login" }).click();
  await expect(picker(page, "reviewer")).toHaveAccessibleName("reviewer runs on The wave's own login");
  await expect(row(page, "reviewer").getByRole("combobox")).toHaveCount(0);
});

test("a wave role on a login you turn off says it waits for it, and keeps its choice", async ({ page }) => {
  await openApp(page, QUERY);
  await openSettings(page);
  await picker(page, "tester").click();
  await page.getByRole("menu", { name: "tester runs on" }).getByRole("menuitemradio", { name: "Sonnet" }).click();
  await expect(row(page, "tester").getByRole("status")).toHaveCount(0);

  const claude = page.getByRole("listitem", { name: "Claude connection" }).getByRole("switch", { name: "Claude" });
  await claude.click();
  await expect(row(page, "tester").getByRole("status")).toHaveText("Waits for Claude, which is off.");
  await expect(picker(page, "tester")).toHaveAccessibleName("tester runs on Claude · Sonnet");
  await expect(row(page, "qa").getByRole("status")).toHaveCount(0);

  await claude.click();
  await expect(row(page, "tester").getByRole("status")).toHaveCount(0);
});
