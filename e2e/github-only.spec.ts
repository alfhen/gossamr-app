import { expect, test, type Page } from "@playwright/test";
import { askPip, openPip, pipPane, showWorkspace } from "./support/app";

const rail = (page: Page) => page.locator("aside", { has: page.getByRole("navigation", { name: "Workspace" }) });
const rowOf = (page: Page, name: string) => page.getByRole("listitem", { name: `${name} connection` });

async function watchSuggested(page: Page) {
  await page.getByRole("button", { name: "Select suggested" }).click();
  await page.getByRole("button", { name: "Start watching" }).click();
  await expect(page.getByRole("button", { name: "Start watching" })).toHaveCount(0);
}

test("with gh signed in and no Jira, the first run goes on with GitHub alone, and a GitHub Project added in Settings fills the tickets", async ({ page }) => {
  await page.goto("/?firstRun=ready&runs=empty");
  await expect(page.getByRole("listitem", { name: "Jira" })).toContainText("Optional. A GitHub Project can be your tracker instead");
  await page.getByRole("button", { name: "Continue with GitHub" }).click();
  await watchSuggested(page);
  await expect(page).toHaveTitle("Work — Gossamr");

  await rail(page).getByRole("button", { name: "Settings" }).click();
  await expect(rowOf(page, "GitHub")).toBeVisible();
  await expect(rowOf(page, "Sample data")).toHaveCount(0);
  await page.getByRole("button", { name: "+ Add" }).click();
  await page.getByRole("menuitem", { name: /^GitHub Project/ }).click();
  const form = page.getByRole("form", { name: "Add a GitHub Project" });
  await expect(form.getByRole("combobox", { name: "GitHub login" })).toHaveValue("ada");
  await form.getByRole("textbox", { name: "Project" }).fill("acme/7");
  await form.getByRole("button", { name: "Add project" }).click();
  await expect(form).toHaveCount(0);

  await rail(page).getByRole("button", { name: "Roadmap" }).click();
  await page.getByRole("button", { name: "Board", exact: true }).click();
  const board = page.locator('section[aria-label="Roadmap board"]');
  await expect(board.getByLabel("Todo, 1")).toBeVisible();
  await expect(board).toContainText("acme/shop#12");
});

test("GitHub alone with no tracker yet says how to add one instead of waiting for tickets", async ({ page }) => {
  await page.goto("/?mockJira=none&runs=empty");
  await watchSuggested(page);
  await showWorkspace(page);
  const empty = page.getByRole("status").filter({ hasText: "No tickets yet" });
  await expect(empty).toContainText("No tickets yet. Add a GitHub Project or a Jira account in Settings to see them here.");
  await expect(page.getByText("Fetching your tickets…")).toHaveCount(0);
  await empty.getByRole("button", { name: "Open Settings" }).click();
  await expect(page).toHaveTitle("Settings — Gossamr");
});

test("GitHub alone with no tracker yet, Pip answers and starts an agent in a workstream with no ticket", async ({ page }) => {
  await page.goto("/?mockJira=none&runs=empty");
  await watchSuggested(page);
  await expect(page).toHaveTitle("Work — Gossamr");
  await openPip(page);
  await expect(pipPane(page)).toContainText("Ask me about your workstreams and repositories, or tell me what to show or draft.");
  await expect(pipPane(page)).not.toContainText("Ask me about a ticket");
  await askPip(page, "Start an agent on acme/webshop to tidy the README");
  await expect(page.locator("main")).toContainText("On acme/webshop to tidy the README");
  await expect(page.locator("main")).toContainText("Investigator");
  await expect(pipPane(page)).not.toContainText("Add a GitHub Project or a Jira account");

  // A tracker added later leaves that workstream in Work, once.
  await page.keyboard.press("ControlOrMeta+j");
  await rail(page).getByRole("button", { name: "Settings" }).click();
  await page.getByRole("button", { name: "+ Add" }).click();
  await page.getByRole("menuitem", { name: /^GitHub Project/ }).click();
  const form = page.getByRole("form", { name: "Add a GitHub Project" });
  await form.getByRole("textbox", { name: "Project" }).fill("acme/7");
  await form.getByRole("button", { name: "Add project" }).click();
  await expect(form).toHaveCount(0);
  await rail(page).getByRole("button", { name: "Work" }).click();
  // A second workstream has the list read again.
  await openPip(page);
  await askPip(page, "Start an agent on acme/webshop to fix the footer");
  await expect(page.getByRole("button", { name: "Open workstream On acme/webshop to fix the footer" })).toHaveCount(1);
  await expect(page.getByRole("button", { name: "Open workstream On acme/webshop to tidy the README" })).toHaveCount(1);
});
