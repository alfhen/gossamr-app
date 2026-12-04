import { expect, test } from "@playwright/test";
import { askRun, mockRuns, openAgents, openApp, openRunOf, runSheet } from "./support/app";

test("an answer being typed in a run's sheet stays when the agent asks the same question again", async ({ page }) => {
  await openApp(page);
  await openAgents(page);
  const run = (await mockRuns(page)).find((r) => r.key === "CA-409" && r.state === "needsAnswer");
  expect(run).toBeTruthy();
  await openRunOf(page, "CA-409");
  const sheet = runSheet(page);
  const question = (await sheet.locator("[data-agent-question]").textContent())?.trim() ?? "";
  expect(question).not.toBe("");
  const box = sheet.getByRole("textbox", { name: "Your answer" });
  await box.fill("Yes, keep the old");
  // The same question asked again, as an agent whose ask ended asks it, redraws the sheet.
  const again = `${question.replace(/ /g, "  ")}\n`;
  await askRun(page, run!.id, again);
  await expect.poll(() => sheet.locator("[data-agent-question]").textContent()).toContain(again.trim());
  await expect(box).toHaveValue("Yes, keep the old");
  await box.pressSequentially(" rounding.");
  await expect(box).toHaveValue("Yes, keep the old rounding.");
});
