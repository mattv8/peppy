import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PluginActionRequest, PluginActionResult, PluginSummary } from "@peppy/generated/plugins";
import type { PluginSurfaceCalls } from "../plugin-slots/PluginViewPane";
import { messageActionGroups } from "../plugin-slots/pluginSlots";
import { MessageActions } from "./MessageActions";

afterEach(cleanup);

const notes: PluginSummary = {
  id: "com.example.notes",
  name: "Notes",
  version: "1.0.0",
  state: "enabled",
  permissions: [],
  origins: [],
  contributes: { messageActions: [{ id: "save", title: "Save note" }, { id: "explain", title: "Explain" }] },
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "c".repeat(64),
  source: { kind: "file" },
};

function setup(action: () => Promise<PluginActionResult | { status: "stale" }>) {
  const calls: PluginSurfaceCalls = { render: vi.fn(), action: vi.fn(async (_request: Omit<PluginActionRequest, "locale" | "theme">) => action()), reload: vi.fn(async (_id: string) => notes) };
  const handlers = { onOpenConversation: vi.fn(), onMenuClose: vi.fn(), onClose: vi.fn(), onOpenSettings: vi.fn(), onRemove: vi.fn(), announce: vi.fn() };
  render(<MessageActions groups={messageActionGroups([notes])} plugins={[notes]} messageId="msg-7" conversationId="conv-1" calls={calls} {...handlers} />);
  return { calls, ...handlers };
}

describe("message actions menu", () => {
  it("keeps the menu within the viewport margin when its trigger is near the right edge", () => {
    const width = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 1100 });
    const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({ top: 100, bottom: 132, left: 796, right: 1115, width: 319, height: 32, x: 796, y: 100, toJSON: () => ({}) } as DOMRect);
    const offsetWidth = vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(319);
    setup(async () => ({ status: "ok", result: { kind: "none" } }));
    const menu = screen.getByRole("menu", { name: "More actions" });
    expect(menu).toHaveStyle({ left: "-4px", right: "auto" });
    expect(796 + parseFloat(menu.style.left) + 300).toBeLessThanOrEqual(1100 - 8);
    rect.mockRestore();
    offsetWidth.mockRestore();
    Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
  });

  it("lists each contributing plugin's actions under its name", () => {
    setup(async () => ({ status: "ok", result: { kind: "none" } }));
    const menu = screen.getByRole("menu", { name: "More actions" });
    expect(menu).toHaveAttribute("id", "message-actions-menu");
    expect(screen.getByText("Notes", { selector: "[data-menu-group-label]" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Save note" })).toHaveAttribute("data-message-action", "com.example.notes/save");
    expect(screen.getByRole("menuitem", { name: "Explain" })).toBeInTheDocument();
  });

  it("passes only the clicked message to the plugin", async () => {
    const { calls } = setup(async () => ({ status: "ok", result: { kind: "none" } }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Save note" }));
    await waitFor(() => expect(calls.action).toHaveBeenCalledTimes(1));
    expect(calls.action).toHaveBeenCalledWith({
      pluginId: "com.example.notes",
      surface: { kind: "messageAction", id: "save" },
      conversationId: "conv-1",
      messageId: "msg-7",
    });
  });

  it("shows a running state on the clicked item", async () => {
    let finish: (value: PluginActionResult) => void = () => undefined;
    setup(() => new Promise<PluginActionResult>(resolve => { finish = resolve; }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Save note" }));
    await waitFor(() => expect(screen.getByRole("menuitem", { name: "Save note" })).toHaveAttribute("aria-busy", "true"));
    expect(screen.getByRole("menuitem", { name: "Explain" })).toHaveAttribute("aria-disabled", "true");
    finish({ status: "ok", result: { kind: "none" } });
  });

  it("closes on none and selects the conversation on open", async () => {
    const { onClose, onOpenConversation } = setup(async () => ({ status: "ok", result: { kind: "open", conversationId: "conv-9" } }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Explain" }));
    await waitFor(() => expect(onOpenConversation).toHaveBeenCalledWith("conv-9"));
    expect(onClose).toHaveBeenCalled();
  });

  it("shows a notice in the result panel", async () => {
    setup(async () => ({ status: "ok", result: { kind: "notice", tone: "info", text: "Saved to your notes." } }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Save note" }));
    const panel = await screen.findByRole("dialog", { name: "Save note (Notes)" });
    expect(panel).toHaveTextContent("Saved to your notes.");
    expect(panel).toHaveAttribute("data-message-action-panel", "com.example.notes/save");
  });

  it("shows the stopped frame when the plugin stops", async () => {
    setup(async () => ({ status: "stopped", reason: "timeout" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Explain" }));
    expect(await screen.findByText("Notes stopped")).toBeInTheDocument();
    expect(screen.getByText("It took too long to respond.")).toBeInTheDocument();
  });

  it("closes the menu on Escape", () => {
    const { onMenuClose } = setup(async () => ({ status: "ok", result: { kind: "none" } }));
    fireEvent.keyDown(screen.getByRole("menu", { name: "More actions" }), { key: "Escape" });
    expect(onMenuClose).toHaveBeenCalled();
  });

  it("re-shows the panel after Reload from a stopped state by running the action again", async () => {
    let attempts = 0;
    const { calls } = setup(async () => {
      attempts += 1;
      return attempts === 1 ? { status: "stopped", reason: "timeout" } : { status: "ok", result: { kind: "notice", tone: "info", text: "Back again" } };
    });
    fireEvent.click(screen.getByRole("menuitem", { name: "Explain" }));
    expect(await screen.findByText("It took too long to respond.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    expect(await screen.findByText("Back again")).toBeInTheDocument();
    expect(calls.reload).toHaveBeenCalledWith("com.example.notes");
    expect(screen.getByRole("dialog", { name: "Explain (Notes)" })).toBeInTheDocument();
  });

  it("announces a copy as Copied. through the reaction announcer", async () => {
    const writeText = vi.fn(async () => undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText } });
    const { announce } = setup(async () => ({ status: "ok", result: { kind: "copy", text: "hello" } }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Save note" }));
    expect(await screen.findByText("Copied to the clipboard.")).toBeInTheDocument();
    expect(writeText).toHaveBeenCalledWith("hello");
    expect(announce).toHaveBeenCalledWith("Copied.");
    vi.unstubAllGlobals();
  });

  it("flips the menu above the bar when there is no room below", () => {
    const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({ top: 700, bottom: 2000, left: 0, right: 0, width: 0, height: 0, x: 0, y: 0, toJSON: () => ({}) } as DOMRect);
    const innerHeight = window.innerHeight;
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 800 });
    setup(async () => ({ status: "ok", result: { kind: "none" } }));
    expect(screen.getByRole("menu", { name: "More actions" })).toHaveAttribute("data-placement", "above");
    rect.mockRestore();
    Object.defineProperty(window, "innerHeight", { configurable: true, value: innerHeight });
  });

  it("announces Couldn't copy. and not Copied. when the clipboard write fails", async () => {
    vi.stubGlobal("navigator", { clipboard: { writeText: vi.fn(async () => { throw new Error("denied"); }) } });
    const { announce } = setup(async () => ({ status: "ok", result: { kind: "copy", text: "hello" } }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Save note" }));
    await waitFor(() => expect(announce).toHaveBeenCalledWith("Couldn't copy.", true));
    expect(announce).not.toHaveBeenCalledWith("Copied.");
    expect(screen.queryByRole("dialog")).toBeNull();
    vi.unstubAllGlobals();
  });

  it("announces Copied. only after the clipboard write resolves", async () => {
    let resolveWrite: () => void = () => undefined;
    vi.stubGlobal("navigator", { clipboard: { writeText: vi.fn(() => new Promise<void>(resolve => { resolveWrite = resolve; })) } });
    const { announce } = setup(async () => ({ status: "ok", result: { kind: "copy", text: "hello" } }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Save note" }));
    await waitFor(() => expect(navigator.clipboard.writeText).toHaveBeenCalledWith("hello"));
    expect(announce).not.toHaveBeenCalled();
    await act(async () => resolveWrite());
    await waitFor(() => expect(announce).toHaveBeenCalledWith("Copied."));
    vi.unstubAllGlobals();
  });

  it("measures placement from the bar, so a surface that is already flipped is not moved off screen", () => {
    const innerHeight = window.innerHeight;
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 800 });
    const offsetHeight = vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(200);
    const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      // The bar ends near the bottom; the surface itself, when already placed above, sits high on screen.
      const bottom = this.id === "message-actions-menu" ? 100 : 790;
      return { top: bottom - 40, bottom, left: 0, right: 0, width: 0, height: 40, x: 0, y: bottom - 40, toJSON: () => ({}) } as DOMRect;
    });
    setup(async () => ({ status: "ok", result: { kind: "none" } }));
    expect(screen.getByRole("menu", { name: "More actions" })).toHaveAttribute("data-placement", "above");
    rect.mockRestore();
    offsetHeight.mockRestore();
    Object.defineProperty(window, "innerHeight", { configurable: true, value: innerHeight });
  });
});
