import { describe, expect, it } from "vitest";
import { MockBackend } from "./mock";

describe("the mock's GitHub Projects", () => {
  it("adds a project under the id the desktop makes, and refuses it twice", async () => {
    const b = new MockBackend();
    expect(await b.githubProjectAdd("Ada", "Acme", 7)).toBe("ghproject:acme/7:ada");
    await expect(b.githubProjectAdd("ada", "acme", 7)).rejects.toThrow("You already have acme/7 as ada.");
  });
});
