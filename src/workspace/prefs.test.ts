import { describe, expect, it } from "vitest";
import { followPageHidden, followTransparency } from "./prefs";

function fakeRoot() {
  const dataset: DOMStringMap = {};
  const named: Record<string, keyof DOMStringMap> = { "data-transparency": "transparency", "data-page-hidden": "pageHidden" };
  return { dataset, removeAttribute: (name: string) => delete dataset[named[name]] } as unknown as HTMLElement;
}

function fakeSystem(reduce: boolean) {
  const system = {
    reduce,
    listeners: [] as (() => void)[],
    reduceTransparency: () => Promise.resolve(system.reduce),
    onDisplayChanged: (listener: () => void) => {
      system.listeners.push(listener);
      return () => void system.listeners.splice(system.listeners.indexOf(listener), 1);
    },
  };
  return system;
}

const settle = () => new Promise((resolve) => setTimeout(resolve));

describe("following Reduce transparency", () => {
  it("marks the page when the system reduces transparency and unmarks it when the person turns that off", async () => {
    const root = fakeRoot();
    const system = fakeSystem(true);
    followTransparency(system, root);
    await settle();
    expect(root.dataset.transparency).toBe("reduce");

    system.reduce = false;
    system.listeners.forEach((l) => l());
    await settle();
    expect(root.dataset.transparency).toBeUndefined();
  });

  it("keeps the newest answer when an older one arrives late", async () => {
    const root = fakeRoot();
    const answers: ((reduce: boolean) => void)[] = [];
    const system = { ...fakeSystem(false), reduceTransparency: () => new Promise<boolean>((resolve) => answers.push(resolve)) };
    followTransparency(system, root);
    system.listeners.forEach((l) => l());
    answers[1](true);
    answers[0](false);
    await settle();
    expect(root.dataset.transparency).toBe("reduce");
  });

  it("ignores an answer that arrives after it stops", async () => {
    const root = fakeRoot();
    let answer: (reduce: boolean) => void = () => {};
    const system = { ...fakeSystem(false), reduceTransparency: () => new Promise<boolean>((resolve) => (answer = resolve)) };
    const stop = followTransparency(system, root);
    stop();
    answer(true);
    await settle();
    expect(root.dataset.transparency).toBeUndefined();
  });

  it("stops listening and clears the mark when it stops", async () => {
    const root = fakeRoot();
    const system = fakeSystem(true);
    const stop = followTransparency(system, root);
    await settle();
    stop();
    expect(root.dataset.transparency).toBeUndefined();
    expect(system.listeners).toEqual([]);
  });
});

function fakePage(hidden: boolean) {
  const page = {
    hidden,
    listeners: [] as (() => void)[],
    addEventListener: (_: string, listener: () => void) => void page.listeners.push(listener),
    removeEventListener: (_: string, listener: () => void) => void page.listeners.splice(page.listeners.indexOf(listener), 1),
  };
  return page;
}

describe("following whether the page is hidden", () => {
  it("marks the page while the window is hidden and unmarks it once it shows again", () => {
    const root = fakeRoot();
    const page = fakePage(true);
    followPageHidden(page as unknown as Document, root);
    expect(root.dataset.pageHidden).toBe("");

    page.hidden = false;
    page.listeners.forEach((l) => l());
    expect(root.dataset.pageHidden).toBeUndefined();

    page.hidden = true;
    page.listeners.forEach((l) => l());
    expect(root.dataset.pageHidden).toBe("");
  });

  it("stops listening and clears the mark when stopped", () => {
    const root = fakeRoot();
    const page = fakePage(true);
    const stop = followPageHidden(page as unknown as Document, root);
    stop();
    expect(page.listeners).toHaveLength(0);
    expect(root.dataset.pageHidden).toBeUndefined();
  });
});
