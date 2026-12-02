import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DesktopBridge } from "@peppy/desktop-ui/bridge-contracts";
import { BrowserUnlockModal } from "./BrowserUnlockModal";

afterEach(cleanup);

function openModal(overrides: Partial<DesktopBridge> = {}, mcpPending = false) {
  const bridge = { unlock_sync: vi.fn().mockResolvedValue(undefined), unlock_with_passphrase: vi.fn().mockResolvedValue({ remember: "skipped" }), ...overrides } as DesktopBridge;
  const onNotNow = vi.fn();
  const onResult = vi.fn();
  render(<BrowserUnlockModal variant="locked" bridge={bridge} mcpPending={mcpPending} focusFallback={{ current: null }} onNotNow={onNotNow} onResult={onResult} />);
  return { bridge, onNotNow, onResult };
}

describe("BrowserUnlockModal", () => {
  it("handles the key-changed variant, dismissal, and wrong phrases", async () => {
    const unlock = vi.fn().mockRejectedValue({ code: "unlock-failed" });
    const cancel = vi.fn();
    const bridge = { unlock_with_passphrase: unlock } as unknown as DesktopBridge;
    render(<BrowserUnlockModal bridge={bridge} variant="key-changed" mcpPending focusFallback={{ current: null }} onCancel={cancel} />);
    expect(screen.getByRole("heading", { name: "Unlock new messages" })).toBeVisible();
    expect(screen.getByText(/Older messages stay readable/)).toBeVisible();
    expect(screen.getByText(/AI client is waiting/)).toBeVisible();
    expect(document.getElementById("browser-unlock-modal-form")).toHaveAttribute("data-unlock-variant", "key-changed");
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
    const input = screen.getByLabelText("Vault key phrase") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "phrase" } });
    fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
    expect(input.value).toBe("");
    expect(await screen.findByText("That Vault key phrase didn't work. Use your current key phrase and try again.")).toBeVisible();
    expect(unlock).toHaveBeenCalledWith("phrase", false);
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(screen.getByText("Cancel"));
    expect(cancel).toHaveBeenCalledTimes(2);
  });

  it("blocks key-changed dismissal while unlocking", () => {
    const cancel = vi.fn();
    const bridge = { unlock_with_passphrase: vi.fn().mockReturnValue(new Promise(() => {})) } as unknown as DesktopBridge;
    render(<BrowserUnlockModal bridge={bridge} variant="key-changed" mcpPending={false} focusFallback={{ current: null }} onCancel={cancel} />);
    fireEvent.change(screen.getByLabelText("Vault key phrase"), { target: { value: "phrase" } });
    fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
    expect(screen.getByText("Cancel")).toBeDisabled();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(cancel).not.toHaveBeenCalled();
  });

  it("provides MCP context without dismissing on Escape", () => {
    const { onNotNow } = openModal({}, true);
    expect(screen.getByText(/AI client is waiting/)).toBeInTheDocument();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(onNotNow).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText("Not now"));
    expect(onNotNow).toHaveBeenCalledOnce();
  });

  it("offers remember immediately with an accessible warning", () => {
    openModal();
    const checkbox = screen.getByRole("checkbox", { name: "Remember on this browser" });
    expect(checkbox).toBeEnabled();
    expect(checkbox).not.toBeChecked();
    expect(checkbox).toHaveAccessibleDescription("Anyone who uses this browser profile can open your vault without the key phrase.");
    expect(screen.getByText(/Anyone who uses this browser profile/)).toBeVisible();
    for (const id of ["browser-unlock-modal-remember-loading", "browser-unlock-modal-remember-reason", "browser-unlock-modal-sign-in"]) {
      expect(document.getElementById(id)).toBeNull();
    }
  });

  it("clears the phrase, reports wrong phrase, and allows retry with remember", async () => {
    const unlock = vi.fn().mockRejectedValueOnce({ code: "unlock-failed" }).mockResolvedValueOnce({ remember: "saved" });
    const { onResult } = openModal({ unlock_with_passphrase: unlock });
    const checkbox = await screen.findByLabelText("Remember on this browser");
    expect(checkbox).not.toBeChecked();
    fireEvent.click(checkbox);
    const input = screen.getByLabelText("Vault key phrase") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "private phrase" } });
    expect(input.outerHTML).not.toContain("private phrase");
    fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
    expect(input.value).toBe("");
    expect(await screen.findByText("That Vault key phrase didn't work. Check it and try again.")).toBeVisible();
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input).toHaveAttribute("aria-describedby", "browser-unlock-modal-error");
    expect(document.getElementById("browser-unlock-modal-error")).not.toHaveAttribute("aria-live");
    await waitFor(() => expect(input).toHaveFocus());
    fireEvent.change(input, { target: { value: "another phrase" } });
    fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
    await waitFor(() => expect(onResult).toHaveBeenCalledWith({ remember: "saved" }));
    expect(unlock).toHaveBeenLastCalledWith("another phrase", true);
  });

  it("wraps Shift+Tab from the initial phrase field inside the dialog", () => {
    openModal();
    const input = screen.getByLabelText("Vault key phrase");
    expect(input).toHaveFocus();
    fireEvent.keyDown(document, { key: "Tab", shiftKey: true });
    expect(screen.getByRole("button", { name: "Unlock" })).toHaveFocus();
    expect(screen.getByRole("dialog").contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(document, { key: "Tab" });
    expect(screen.getByRole("heading", { name: "Unlock Peppy" })).toHaveFocus();
  });

  it.each(["busy", "other"])("handles %s rejection", async code => {
    openModal({ unlock_with_passphrase: vi.fn().mockRejectedValue({ code }) });
    fireEvent.change(screen.getByLabelText("Vault key phrase"), { target: { value: "phrase" } });
    fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
    if (code === "busy") {
      await waitFor(() => expect(screen.getByRole("dialog")).toHaveAttribute("aria-busy", "true"));
      expect(screen.getByText("Not now")).toBeEnabled();
    } else {
      expect(await screen.findByText("Peppy couldn't unlock. Try again.")).toBeVisible();
    }
  });

  it("validates empty input without calling unlock", () => {
    const unlock = vi.fn();
    openModal({ unlock_with_passphrase: unlock });
    fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
    expect(screen.getByText("Enter your Vault key phrase.")).toBeVisible();
    expect(unlock).not.toHaveBeenCalled();
  });

  it.each(["busy", "success"])("recovers when %s leaves the other tab locked", async outcome => {
    vi.useFakeTimers();
    try {
      const unlock = outcome === "busy" ? vi.fn().mockRejectedValue({ code: "busy" }) : vi.fn().mockResolvedValue({ remember: "skipped" });
      openModal({ unlock_with_passphrase: unlock });
      fireEvent.change(screen.getByLabelText("Vault key phrase"), { target: { value: "phrase" } });
      await act(async () => { fireEvent.submit(document.getElementById("browser-unlock-modal-form")!); });
      expect(unlock).toHaveBeenCalledWith("phrase", false);
      expect(screen.getByRole("checkbox", { name: "Remember on this browser" })).toBeDisabled();
      if (outcome === "busy") expect(screen.getByText("Another unlock is in progress…")).toBeVisible();
      act(() => vi.advanceTimersByTime(10_000));
      expect(screen.getByText("Peppy couldn't unlock. Try again.")).toBeVisible();
      expect(screen.getByText("Not now")).toBeEnabled();
      expect(screen.getByLabelText("Vault key phrase")).toBeEnabled();
    } finally { vi.useRealTimers(); }
  });

  it("uses the legacy unlock without collecting a phrase and recovers on cancellation", async () => {
    const unlock = vi.fn().mockResolvedValue(undefined);
    openModal({ unlock_with_passphrase: undefined, unlock_sync: unlock });
    expect(screen.queryByLabelText("Vault key phrase")).not.toBeInTheDocument();
    expect(screen.queryByRole("checkbox", { name: "Remember on this browser" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByText("Unlock"));
    await waitFor(() => expect(unlock).toHaveBeenCalledOnce());
    await waitFor(() => expect(screen.getByText("Unlock")).toBeEnabled());
  });

  it("shows a legacy unlock rejection and permits retry", async () => {
    openModal({ unlock_with_passphrase: undefined, unlock_sync: vi.fn().mockRejectedValue(new Error("offline")) });
    fireEvent.click(screen.getByText("Unlock"));
    expect(await screen.findByText("Peppy couldn't unlock. Try again.")).toBeVisible();
    expect(screen.getByText("Unlock")).toBeEnabled();
  });

});
