import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PluginSummary } from "@peppy/generated/plugins";
import { ComposerPluginActions } from "./ComposerPluginActions";
import { composerActionEntries } from "./pluginSlots";

afterEach(cleanup);

const tree = { version: 1 as const, root: { type: "button" as const, id: "insert", label: "Insert" } };

const plugin = (id: string, name: string, actions: string[]): PluginSummary => ({
  id,
  name,
  version: "1.0.0",
  state: "enabled",
  permissions: [],
  origins: [],
  contributes: { composerActions: actions.map(action => ({ id: action, title: `${action} text` })) },
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "e".repeat(64),
  source: { kind: "file" },
});

function setup(plugins: PluginSummary[]) {
  const calls = {
    render: vi.fn(async () => ({ status: "ok" as const, tree })),
    action: vi.fn(async () => ({ status: "ok" as const, result: { kind: "insert" as const, text: "Hello " } })),
    reload: vi.fn(async (_id: string) => plugins[0]),
  };
  const handlers = { onInsert: vi.fn(() => true), onAttach: vi.fn(() => true), onOpenConversation: vi.fn(), onOpenSettings: vi.fn(), onRemove: vi.fn() };
  render(<div data-testid="composer"><ComposerPluginActions entries={composerActionEntries(plugins)} plugins={plugins} calls={calls} conversationId="conv-1" draftIdentity={{ slot: "slot-1", draftId: "draft-1" }} {...handlers} /></div>);
  return { calls, ...handlers };
}

describe("composer plugin actions with few actions", () => {
  it("draws one button per action when there are two", () => {
    setup([plugin("com.example.one", "One", ["a", "b"])]);
    expect(screen.getByRole("button", { name: "a text (One)" })).toHaveAttribute("data-composer-action", "com.example.one/a");
    expect(screen.getByRole("button", { name: "b text (One)" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Plugin actions" })).toBeNull();
  });
});

describe("composer plugin actions overflow", () => {
  it("shows one Plugin actions button with a menu when there are three or more", () => {
    setup([plugin("com.example.one", "One", ["a", "b"]), plugin("org.two.tool", "Two", ["c"])]);
    expect(screen.queryByRole("button", { name: "a text (One)" })).toBeNull();
    const trigger = screen.getByRole("button", { name: "Plugin actions" });
    expect(trigger).toHaveAttribute("id", "composer-plugin-actions");
    expect(trigger).toHaveAttribute("aria-haspopup", "menu");
    fireEvent.click(trigger);
    const menu = screen.getByRole("menu", { name: "Plugin actions" });
    expect(menu).toHaveAttribute("id", "composer-plugin-actions-menu");
    expect(screen.getAllByRole("menuitem")).toHaveLength(3);
    expect(screen.getByText("Two", { selector: "[data-menu-group-label]" })).toBeInTheDocument();
  });

  it("opens the popover for the chosen action and closes the menu", async () => {
    setup([plugin("com.example.one", "One", ["a"]), plugin("org.two.tool", "Two", ["c"]), plugin("org.three.tool", "Three", ["d"])]);
    fireEvent.click(screen.getByRole("button", { name: "Plugin actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "c text" }));
    expect(screen.queryByRole("menu")).toBeNull();
    expect(await screen.findByRole("dialog", { name: "c text (Two)" })).toHaveAttribute("data-composer-action-popover", "org.two.tool/c");
  });
});

describe("composer plugin actions results", () => {
  it("inserts through the caller and announces it once in the polite live region", async () => {
    const { onInsert } = setup([plugin("com.example.one", "One", ["a"])]);
    fireEvent.click(screen.getByRole("button", { name: "a text (One)" }));
    fireEvent.click(await screen.findByRole("button", { name: "Insert" }));
    await waitFor(() => expect(onInsert).toHaveBeenCalledWith("Hello ", { slot: "slot-1", draftId: "draft-1" }));
    const announcer = document.getElementById("composer-action-announcer");
    expect(announcer).toHaveAttribute("aria-live", "polite");
    expect(announcer).toHaveTextContent("Added text from a text.");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("focuses the first item when the overflow menu opens, and moves with the arrows, Home and End", () => {
    setup([plugin("com.example.one", "One", ["a", "b"]), plugin("org.two.tool", "Two", ["c"])]);
    const trigger = screen.getByRole("button", { name: "Plugin actions" });
    fireEvent.click(trigger);
    const menu = screen.getByRole("menu", { name: "Plugin actions" });
    expect(screen.getByRole("menuitem", { name: "a text" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "ArrowDown" });
    expect(screen.getByRole("menuitem", { name: "b text" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "ArrowDown" });
    expect(screen.getByRole("menuitem", { name: "c text" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "ArrowDown" });
    expect(screen.getByRole("menuitem", { name: "a text" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "End" });
    expect(screen.getByRole("menuitem", { name: "c text" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "Home" });
    expect(screen.getByRole("menuitem", { name: "a text" })).toHaveFocus();
  });

  it("closes the overflow menu on an outside click, returning focus to the trigger", () => {
    setup([plugin("com.example.one", "One", ["a", "b"]), plugin("org.two.tool", "Two", ["c"])]);
    const trigger = screen.getByRole("button", { name: "Plugin actions" });
    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-controls", "composer-plugin-actions-menu");
    fireEvent.pointerDown(document.body);
    expect(screen.queryByRole("menu")).toBeNull();
    expect(trigger).not.toHaveAttribute("aria-controls");
    expect(trigger).toHaveFocus();
  });

  it("returns focus to the overflow trigger when its popover closes with Escape", async () => {
    setup([plugin("com.example.one", "One", ["a"]), plugin("org.two.tool", "Two", ["c"]), plugin("org.three.tool", "Three", ["d"])]);
    const trigger = screen.getByRole("button", { name: "Plugin actions" });
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole("menuitem", { name: "c text" }));
    await screen.findByRole("dialog", { name: "c text (Two)" });
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(trigger).toHaveFocus();
  });
});

describe("composer popover placement", () => {
  it("aligns the popover with its button and clamps it inside the window", async () => {
    const innerWidth = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 400 });
    setup([plugin("com.example.one", "One", ["a"]), plugin("org.two.tool", "Two", ["c"])]);
    const anchor = document.querySelector<HTMLElement>("[data-composer-action-anchor]")!;
    const box = (left: number) => ({ left, right: left + 28, top: 500, bottom: 528, width: 28, height: 28, x: left, y: 500, toJSON: () => ({}) }) as DOMRect;
    vi.spyOn(anchor, "getBoundingClientRect").mockReturnValue(box(0));
    const trigger = screen.getByRole("button", { name: "a text (One)" });
    vi.spyOn(trigger, "getBoundingClientRect").mockReturnValue(box(100));
    fireEvent.click(trigger);
    const popover = await screen.findByRole("dialog", { name: "a text (One)" });
    expect(screen.getByTestId("composer")).not.toContainElement(popover);
    expect(popover.style.left).toBe("32px");
    expect(popover.style.bottom).toBe(`${window.innerHeight - 500 + 6}px`);
    expect(popover.style.maxHeight).toBe("360px");
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 800 });
    fireEvent.resize(window);
    expect(popover.style.left).toBe("100px");
    Object.defineProperty(window, "innerWidth", { configurable: true, value: innerWidth });
  });

  it.each(["popover", "menu"])("bounds and flips the %s on resize", async kind => {
    setup([plugin("com.example.one", "One", kind === "menu" ? ["a", "b", "c"] : ["a"])]);
    const trigger = screen.getByRole("button", { name: kind === "menu" ? "Plugin actions" : "a text (One)" });
    let top = 250;
    vi.spyOn(trigger, "getBoundingClientRect").mockImplementation(() => ({ left: 100, top, bottom: top + 28 } as DOMRect));
    fireEvent.click(trigger);
    const panel = kind === "menu" ? screen.getByRole("menu") : await screen.findByRole("dialog");
    expect(panel.style.maxHeight).toBe("236px");
    expect(panel.style.bottom).toBe(`${window.innerHeight - 250 + 6}px`);
    top = 100;
    fireEvent.resize(window);
    expect(panel.style.top).toBe("134px");
    expect(panel.style.bottom).toBe("");
    expect(panel.style.maxHeight).toBe(`${Math.min(360, window.innerHeight - 134 - 8)}px`);
  });

  it("places the overflow menu outside the composer and keeps inside clicks open", () => {
    setup([plugin("com.example.one", "One", ["a", "b", "c"])]);
    const trigger = screen.getByRole("button", { name: "Plugin actions" });
    vi.spyOn(trigger, "getBoundingClientRect").mockReturnValue({ left: 100, top: 200 } as DOMRect);
    fireEvent.click(trigger);
    const menu = screen.getByRole("menu");
    expect(screen.getByTestId("composer")).not.toContainElement(menu);
    expect(menu.style.left).toBe("100px");
    expect(menu.style.bottom).toBe(`${window.innerHeight - 200 + 6}px`);
    fireEvent.pointerDown(menu);
    expect(menu).toBeInTheDocument();
    fireEvent.pointerDown(document.body);
    expect(trigger).toHaveFocus();
    expect(screen.queryByRole("menu")).toBeNull();
  });
});
