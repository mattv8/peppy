import { act, cleanup } from "@testing-library/react";
import { vi } from "vitest";

const JSDOM_RENDERING_FRAME_MS = 20;
const MAX_RENDERING_DRAIN_ADVANCES = 10;
const UNKNOWN_SCHEDULER_FALLBACK_FRAMES = 2;
const JSDOM_RENDERING_DELAY_MS = 1000 / 60;

type SchedulerState = "idle" | "pending" | "unknown";
type SchedulerTracking = {
  liveSchedulerTickPending: boolean;
  liveSchedulerTimerId: ReturnType<typeof setTimeout> | null;
};
const windowSchedulerTicks = new WeakMap<Window, () => void>();

function wrapSetTimeout(observe: (args: Parameters<typeof setTimeout>) => void): () => void {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "setTimeout");
  const original = globalThis.setTimeout;
  globalThis.setTimeout = ((...args: Parameters<typeof setTimeout>) => {
    observe(args);
    return original(...args);
  }) as typeof setTimeout;
  return () => {
    if (descriptor) Object.defineProperty(globalThis, "setTimeout", descriptor);
    else Reflect.deleteProperty(globalThis, "setTimeout");
  };
}

function isJsdomRenderingSchedulerCall(args: Parameters<typeof setTimeout>): args is [() => void, number] {
  const [callback, delay, ...rest] = args;
  if (typeof callback !== "function" || delay !== JSDOM_RENDERING_DELAY_MS || rest.length !== 0) return false;
  const caller = (new Error().stack ?? "").split("\n").slice(1)
    .find((frame) => !frame.includes("jsdomTimers.ts"));
  return /[/\\]RenderingScheduler\.js:\d+:\d+/.test(caller ?? "");
}

function trackSchedulerTimers(tracking: SchedulerTracking): () => void {
  const timeoutDescriptor = Object.getOwnPropertyDescriptor(globalThis, "setTimeout");
  const clearDescriptor = Object.getOwnPropertyDescriptor(globalThis, "clearTimeout");
  const originalTimeout = globalThis.setTimeout;
  const originalClear = globalThis.clearTimeout;
  globalThis.setTimeout = ((...args: Parameters<typeof setTimeout>) => {
    if (!isJsdomRenderingSchedulerCall(args)) return originalTimeout(...args);
    const [callback, delay] = args;
    if (typeof window !== "undefined" && !windowSchedulerTicks.has(window)) {
      windowSchedulerTicks.set(window, () => callback());
    }
    tracking.liveSchedulerTickPending = true;
    const id = originalTimeout(() => {
      tracking.liveSchedulerTickPending = false;
      tracking.liveSchedulerTimerId = null;
      callback();
    }, delay);
    tracking.liveSchedulerTimerId = id as ReturnType<typeof setTimeout>;
    return id;
  }) as typeof setTimeout;
  globalThis.clearTimeout = ((id: Parameters<typeof clearTimeout>[0]) => {
    if (id === tracking.liveSchedulerTimerId) {
      tracking.liveSchedulerTickPending = false;
      tracking.liveSchedulerTimerId = null;
    }
    return originalClear(id);
  }) as typeof clearTimeout;
  return () => {
    if (timeoutDescriptor) Object.defineProperty(globalThis, "setTimeout", timeoutDescriptor);
    else Reflect.deleteProperty(globalThis, "setTimeout");
    if (clearDescriptor) Object.defineProperty(globalThis, "clearTimeout", clearDescriptor);
    else Reflect.deleteProperty(globalThis, "clearTimeout");
  };
}

function isSetTimeoutFaked(): boolean {
  if (!vi.isFakeTimers()) return false;
  const before = vi.getTimerCount();
  const id = setTimeout(() => {}, 0);
  const increased = vi.getTimerCount() > before;
  clearTimeout(id);
  return increased;
}

function probeFakeJsdomRenderingScheduler(): SchedulerState {
  if (!isSetTimeoutFaked() || typeof window === "undefined" || typeof window.requestAnimationFrame !== "function") return "idle";

  const before = vi.getTimerCount();
  let capturedTick: (() => void) | undefined;
  const restore = wrapSetTimeout((args) => {
    if (isJsdomRenderingSchedulerCall(args)) capturedTick = args[0];
  });
  let first: number | undefined;
  let second: number | undefined;
  let afterFirst: number;
  let afterSecond: number;
  try {
    first = window.requestAnimationFrame(() => {});
    afterFirst = vi.getTimerCount();
    second = window.requestAnimationFrame(() => {});
    afterSecond = vi.getTimerCount();
  } finally {
    try {
      if (second !== undefined) window.cancelAnimationFrame(second);
    } finally {
      try {
        if (first !== undefined) window.cancelAnimationFrame(first);
      } finally {
        restore();
      }
    }
  }
  const afterCancel = vi.getTimerCount();
  if (typeof first !== "number" || first === 0 || typeof second !== "number" || second === 0) return "idle";
  if (afterSecond > afterFirst) return "unknown";
  if (afterSecond === afterFirst && afterFirst > before && capturedTick) windowSchedulerTicks.set(window, capturedTick);
  // Either the probe created and canceled the timer, or cancellation stopped an
  // existing idle timer. Both outcomes guarantee the scheduler has no timer.
  if ((afterFirst > before && afterCancel === before) || (afterFirst === before && afterCancel < before)) return "idle";
  return "pending";
}

function probeRealJsdomRenderingScheduler(): SchedulerState {
  if (typeof window === "undefined" || typeof window.requestAnimationFrame !== "function") return "idle";

  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "setTimeout");
  const original = globalThis.setTimeout;
  let calls = 0;
  let schedulerCalls = 0;
  let first: number | undefined;
  let second: number | undefined;
  let afterFirst = 0;
  let afterSecond = 0;
  let afterFirstScheduler = 0;
  let afterSecondScheduler = 0;
  let capturedTick: (() => void) | undefined;
  try {
    globalThis.setTimeout = ((...args: Parameters<typeof setTimeout>) => {
      calls += 1;
      if (isJsdomRenderingSchedulerCall(args)) {
        schedulerCalls += 1;
        capturedTick = args[0];
      }
      return original(...args);
    }) as typeof setTimeout;
    try {
      first = window.requestAnimationFrame(() => {});
      afterFirst = calls;
      afterFirstScheduler = schedulerCalls;
      second = window.requestAnimationFrame(() => {});
      afterSecond = calls;
      afterSecondScheduler = schedulerCalls;
    } finally {
      try {
        if (second !== undefined) window.cancelAnimationFrame(second);
      } finally {
        if (first !== undefined) window.cancelAnimationFrame(first);
      }
    }
  } finally {
    if (descriptor) Object.defineProperty(globalThis, "setTimeout", descriptor);
    else Reflect.deleteProperty(globalThis, "setTimeout");
  }
  if (typeof first !== "number" || first === 0 || typeof second !== "number" || second === 0) return "idle";
  if (afterSecondScheduler > afterFirstScheduler || (afterFirstScheduler === 0 && afterSecond > afterFirst)) return "unknown";
  if (afterSecondScheduler === afterFirstScheduler && afterFirstScheduler > 0 && capturedTick) windowSchedulerTicks.set(window, capturedTick);
  if (afterFirstScheduler > 0) return "idle";
  return "pending";
}

function drainFakeJsdomRenderingSchedulerSync(maxAdvances: number, tracking: SchedulerTracking): void {
  if (!isSetTimeoutFaked()) return;
  for (let frame = 0; frame < maxAdvances; frame += 1) {
    const state = probeFakeJsdomRenderingScheduler();
    if (state === "idle") break;
    const restore = trackSchedulerTimers(tracking);
    try {
      act(() => {
        vi.advanceTimersByTime(JSDOM_RENDERING_FRAME_MS);
      });
    } finally {
      restore();
    }
    if (state === "unknown" && frame + 1 >= UNKNOWN_SCHEDULER_FALLBACK_FRAMES && !tracking.liveSchedulerTickPending) break;
  }
}

/** Drain jsdom's shared rendering timer before changing clock implementations. */
export function flushJsdomRenderingFrame(): void {
  drainFakeJsdomRenderingSchedulerSync(MAX_RENDERING_DRAIN_ADVANCES, { liveSchedulerTickPending: false, liveSchedulerTimerId: null });
}

export async function useFakeTimersAfterJsdomFrame(
  options?: Parameters<typeof vi.useFakeTimers>[0],
): Promise<void> {
  if (!vi.isFakeTimers()) {
    for (let frame = 0; frame < MAX_RENDERING_DRAIN_ADVANCES; frame += 1) {
      const state = probeRealJsdomRenderingScheduler();
      if (state === "idle") break;
      await new Promise<void>((resolve) => window.requestAnimationFrame(() => resolve()));
      if (state === "unknown") break;
    }
  }
  vi.useFakeTimers(options);
}

export async function restoreRealTimers(): Promise<void> {
  if (!vi.isFakeTimers()) return;
  const tracking: SchedulerTracking = { liveSchedulerTickPending: false, liveSchedulerTimerId: null };
  try {
    if (isSetTimeoutFaked()) {
      let remaining = MAX_RENDERING_DRAIN_ADVANCES;
      while (remaining > 1) {
        const state = probeFakeJsdomRenderingScheduler();
        if (state === "idle") break;
        const restore = trackSchedulerTimers(tracking);
        try {
          await act(async () => {
            await vi.advanceTimersByTimeAsync(JSDOM_RENDERING_FRAME_MS);
          });
        } finally {
          restore();
        }
        remaining -= 1;
        if (state === "unknown" && MAX_RENDERING_DRAIN_ADVANCES - remaining >= UNKNOWN_SCHEDULER_FALLBACK_FRAMES && !tracking.liveSchedulerTickPending) break;
      }
      drainFakeJsdomRenderingSchedulerSync(remaining, tracking);
    }
  } finally {
    restoreTimersWithSchedulerHandoff(tracking);
  }
}

export function cleanupAndRestoreRealTimers(): void {
  const tracking: SchedulerTracking = { liveSchedulerTickPending: false, liveSchedulerTimerId: null };
  try {
    try {
      const restore = trackSchedulerTimers(tracking);
      try {
        cleanup();
      } finally {
        restore();
      }
    } catch (cleanupError) {
      try {
        drainFakeJsdomRenderingSchedulerSync(MAX_RENDERING_DRAIN_ADVANCES, tracking);
      } catch {
        // Preserve the cleanup error if draining also fails.
      }
      throw cleanupError;
    }
    drainFakeJsdomRenderingSchedulerSync(MAX_RENDERING_DRAIN_ADVANCES, tracking);
  } finally {
    restoreTimersWithSchedulerHandoff(tracking);
  }
}

function restoreTimersWithSchedulerHandoff(tracking: SchedulerTracking): void {
  let tick: (() => void) | undefined;
  try {
    const hasFakeTimers = isSetTimeoutFaked() && vi.getTimerCount() > 0;
    const finalState = typeof window !== "undefined" && hasFakeTimers
      ? probeFakeJsdomRenderingScheduler()
      : "idle";
    if (typeof window !== "undefined" && hasFakeTimers && (finalState === "pending" || (finalState === "unknown" && tracking.liveSchedulerTickPending))) {
      tick = windowSchedulerTicks.get(window);
    }
  } finally {
    vi.useRealTimers();
  }
  if (tick) globalThis.setTimeout(tick, JSDOM_RENDERING_DELAY_MS);
}
