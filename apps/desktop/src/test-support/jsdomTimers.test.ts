import { render } from "@testing-library/react";
import { createElement, useEffect } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  cleanupAndRestoreRealTimers,
  flushJsdomRenderingFrame,
  restoreRealTimers,
  useFakeTimersAfterJsdomFrame,
} from "./jsdomTimers";

const clockOptions = { toFake: ["setTimeout", "clearTimeout", "Date"] as const };

async function expectFrameAndFocus(): Promise<void> {
  await restoreRealTimers();
  const realButton = document.createElement("button");
  document.body.append(realButton);
  await new Promise<void>((resolve) => requestAnimationFrame(() => {
    realButton.focus();
    resolve();
  }));
  expect(document.activeElement).toBe(realButton);
  await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
  const button = document.createElement("button");
  document.body.append(button);
  let ran = false;
  requestAnimationFrame(() => {
    ran = true;
    button.focus();
  });
  flushJsdomRenderingFrame();
  expect(ran).toBe(true);
  expect(document.activeElement).toBe(button);
}

afterEach(() => {
  cleanupAndRestoreRealTimers();
  document.body.replaceChildren();
});

describe("jsdom rendering timer drain", () => {
  it("drains focus fixup and restores real timers when React cleanup throws", async () => {
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    vi.useFakeTimers();
    const error = new Error("unmount failed");
    function ThrowingComponent() {
      useEffect(() => () => { throw error; }, []);
      return createElement("button", null, "Focus");
    }
    const { getByRole } = render(createElement(ThrowingComponent));
    const button = getByRole("button");
    button.focus();
    button.append(document.createElement("img"));
    expect(() => cleanupAndRestoreRealTimers()).toThrow(error);
    expect(vi.isFakeTimers()).toBe(false);
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  });

  it("does not hand off a scheduler tick already executed in the tenth advance", async () => {
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    vi.useFakeTimers();
    const button = document.createElement("button");
    document.body.append(button);
    button.focus();
    let mutations = 0;
    const mutate = () => {
      button.append(document.createElement("img"));
      mutations += 1;
      if (mutations < 10) setTimeout(mutate, mutations === 9 ? 6 : 20);
    };
    setTimeout(mutate, 15);
    const advance = vi.spyOn(vi, "advanceTimersByTime");
    const originalUseRealTimers = vi.useRealTimers.bind(vi);
    let realTimeout: ReturnType<typeof vi.spyOn> | undefined;
    let remainingTimers = -1;
    const switchTimers = vi.spyOn(vi, "useRealTimers").mockImplementation(() => {
      remainingTimers = vi.getTimerCount();
      const result = originalUseRealTimers();
      realTimeout = vi.spyOn(globalThis, "setTimeout");
      return result;
    });
    try {
      cleanupAndRestoreRealTimers();
      expect(mutations).toBe(10);
      expect(advance).toHaveBeenCalledTimes(10);
      expect(remainingTimers).toBe(0);
      expect(realTimeout).not.toHaveBeenCalled();
    } finally {
      switchTimers.mockRestore();
      realTimeout?.mockRestore();
      advance.mockRestore();
    }
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  });

  it("drains chained frames during cleanup and leaves frames and focus working", async () => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    const callbacks: number[] = [];
    requestAnimationFrame(() => {
      callbacks.push(1);
      requestAnimationFrame(() => callbacks.push(2));
    });
    cleanupAndRestoreRealTimers();
    expect(callbacks).toEqual([1, 2]);
    await expectFrameAndFocus();
  });

  it("drains rendering scheduled by an async DOM mutation on a focused button", async () => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    const button = document.createElement("button");
    document.body.append(button);
    button.focus();
    const mutate = () => {
      void Promise.resolve().then(() => {
        button.append(document.createElement("img"));
        if (button.querySelectorAll("img").length < 3) requestAnimationFrame(mutate);
      });
    };
    requestAnimationFrame(mutate);
    await restoreRealTimers();
    expect(button.querySelectorAll("img")).toHaveLength(3);
    await expectFrameAndFocus();
  });

  it("drains chained real frames before enabling fake timers", async () => {
    const callbacks: number[] = [];
    requestAnimationFrame(() => {
      callbacks.push(1);
      requestAnimationFrame(() => callbacks.push(2));
    });
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    expect(callbacks).toEqual([1, 2]);
    await expectFrameAndFocus();
  });

  it("stops when idle without firing an unrelated long timer", async () => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    const unrelated = vi.fn();
    setTimeout(unrelated, 35);
    requestAnimationFrame(() => {});
    flushJsdomRenderingFrame();
    expect(unrelated).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(1);
  });

  it.each(["cleanup", "restore"] as const)("handles default fake timers with %s", async (method) => {
    vi.useFakeTimers();
    requestAnimationFrame(() => {});
    if (method === "cleanup") cleanupAndRestoreRealTimers();
    else await restoreRealTimers();
    await expectFrameAndFocus();
  });

  it.each(["cleanup", "restore"] as const)("drains late focus fixup with default timers using %s", async (method) => {
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    vi.useFakeTimers();
    const button = document.createElement("button");
    document.body.append(button);
    button.focus();
    setTimeout(() => button.append(document.createElement("img")), 35);
    if (method === "cleanup") cleanupAndRestoreRealTimers();
    else await restoreRealTimers();
    expect(button.querySelector("img")).not.toBeNull();
    expect(vi.isFakeTimers()).toBe(false);
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  });

  it.each(["cleanup", "restore"] as const)("hands off recurring focus fixups at the bound using %s", async (method) => {
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    vi.useFakeTimers();
    const button = document.createElement("button");
    document.body.append(button);
    button.focus();
    let active = true;
    const mutate = () => {
      button.append(document.createElement("img"));
      if (active) setTimeout(mutate, 20);
    };
    setTimeout(mutate, 15);
    const syncAdvance = vi.spyOn(vi, "advanceTimersByTime");
    const asyncAdvance = vi.spyOn(vi, "advanceTimersByTimeAsync");
    try {
      if (method === "cleanup") cleanupAndRestoreRealTimers();
      else await restoreRealTimers();
      active = false;
      expect(syncAdvance.mock.calls.length + asyncAdvance.mock.calls.length).toBe(10);
      expect(vi.isFakeTimers()).toBe(false);
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    } finally {
      active = false;
      syncAdvance.mockRestore();
      asyncAdvance.mockRestore();
    }
  });

  it.each(["cleanup", "restore"] as const)("ignores wrapped rAF timers during probes using %s", async (method) => {
    const nativeRaf = window.requestAnimationFrame.bind(window);
    const realClearTimeout = globalThis.clearTimeout;
    const realTimers: number[] = [];
    const ordinary = vi.fn();
    let previousFake = false;
    let phaseCalls = 0;
    const wrapper = vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
      const fake = vi.isFakeTimers();
      if (fake !== previousFake) {
        previousFake = fake;
        phaseCalls = 0;
      }
      if (phaseCalls++ === 0) {
        const timer = setTimeout(ordinary, 1000 / 60);
        if (!fake) realTimers.push(timer);
      }
      return nativeRaf(callback);
    });
    let active = true;
    let handle = 0;
    let calls = 0;
    const loop = () => {
      calls += 1;
      if (active) handle = nativeRaf(loop);
    };
    try {
      await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
      realTimers.forEach(realClearTimeout);
      handle = nativeRaf(loop);
      if (method === "cleanup") cleanupAndRestoreRealTimers();
      else await restoreRealTimers();
      const callsAfterTeardown = calls;
      ordinary.mockClear();
      wrapper.mockRestore();
      await new Promise<void>((resolve) => nativeRaf(() => resolve()));
      expect(calls).toBeGreaterThan(callsAfterTeardown);
      expect(ordinary).not.toHaveBeenCalled();
    } finally {
      active = false;
      window.cancelAnimationFrame(handle);
      wrapper.mockRestore();
      realTimers.forEach(realClearTimeout);
    }
  });

  it.each(["cleanup", "restore"] as const)("handles Date-only fake timers with %s", async (method) => {
    vi.useFakeTimers({ toFake: ["Date"] });
    if (method === "cleanup") cleanupAndRestoreRealTimers();
    else await restoreRealTimers();
    await expectFrameAndFocus();
  });

  it("bounds a self-rescheduling frame loop", async () => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    let handle = 0;
    let calls = 0;
    const callback = () => {
      calls += 1;
      handle = requestAnimationFrame(callback);
    };
    handle = requestAnimationFrame(callback);
    const advance = vi.spyOn(vi, "advanceTimersByTime");
    try {
      flushJsdomRenderingFrame();
      expect(advance).toHaveBeenCalledTimes(10);
      expect(calls).toBeGreaterThanOrEqual(10);
    } finally {
      advance.mockRestore();
      cancelAnimationFrame(handle);
      cleanupAndRestoreRealTimers();
    }
  });

  it.each(["cleanup", "restore"] as const)("hands off a bounded frame loop with %s", async (method) => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    let active = true;
    let handle = 0;
    let calls = 0;
    const loop = () => {
      calls += 1;
      if (active) handle = requestAnimationFrame(loop);
    };
    handle = requestAnimationFrame(loop);
    const syncAdvance = vi.spyOn(vi, "advanceTimersByTime");
    const asyncAdvance = vi.spyOn(vi, "advanceTimersByTimeAsync");
    try {
      if (method === "cleanup") cleanupAndRestoreRealTimers();
      else await restoreRealTimers();
      expect(syncAdvance.mock.calls.length + asyncAdvance.mock.calls.length).toBeLessThanOrEqual(10);
      const callsAfterTeardown = calls;
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
      expect(calls).toBeGreaterThan(callsAfterTeardown);
    } finally {
      active = false;
      cancelAnimationFrame(handle);
      syncAdvance.mockRestore();
      asyncAdvance.mockRestore();
    }
    await expectFrameAndFocus();
  });

  it.each(["cleanup", "restore"] as const)("does not replay an ordinary frame-delay timer with %s", async (method) => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    const ordinary = vi.fn();
    let active = true;
    let scheduleOrdinary = true;
    let handle = 0;
    let calls = 0;
    const loop = () => {
      calls += 1;
      if (active) handle = requestAnimationFrame(loop);
      if (scheduleOrdinary) setTimeout(ordinary, 1000 / 60);
    };
    handle = requestAnimationFrame(loop);
    try {
      if (method === "cleanup") cleanupAndRestoreRealTimers();
      else await restoreRealTimers();
      scheduleOrdinary = false;
      const ordinaryCount = ordinary.mock.calls.length;
      const callsAfterTeardown = calls;
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
      expect(calls).toBeGreaterThan(callsAfterTeardown);
      expect(ordinary).toHaveBeenCalledTimes(ordinaryCount);
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
      expect(ordinary).toHaveBeenCalledTimes(ordinaryCount);
    } finally {
      active = false;
      scheduleOrdinary = false;
      cancelAnimationFrame(handle);
    }
  });

  it("hands off a successor after an async drain error", async () => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    let successorRan = false;
    requestAnimationFrame(() => {
      requestAnimationFrame(() => { successorRan = true; });
      setTimeout(() => { throw new Error("async boom"); }, 1);
    });
    await expect(restoreRealTimers()).rejects.toThrow("async boom");
    expect(vi.isFakeTimers()).toBe(false);
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    expect(successorRan).toBe(true);
    await expectFrameAndFocus();
  });

  it.each(["cleanup", "restore"] as const)("restores real timers after a drain error with %s", async (method) => {
    await useFakeTimersAfterJsdomFrame({ toFake: [...clockOptions.toFake] });
    const handle = requestAnimationFrame(() => {});
    const error = new Error("boom");
    setTimeout(() => { throw error; }, 5);
    try {
      if (method === "cleanup") expect(() => cleanupAndRestoreRealTimers()).toThrow(error);
      else await expect(restoreRealTimers()).rejects.toBe(error);
      expect(vi.isFakeTimers()).toBe(false);
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    } finally {
      cancelAnimationFrame(handle);
    }
  });
});
