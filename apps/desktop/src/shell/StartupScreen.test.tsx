import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { afterEach, describe, expect, it, vi } from "vitest";
import { StartupScreen } from "./StartupScreen";

afterEach(() => { cleanup(); vi.useRealTimers(); });

describe("StartupScreen", () => {
  it("shows slow detail after ten seconds without announcing ticks", () => {
    vi.useFakeTimers();
    render(<StartupScreen variant="main" progress={{ phase: "loading", elapsedMs: 9000, steps: [{ phase: "opening", durationMs: 400 }] }} />);
    expect(document.getElementById("startup-title")).toHaveTextContent("Loading conversations…");
    expect(document.getElementById("startup-steps")).toBeNull();
    act(() => vi.advanceTimersByTime(1000));
    expect(document.getElementById("startup-detail")).toHaveTextContent("This is taking longer than usual. Peppy is still working.");
    expect(document.getElementById("startup-steps")).toBeNull();
    const announcement = document.getElementById("startup-announcer")?.textContent;
    act(() => vi.advanceTimersByTime(1000));
    expect(announcement).toBe("Loading conversations… This is taking longer than usual. Peppy is still working.");
    expect(document.getElementById("startup-announcer")?.textContent).toBe(announcement);
  });

  it("shows update counts, omits steps in composer, and retries errors", () => {
    const retry = vi.fn();
    const { container, rerender } = render(<StartupScreen variant="composer" progress={{ phase: "updating", elapsedMs: 12000, steps: [], update: { completed: 12400, total: 48000 } }} />);
    expect(screen.getByText("12,400 of 48,000")).toBeVisible();
    expect(screen.getByText("This happens once after an update.")).toBeVisible();
    expect(container.querySelector("#startup-steps")).toBeNull();
    rerender(<StartupScreen variant="composer" error={{ title: "Error", message: "Failed", onRetry: retry }} />);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(retry).toHaveBeenCalledOnce();
    expect(container.querySelector("#startup-screen")).toHaveFocus();
  });

  it("renders singular Loading conversation… for composer loading and ready phases and announces slow state without tick repeats", async () => {
    vi.useFakeTimers();
    const { container, rerender } = render(
      <StartupScreen
        variant="composer"
        progress={{ phase: "loading", elapsedMs: 9000, steps: [{ phase: "opening", durationMs: 400 }] }}
      />,
    );
    expect(document.getElementById("startup-title")).toHaveTextContent("Loading conversation…");
    expect(document.getElementById("startup-announcer")).toHaveTextContent("Loading conversation…");
    expect(container.querySelector("#startup-steps")).toBeNull();

    act(() => vi.advanceTimersByTime(1000));
    expect(container.querySelector("#startup-steps")).toBeNull();
    expect(document.getElementById("startup-announcer")).toHaveTextContent(
      "Loading conversation… This is taking longer than usual. Peppy is still working.",
    );

    const announcerNode = document.getElementById("startup-announcer")!;
    const mutations: MutationRecord[] = [];
    const observer = new MutationObserver((records) => mutations.push(...records));
    observer.observe(announcerNode, { childList: true, subtree: true, characterData: true });
    observer.observe(announcerNode.parentNode!, { childList: true });
    try {
      act(() => vi.advanceTimersByTime(1000));
      await Promise.resolve();
      mutations.push(...observer.takeRecords());
      expect(mutations).toHaveLength(0);
    } finally {
      observer.disconnect();
    }

    rerender(<StartupScreen variant="composer" progress={{ phase: "ready", elapsedMs: 500, steps: [] }} />);
    expect(document.getElementById("startup-title")).toHaveTextContent("Loading conversation…");

    rerender(<StartupScreen variant="main" progress={{ phase: "loading", elapsedMs: 500, steps: [] }} />);
    expect(document.getElementById("startup-title")).toHaveTextContent("Loading conversations…");
  });

  it.each(["ready", "missing"] as const)("uses mount time for %s to detect slow state", phase => {
    vi.useFakeTimers();
    const progress = phase === "ready" ? { phase: "ready" as const, elapsedMs: 600000, steps: [{ phase: "opening" as const, durationMs: 400 }] } : undefined;
    const { container, unmount } = render(<StartupScreen variant="main" progress={progress} />);
    expect(container.querySelector("#startup-screen")).toHaveAttribute("data-startup-slow", "false");
    act(() => vi.advanceTimersByTime(10000));
    expect(container.querySelector("#startup-screen")).toHaveAttribute("data-startup-slow", "true");
    expect(container.querySelector("#startup-steps")).toBeNull();
    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("latches slow after the progress phase changes", () => {
    vi.useFakeTimers();
    const { container, rerender } = render(<StartupScreen variant="main" progress={{ phase: "opening", elapsedMs: 10000, steps: [{ phase: "opening", durationMs: 400 }] }} />);
    expect(container.querySelector("#startup-screen")).toHaveAttribute("data-startup-slow", "true");
    rerender(<StartupScreen variant="main" progress={{ phase: "loading", elapsedMs: 100, steps: [] }} />);
    expect(container.querySelector("#startup-screen")).toHaveAttribute("data-startup-slow", "true");
  });

  it("stops its timer while displaying an error", () => {
    vi.useFakeTimers();
    const { rerender } = render(<StartupScreen variant="main" />);
    expect(vi.getTimerCount()).toBe(1);
    rerender(<StartupScreen variant="main" error={{ title: "Error", message: "Failed", onRetry: vi.fn() }} />);
    expect(vi.getTimerCount()).toBe(0);
  });
});
