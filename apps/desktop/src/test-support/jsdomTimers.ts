import { act, cleanup } from "@testing-library/react";
import { vi } from "vitest";

const JSDOM_RENDERING_FRAME_MS = 20;

/**
 * jsdom >= 31.1 schedules requestAnimationFrame and focus fixup through a shared
 * RenderingScheduler backed by global setTimeout(1000/60). Restoring real timers
 * while its timer is pending on a fake clock leaves its internal handle non-null
 * and stalls requestAnimationFrame for subsequent tests in the same window.
 */
export function flushJsdomRenderingFrame(): void {
  if (vi.isFakeTimers()) {
    act(() => {
      vi.advanceTimersByTime(JSDOM_RENDERING_FRAME_MS);
    });
  }
}

export async function useFakeTimersAfterJsdomFrame(
  options?: Parameters<typeof vi.useFakeTimers>[0],
): Promise<void> {
  if (!vi.isFakeTimers()) {
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  }
  vi.useFakeTimers(options);
}

export async function restoreRealTimers(): Promise<void> {
  if (!vi.isFakeTimers()) return;
  for (let frame = 0; frame < 2; frame += 1) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(JSDOM_RENDERING_FRAME_MS);
    });
  }
  vi.useRealTimers();
}

export function cleanupAndRestoreRealTimers(): void {
  cleanup();
  flushJsdomRenderingFrame();
  vi.useRealTimers();
}
