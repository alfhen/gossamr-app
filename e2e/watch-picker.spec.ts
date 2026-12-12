import { expect, test } from "@playwright/test";

// `?mockRepos=14` signs in a GitHub connection with more repositories than can be watched whole, so the picker opens (src/backend/mockWatch.ts).
test("the repository picker ticks nothing by itself, and a search lists only what matches", async ({ page }) => {
  await page.goto("/?runs=empty&mockRepos=14");
  const list = page.getByRole("list", { name: "Available repositories" });
  await expect(list.getByText("Suggested for you")).toBeVisible();
  await expect(page.getByText("0 selected")).toBeVisible();
  await expect(page.getByRole("button", { name: "Start watching" })).toBeDisabled();
  await expect(list.getByRole("checkbox", { checked: true })).toHaveCount(0);

  await page.getByRole("searchbox", { name: "Search repositories" }).fill("webshop");
  await expect(list.getByText("Matching “webshop”")).toBeVisible();
  await expect(list.getByRole("listitem").filter({ hasText: "webshop" }).first()).toBeVisible();
  await expect(list.getByRole("listitem").filter({ hasNotText: "webshop" })).toHaveCount(0);

  await page.getByRole("searchbox", { name: "Search repositories" }).fill("");
  await page.getByRole("button", { name: "Select suggested" }).click();
  await expect(page.getByText("0 selected")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Start watching" })).toBeEnabled();
});
