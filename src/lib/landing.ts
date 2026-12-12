/** Why a review bot login can't be saved, or null when it can. Only a GitHub App acts as a `[bot]` login, and every workflow, one an agent pushes included, acts as github-actions[bot]. The app also refuses any account gh holds on this Mac. */
export function reviewBotProblem(bot: string): string | null {
  const name = bot.endsWith("[bot]") ? bot.slice(0, -5) : bot;
  if (!/^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?$/.test(name)) return `"${bot}" isn't a GitHub login.`;
  if (!bot.endsWith("[bot]")) return `${bot} isn't an app's login. A review bot's login ends in [bot].`;
  if (bot.toLowerCase() === "github-actions[bot]") return "Any workflow acts as github-actions[bot], an agent's too, so its approval can't count.";
  return null;
}

/** What the landing form says before it lets you save, or null when it can be saved. */
export function landingFormProblem(mode: "person" | "allFive", bot: string): string | null {
  if (bot) return reviewBotProblem(bot);
  return mode === "allFive" ? "Name the review bot first. Without its approval nothing merges by itself." : null;
}
