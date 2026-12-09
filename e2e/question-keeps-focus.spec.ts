import { expect, test, type Locator, type Page } from "@playwright/test";
import { PIP_INPUT, activeIsBody, advanceRuns, askPip, askRun, mockRuns, openApp, paneSettled, pipPane, startAgent, startInvestigationAfterWake, workstreamOnHome, workstreamSheet } from "./support/app";

const timelineBody = (page: Page) => pipPane(page).locator("[data-timeline]");

/** A workstream on CA-401 with two runs working and a few turns in its conversation, enough for Pip's timeline to scroll. */
async function twoWorkingRuns(page: Page) {
  await openApp(page, "runs=empty&prSurface=manual&pipPace=1");
  await workstreamOnHome(page, "CA-401");
  await startInvestigationAfterWake(page);
  const first = (await mockRuns(page))[0].id;
  const second = await startAgent(page, "CA-401", "investigate again");
  for (const id of [first, second]) await expect.poll(async () => (await advanceRuns(page, 1, id), (await mockRuns(page)).find((r) => r.id === id)?.state)).toBe("working");
  for (const what of ["What is R1 doing?", "And R2?"]) {
    await askPip(page, what);
    await paneSettled(page);
  }
  // Past the moment after a turn of yours ends in which the timeline still follows it down (OWN_END_MS).
  await page.waitForTimeout(1_600);
  return { first, second };
}

/**
 * Where the keyboard is, what it holds and where it sits; the scroll of Work's list, the workstream's detail and the window;
 * and what Pip's timeline shows at its top. The timeline is read as the entry at its top and where that sits, not its
 * scrollTop, because it keeps that entry still when one above it grows (a run's line saying it asks), which changes scrollTop.
 */
const where = (page: Page) =>
  page.evaluate(() => {
    const at = document.activeElement as HTMLInputElement | null;
    const scrollers = Array.from(document.querySelectorAll<HTMLElement>("[data-bar-scroll], [data-sheet-body]")).map((el) => el.scrollTop);
    const timeline = document.querySelector<HTMLElement>("[data-timeline]");
    const top = timeline?.getBoundingClientRect().top ?? 0;
    const first = Array.from(timeline?.querySelectorAll<HTMLElement>("[data-timeline-entry]") ?? []).find((e) => e.getBoundingClientRect().bottom > top);
    const reading = first ? { entry: first.getAttribute("data-timeline-entry"), at: first.getBoundingClientRect().top - top } : null;
    return { focus: at?.getAttribute("aria-label") ?? at?.tagName ?? null, value: at?.value ?? null, top: at?.getBoundingClientRect().top, scrollers, reading, window: window.scrollY };
  });

/** Has run `id` ask `question` and checks that nothing moved: the same as `where` before, the timeline's entry to within a pixel of rounding. */
async function asksInPlace(page: Page, id: string, question: string) {
  await settled(page);
  const before = await where(page);
  await asks(page, id, question);
  await settled(page);
  const after = await where(page);
  expect({ ...after, reading: after.reading?.entry }).toEqual({ ...before, reading: before.reading?.entry });
  expect(Math.abs((after.reading?.at ?? 0) - (before.reading?.at ?? 0))).toBeLessThanOrEqual(1);
}

/** Waits until Pip's timeline stops changing height: a turn that just finished folds its steps away over a few frames. */
async function settled(page: Page) {
  const height = () => timelineBody(page).evaluate((el) => el.scrollHeight);
  await expect
    .poll(async () => {
      const was = await height();
      await page.waitForTimeout(250);
      return (await height()) === was;
    })
    .toBe(true);
}

/** How far Pip's timeline is from its end, in pixels. */
const gapToEnd = (page: Page) => timelineBody(page).evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight);

/** Pip's timeline at its end, as it is after a turn, where it followed every new entry before. */
async function toTheEnd(page: Page) {
  await timelineBody(page).evaluate((el) => el.scrollTo({ top: el.scrollHeight }));
  await expect.poll(() => gapToEnd(page)).toBeLessThan(2);
}

/** Has run `id` ask, and waits for the question in Needs you and for Pip's wake about it to finish. */
async function asks(page: Page, id: string, question: string) {
  await askRun(page, id, question);
  await expect(workstreamSheet(page).locator("[data-needs-pane]").filter({ hasText: question })).toHaveCount(1);
  await expect(timelineBody(page).getByText(question).first()).toBeAttached();
  await paneSettled(page);
}

async function typeIn(field: Locator, text: string) {
  await field.click();
  await field.pressSequentially(text);
  await expect(field).toBeFocused();
}

test.describe("a run's question arriving while you type", () => {
  test("leaves Pip's message box focused and Pip's timeline where it was", async ({ page }) => {
    const { second } = await twoWorkingRuns(page);
    const box = page.locator(PIP_INPUT);
    await typeIn(box, "half a thought");
    await toTheEnd(page);
    await asksInPlace(page, second, "Which cache should R2 use?");
    await box.pressSequentially(", finished");
    await expect(box).toHaveValue("half a thought, finished");
  });

  test("leaves a text input in Pip's pane focused and the pane where it was", async ({ page }) => {
    const { second } = await twoWorkingRuns(page);
    await pipPane(page).getByRole("button", { name: /^Your next message to Pip runs on/ }).click();
    await pipPane(page).getByRole("menuitem", { name: "Add model…" }).click();
    const field = pipPane(page).getByLabel("Model id");
    await typeIn(field, "claude-next");
    await toTheEnd(page);
    await asksInPlace(page, second, "Which cache should R2 use?");
    await expect(field).toHaveValue("claude-next");
  });

  test("leaves an answer box in Needs you focused, and the app and Pip's pane where they were", async ({ page }) => {
    const { first, second } = await twoWorkingRuns(page);
    await asks(page, first, "Which database?");
    await workstreamSheet(page).locator("[data-needs-pane]").filter({ hasText: "Which database?" }).getByRole("button", { name: "Decide" }).click();
    const answer = workstreamSheet(page).getByRole("textbox", { name: "Your answer" });
    await typeIn(answer, "Postgres");
    await toTheEnd(page);
    await asksInPlace(page, second, "Which cache should R2 use?");
    await answer.pressSequentially(" 16");
    await expect(answer).toHaveValue("Postgres 16");
  });

  test("leaves a text input in the app focused, and the app and Pip's pane where they were", async ({ page }) => {
    const { first, second } = await twoWorkingRuns(page);
    await toTheEnd(page);
    await page.locator(PIP_INPUT).blur();
    await page.keyboard.press("ControlOrMeta+k");
    const field = page.getByRole("dialog", { name: "Command palette" }).getByRole("combobox");
    await typeIn(field, "open the");
    await asksInPlace(page, second, "Which cache should R2 use?");
    await expect(field).toHaveValue("open the");
    // Held, what Pip said about R2's question waits below the fold.
    expect(await gapToEnd(page)).toBeGreaterThan(20);
    // Put away, the palette holds nothing: the next question is followed to the end again.
    await page.keyboard.press("Escape");
    await expect(field).toHaveCount(0);
    await asks(page, first, "Which database?");
    await expect.poll(() => gapToEnd(page)).toBeLessThan(2);
  });

  test("an empty message box left focused after a send does not hold Pip's timeline", async ({ page }) => {
    const { second } = await twoWorkingRuns(page);
    const box = page.locator(PIP_INPUT);
    await expect(box).toBeFocused();
    await expect(box).toHaveValue("");
    // Longer than a key pressed in the box still counts as typing there (TYPED_MS).
    await page.waitForTimeout(3_500);
    await toTheEnd(page);
    await settled(page);
    await asks(page, second, "Which cache should R2 use?");
    await expect.poll(() => gapToEnd(page)).toBeLessThan(2);
    await expect(box).toBeFocused();
  });

  test("with nothing focused, Pip's timeline still follows its end to show the question", async ({ page }) => {
    const { second } = await twoWorkingRuns(page);
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    expect(await activeIsBody(page)).toBe(true);
    await toTheEnd(page);
    const before = await timelineBody(page).evaluate((el) => el.scrollTop);
    await asks(page, second, "Which cache should R2 use?");
    await expect.poll(() => gapToEnd(page)).toBeLessThan(2);
    expect(await timelineBody(page).evaluate((el) => el.scrollTop)).toBeGreaterThan(before);
  });
});
