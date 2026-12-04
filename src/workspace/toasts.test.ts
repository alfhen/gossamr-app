import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { speakQuietToasts, useToasts } from "./toasts";

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  useToasts.getState().clear();
  vi.useRealTimers();
});

const texts = () => useToasts.getState().toasts.map((t) => t.text);
const offer = (text: string) => useToasts.getState().push(text, "info", { label: "Undo", run: () => undefined }, { keep: true });

describe("stacked Undo offers (G3)", () => {
  it("shows the newest offer first, with the older one behind it", () => {
    offer("Brought 2 runs on CA-401 here.");
    offer("Brought 1 run on CA-402 here.");
    offer("Brought 3 runs on CA-403 here.");
    expect(texts()).toEqual(["Brought 3 runs on CA-403 here.", "Brought 1 run on CA-402 here.", "Brought 2 runs on CA-401 here."]);
  });

  it("still queues behind an error on screen", () => {
    useToasts.getState().push("Couldn't post", "error");
    offer("Held CA-401.");
    offer("Held CA-402.");
    expect(texts()).toEqual(["Couldn't post", "Held CA-402.", "Held CA-401."]);
  });

  it("replaces an offer with the same words, on screen or not", () => {
    offer("Held CA-401.");
    offer("Held CA-401.");
    expect(texts()).toEqual(["Held CA-401."]);
  });
});

describe("the same toast twice", () => {
  it("drops one with the same words, but not one whose own key differs: two items whose short ids end alike", () => {
    useToasts.getState().push("Saved.", "info");
    useToasts.getState().push("Saved.", "info");
    const created = (id: string) => useToasts.getState().push("Created …abc123.", "info", { label: "Open", run: () => undefined }, { same: `created:${id}` });
    expect(created("ghproject:acme/7:ada:PVTI_one_abc123")).not.toBeNull();
    expect(created("ghproject:acme/7:ada:PVTI_two_abc123")).not.toBeNull();
    expect(created("ghproject:acme/7:ada:PVTI_two_abc123")).toBeNull();
    expect(texts()).toEqual(["Saved.", "Created …abc123.", "Created …abc123."]);
    expect(useToasts.getState().toasts.filter((t) => t.action?.label === "Open")).toHaveLength(2);
  });
});

describe("a toast already said elsewhere (G6)", () => {
  it("keeps spoken: false only when it was given, so the live region can stay quiet", () => {
    useToasts.getState().push("Skipped the draft.", "info", undefined, { spoken: false });
    useToasts.getState().push("Held CA-401.", "info");
    const [first, second] = useToasts.getState().toasts;
    expect(first.spoken).toBe(false);
    expect(second.spoken).toBeUndefined();
  });
});

describe("speakQuietToasts (G6)", () => {
  it("lets a quiet toast speak after all, and leaves the others alone", () => {
    useToasts.getState().push("Skipped the draft.", "info", undefined, { spoken: false });
    speakQuietToasts();
    expect(useToasts.getState().toasts[0].spoken).toBeUndefined();
  });
});
