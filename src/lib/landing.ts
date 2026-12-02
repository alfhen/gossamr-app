/** Why a review bot login can't be saved for a repo of `owner`'s GitHub account, or null when it can. */
export function reviewBotProblem(bot: string, owner: string): string | null {
  const name = bot.endsWith("[bot]") ? bot.slice(0, -5) : bot;
  if (!/^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?$/.test(name)) return `"${bot}" isn't a GitHub login.`;
  if (bot.toLowerCase() === owner.toLowerCase()) return "That's your own account. Agents act as you, so its approval can't count.";
  return null;
}

/** The login of a GitHub connection, from its id. */
export const loginOf = (connectionId: string) => connectionId.replace(/^github:/, "");
