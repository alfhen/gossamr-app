import { expect, test, type Page } from "@playwright/test";
import { openApp, peekSheet } from "./support/app";

const rail = (page: Page) => page.locator("aside", { has: page.getByRole("navigation", { name: "Workspace" }) });

async function addProject(page: Page, project: string) {
  await rail(page).getByRole("button", { name: "Settings" }).click();
  await page.getByRole("button", { name: "+ Add" }).click();
  await page.getByRole("menuitem", { name: /^GitHub Project/ }).click();
  const form = page.getByRole("form", { name: "Add a GitHub Project" });
  await expect(form.getByRole("combobox", { name: "GitHub login" })).toHaveValue("ada");
  await form.getByRole("textbox", { name: "Project" }).fill(project);
  await form.getByRole("button", { name: "Add project" }).click();
  await expect(form).toHaveCount(0);
}

test("a GitHub Project added in Settings lists under Tickets with its columns, and its items show on the board in them", async ({ page }) => {
  await openApp(page, "runs=empty");
  await addProject(page, "https://github.com/orgs/acme/projects/7/views/1");
  const detail = page.getByRole("region", { name: "Roadmap details" });
  await expect(detail).toContainText("acme/7");
  await expect(detail).toContainText("From Status, plus No Status");
  await expect(detail).toContainText("Drafts post as ada via GitHub. Gossamr changes the project only when you approve one.");
  await expect(page.getByRole("listitem", { name: "Roadmap connection" })).toContainText("Last synced just now");
  await expect(page.getByRole("listitem", { name: "Roadmap connection" })).not.toContainText("Not checked yet");

  await rail(page).getByRole("button", { name: "Roadmap" }).click();
  await page.getByRole("button", { name: "Board", exact: true }).click();
  const board = page.locator('section[aria-label="Roadmap board"]');
  await expect(board).toBeVisible();
  for (const [column, count] of [["No Status", 1], ["Todo", 1], ["In Progress", 1], ["Done", 2]] as const) await expect(board.getByLabel(`${column}, ${count}`)).toBeVisible();
  await expect(board).toContainText("acme/shop#12");
  await expect(board).toContainText("Draft issue");
  await expect(board).toContainText("You can't see this item");

  await board.getByText("Import fails on large files").click();
  const peek = peekSheet(page);
  await expect(peek.getByRole("group", { name: "On GitHub" })).toContainText("Open on GitHub");
  await expect(peek.getByRole("group", { name: "On GitHub" })).toContainText("Size: Small");
});

test("the palette opens the Add a GitHub Project form in Settings, and a project added there lists under Tickets", async ({ page }) => {
  await openApp(page, "runs=empty");
  await page.keyboard.press("ControlOrMeta+k");
  const palette = page.getByRole("dialog", { name: "Command palette" });
  await palette.getByRole("combobox").fill("github project");
  await palette.getByRole("option", { name: /Add a GitHub Project/ }).click();
  await expect(palette).toHaveCount(0);
  const form = page.getByRole("form", { name: "Add a GitHub Project" });
  await expect(form.getByRole("combobox", { name: "GitHub login" })).toHaveValue("ada");
  await expect(form.getByRole("textbox", { name: "Project" })).toBeFocused();
  await expect(form).toBeInViewport();
  await form.getByRole("textbox", { name: "Project" }).fill("acme/7");
  await form.getByRole("button", { name: "Add project" }).click();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Roadmap details" })).toContainText("acme/7");
});

test("a project item shows the end of its node id, and the card, the List row and the peek name the whole id on hover", async ({ page }) => {
  // The mock's ids start the same, as GitHub's do within a project.
  const id = "PVTI_lADOBx9kQs4AxYz7zgRm1Ok8";
  await openApp(page, "runs=empty");
  await addProject(page, "acme/7");
  await rail(page).getByRole("button", { name: "Roadmap" }).click();
  await page.getByRole("button", { name: "Board", exact: true }).click();
  const board = page.locator('section[aria-label="Roadmap board"]');
  await expect(board.getByTitle(id, { exact: true })).toHaveText("…Rm1Ok8");

  await board.getByText("Import fails on large files").click();
  await expect(peekSheet(page).getByTitle(`${id}. Click to copy. j and k browse, esc closes`, { exact: true })).toHaveText("…Rm1Ok8");
  await page.keyboard.press("Escape");
  await expect(peekSheet(page)).toHaveCount(0);

  await page.getByRole("button", { name: "List", exact: true }).click();
  await expect(page.getByTitle(id, { exact: true })).toHaveText("…Rm1Ok8");
});

test("the same project twice is refused in the form, and Columns saves the field you pick", async ({ page }) => {
  await openApp(page, "runs=empty");
  await addProject(page, "acme/7");
  await page.getByRole("button", { name: "+ Add" }).click();
  await page.getByRole("menuitem", { name: /^GitHub Project/ }).click();
  const form = page.getByRole("form", { name: "Add a GitHub Project" });
  await expect(form.getByRole("combobox", { name: "GitHub login" })).toHaveValue("ada");
  await form.getByRole("textbox", { name: "Project" }).fill("acme/7");
  await form.getByRole("button", { name: "Add project" }).click();
  await expect(form.getByRole("alert")).toHaveText("You already have acme/7 as ada.");
  await form.getByRole("button", { name: "Cancel" }).click();

  const detail = page.getByRole("region", { name: "Roadmap details" });
  await detail.getByRole("textbox", { name: "Field for the columns" }).fill("Priority");
  await detail.getByRole("button", { name: "Save" }).click();
  await expect(detail).toContainText("From Priority, plus No Status");
});

test("a long owner/repo#n gives way on a card and in a List row on a narrow window, and names itself on hover", async ({ page }) => {
  await openApp(page, "runs=empty");
  await addProject(page, "acme/7");
  await rail(page).getByRole("button", { name: "Roadmap" }).click();
  await page.getByRole("button", { name: "Board", exact: true }).click();
  await page.setViewportSize({ width: 900, height: 700 });
  const card = page.locator('section[aria-label="Roadmap board"] article').filter({ hasText: "Stream the import" });
  const actions = await card.getByRole("button", { name: /^Actions for / }).boundingBox();
  const box = await card.boundingBox();
  expect(actions!.x + actions!.width, "the actions button stays in the card").toBeLessThanOrEqual(box!.x + box!.width);
  await expect(card.getByTitle("acme/storefront-platform#1342", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "List", exact: true }).click();
  await page.setViewportSize({ width: 560, height: 700 });
  const row = page.getByRole("option").filter({ hasText: "Import fails on large files" });
  const key = row.getByTitle("PVTI_lADOBx9kQs4AxYz7zgRm1Ok8", { exact: true });
  expect(await key.evaluate((e) => e.scrollWidth <= e.clientWidth), "the key shows whole").toBe(true);
  const tag = await row.getByTitle("acme/shop#12", { exact: true }).boundingBox();
  const title = await row.locator("[data-row-title]").boundingBox();
  expect(tag!.x + tag!.width).toBeLessThanOrEqual(title!.x);
  const long = page.getByRole("option").filter({ hasText: "Stream the import" });
  const longTag = await long.getByTitle("acme/storefront-platform#1342", { exact: true }).boundingBox();
  const cell = await long.locator("[data-row-title]").locator("..").boundingBox();
  expect(longTag!.width, "the title keeps most of the column").toBeLessThanOrEqual(cell!.width * 0.4 + 1);
});

test("the peek head's id of a project item is reached by keyboard, named whole, and copies the whole id", async ({ page, context }) => {
  const id = "PVTI_lADOBx9kQs4AxYz7zgRm1Ok8";
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await openApp(page, "runs=empty");
  await addProject(page, "acme/7");
  await rail(page).getByRole("button", { name: "Roadmap" }).click();
  await page.getByRole("button", { name: "Board", exact: true }).click();
  await page.locator('section[aria-label="Roadmap board"]').getByText("Import fails on large files").click();
  const copy = peekSheet(page).getByRole("button", { name: `Copy the id ${id}`, exact: true });
  await expect(copy).toHaveText("…Rm1Ok8");
  await copy.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("status").filter({ hasText: `Copied ${id}.` })).toHaveCount(1);
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(id);
});

test("a project item's move waits as a draft until you approve it, and a draft issue has no comment box", async ({ page }) => {
  await openApp(page, "runs=empty");
  await addProject(page, "acme/7");
  await rail(page).getByRole("button", { name: "Roadmap" }).click();
  await page.getByRole("button", { name: "Board", exact: true }).click();
  const board = page.locator('section[aria-label="Roadmap board"]');
  const peek = peekSheet(page);
  await board.getByText("Sketch the import screen").click();
  await expect(peek.getByRole("heading", { name: "Sketch the import screen" })).toBeVisible();
  await expect(peek.locator("#peek-composer")).toHaveCount(0);

  const hidden = board.locator("article").filter({ hasText: "You can't see this item" });
  await expect(hidden).toHaveAttribute("draggable", "false");
  const actions = hidden.getByRole("button", { name: /^Actions for / });
  await actions.click();
  await expect(hidden.getByText("No moves from No Status")).toBeVisible();
  await actions.click();
  await hidden.getByText("You can't see this item").click();
  await expect(peek.getByRole("button", { name: "No Status", exact: true })).toBeDisabled();
  await expect(peek.locator("#peek-composer")).toHaveCount(0);

  await board.getByText("Import fails on large files").click();
  await expect(peek.locator("#peek-composer")).toBeVisible();
  await peek.getByRole("button", { name: "In Progress", exact: true }).click();
  await peek.getByRole("menuitem", { name: "Done" }).click();
  await expect(board.getByLabel("Done, 2")).toBeVisible();
  await peek.getByRole("button", { name: "Approve" }).click();
  await expect(board.getByLabel("Done, 3")).toBeVisible();
});

test("a draft issue becomes an issue in a watched repository once you approve it, and an issue's comments read back", async ({ page }) => {
  await openApp(page, "runs=empty&mockRepos=3");
  await addProject(page, "acme/7");
  await rail(page).getByRole("button", { name: "Roadmap" }).click();
  await page.getByRole("button", { name: "Board", exact: true }).click();
  const board = page.locator('section[aria-label="Roadmap board"]');
  const peek = peekSheet(page);
  await board.getByText("Import fails on large files").click();
  await expect(peek.getByText("Seen it with a 3 MB file too.")).toBeVisible();

  await board.getByText("Sketch the import screen").click();
  const repo = await peek.getByRole("combobox", { name: "Repository" }).inputValue();
  await peek.getByRole("button", { name: "Draft it" }).click();
  await expect(peek.getByRole("status").filter({ hasText: `Drafted: make it an issue in ${repo}.` })).toBeVisible();
  await expect(peek.getByRole("group", { name: "On GitHub" })).toContainText("Draft issue");
  await peek.getByRole("button", { name: "Approve" }).click();
  await expect(peek.getByRole("group", { name: "On GitHub" })).toContainText(`${repo}#`);
  await expect(peek.getByRole("button", { name: "Draft it" })).toHaveCount(0);
  await expect(peek.locator("#peek-composer")).toBeVisible();
});
