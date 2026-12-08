import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { Archive, Pin, PinOff, ShieldAlert } from "lucide-react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ConversationRowMenu, conversationRowMenuPosition, type ConversationRowMenuEntry, type ConversationRowMenuItem, type ConversationRowMenuProps } from "./ConversationRowMenu";

const PAUSED = "Paused while Peppy updates your messages.";
const entries: ConversationRowMenuEntry[] = [
  { action: "pin", label: "Pin", Icon: Pin, opensDialog: false },
  "separator",
  { action: "archive", label: "Archive…", Icon: Archive, opensDialog: true },
  { action: "spam", label: "Mark as spam…", Icon: ShieldAlert, opensDialog: true },
];

afterEach(() => {
  cleanup();
  document.body.replaceChildren();
  vi.restoreAllMocks();
});

function renderMenu(overrides: Partial<ConversationRowMenuProps> = {}) {
  const trigger = overrides.trigger ?? document.body.appendChild(document.createElement("button"));
  const onSelect = vi.fn();
  const onDismiss = vi.fn();
  render(<ConversationRowMenu conversationId="conv-a" conversationName="Aurora" entries={entries} anchor={{ kind: "point", x: 20, y: 30 }} trigger={trigger} onSelect={onSelect} onDismiss={onDismiss} {...overrides} />);
  return { trigger, onSelect, onDismiss, menu: screen.getByRole("menu", { name: "Actions for Aurora" }) };
}

describe("ConversationRowMenu", () => {
  it("keeps focus on an item whose action changes in place", () => {
    const trigger = document.body.appendChild(document.createElement("button"));
    const anchor = { kind: "point" as const, x: 20, y: 30 };
    const pin: ConversationRowMenuItem = { action: "pin", label: "Pin", Icon: Pin, opensDialog: false, slot: "pin" };
    const unpin: ConversationRowMenuItem = { action: "unpin", label: "Unpin", Icon: PinOff, opensDialog: false, slot: "pin" };
    const props = { conversationId: "conv-a", conversationName: "Aurora", anchor, trigger, onSelect: vi.fn(), onDismiss: vi.fn() };
    const { rerender } = render(<ConversationRowMenu {...props} entries={[pin]} />);
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
    rerender(<ConversationRowMenu {...props} entries={[unpin]} />);
    expect(screen.getByRole("menuitem", { name: "Unpin" })).toHaveFocus();
  });

  it("asks for no focus ring only when the menu opens at the pointer", () => {
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    const trigger = document.body.appendChild(document.createElement("button"));
    const props = { conversationId: "conv-a", conversationName: "Aurora", entries, trigger, onSelect: vi.fn(), onDismiss: vi.fn() };
    const { rerender } = render(<ConversationRowMenu {...props} anchor={{ kind: "point", x: 20, y: 30 }} />);
    expect(focus).toHaveBeenCalledWith({ preventScroll: true, focusVisible: false });
    rerender(<ConversationRowMenu {...props} anchor={{ kind: "button", element: trigger }} />);
    expect(focus).toHaveBeenCalledWith({ preventScroll: true, focusVisible: true });
  });

  it("lists items in order with separators and dialog hints, and focuses the first item", () => {
    const { menu } = renderMenu();
    expect(within(menu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual(["Pin", "Archive…", "Mark as spam…"]);
    expect(within(menu).getAllByRole("separator")).toHaveLength(1);
    expect(menu).toHaveAttribute("id", "conversation-row-menu");
    expect(menu).toHaveAttribute("data-conversation-menu-for", "conv-a");
    expect(screen.getByRole("menuitem", { name: "Archive…" })).toHaveAttribute("aria-haspopup", "dialog");
    expect(screen.getByRole("menuitem", { name: "Pin" })).not.toHaveAttribute("aria-haspopup");
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveAttribute("data-conversation-menu-action", "pin");
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
  });

  it("focuses the last item when asked", () => {
    renderMenu({ focusLast: true });
    expect(screen.getByRole("menuitem", { name: "Mark as spam…" })).toHaveFocus();
  });

  it("moves with the arrow keys, Home and End, wrapping at both ends", () => {
    renderMenu();
    const pin = screen.getByRole("menuitem", { name: "Pin" });
    const spam = screen.getByRole("menuitem", { name: "Mark as spam…" });
    fireEvent.keyDown(pin, { key: "ArrowUp" });
    expect(spam).toHaveFocus();
    fireEvent.keyDown(spam, { key: "ArrowDown" });
    expect(pin).toHaveFocus();
    fireEvent.keyDown(pin, { key: "End" });
    expect(spam).toHaveFocus();
    fireEvent.keyDown(spam, { key: "Home" });
    expect(pin).toHaveFocus();
  });

  it("reports a choice, Escape, Tab and outside presses, but not presses on its trigger", () => {
    const { trigger, onSelect, onDismiss } = renderMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "Archive…" }));
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(entries[2]);
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Pin" }), { key: "Escape" });
    expect(onDismiss).toHaveBeenLastCalledWith("escape");
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Pin" }), { key: "Tab" });
    expect(onDismiss).toHaveBeenLastCalledWith("tab");
    fireEvent.pointerDown(trigger);
    fireEvent.pointerDown(screen.getByRole("menuitem", { name: "Pin" }));
    expect(onDismiss).toHaveBeenCalledTimes(2);
    fireEvent.pointerDown(document.body);
    expect(onDismiss).toHaveBeenLastCalledWith("outside");
  });

  it.each([
    ["scroll", () => fireEvent.scroll(document.body)],
    ["resize", () => fireEvent(window, new Event("resize"))],
    ["blur", () => fireEvent(window, new Event("blur"))],
  ])("dismisses on %s", (_name, dispatch) => {
    const { onDismiss } = renderMenu();
    dispatch();
    expect(onDismiss).toHaveBeenCalledWith("outside");
  });

  it("shows why items are unavailable and ignores choices", () => {
    const { onSelect } = renderMenu({ unavailableReason: PAUSED });
    expect(document.getElementById("conversation-row-menu-note")).toHaveTextContent(PAUSED);
    for (const item of screen.getAllByRole("menuitem")) {
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveAccessibleDescription(PAUSED);
    }
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
    fireEvent.click(screen.getByRole("menuitem", { name: "Pin" }));
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("blocks the native context menu inside the menu", () => {
    const { menu } = renderMenu();
    expect(fireEvent.contextMenu(menu)).toBe(false);
  });

  it("portals into the trigger's theme shell", () => {
    const shell = document.body.appendChild(document.createElement("div"));
    shell.className = "theme-light";
    const trigger = shell.appendChild(document.createElement("button"));
    const { menu } = renderMenu({ trigger });
    expect(shell).toContainElement(menu);
  });
});

describe("conversationRowMenuPosition", () => {
  const original = { width: window.innerWidth, height: window.innerHeight };
  const viewport = (width: number, height: number) => {
    Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
    Object.defineProperty(window, "innerHeight", { configurable: true, value: height });
  };
  const button = (rect: { left: number; top: number; right: number; bottom: number }) =>
    ({ getBoundingClientRect: () => ({ ...rect, x: rect.left, y: rect.top, width: rect.right - rect.left, height: rect.bottom - rect.top, toJSON: () => rect }) }) as unknown as HTMLElement;
  afterEach(() => viewport(original.width, original.height));

  it("re-clamps when the note changes the menu's size, without moving focus", () => {
    viewport(800, 600);
    const height = vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(103);
    vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(180);
    const trigger = document.body.appendChild(document.createElement("button"));
    const anchor = { kind: "point" as const, x: 100, y: 480 };
    const props = { conversationId: "conv-a", conversationName: "Aurora", entries, anchor, trigger, onSelect: vi.fn(), onDismiss: vi.fn() };
    const { rerender } = render(<ConversationRowMenu {...props} />);
    expect(screen.getByRole("menu").style.top).toBe("480px");
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Pin" }), { key: "ArrowDown" });
    expect(screen.getByRole("menuitem", { name: "Archive…" })).toHaveFocus();
    height.mockReturnValue(138);
    rerender(<ConversationRowMenu {...props} unavailableReason={PAUSED} />);
    expect(screen.getByRole("menu").style.top).toBe("342px");
    expect(screen.getByRole("menuitem", { name: "Archive…" })).toHaveFocus();
  });

  it("opens at the pointer when it fits", () => {
    viewport(800, 600);
    expect(conversationRowMenuPosition({ kind: "point", x: 120, y: 136 }, 180, 103)).toEqual({ left: 120, top: 136 });
  });

  it("flips left and up at the pointer, then keeps an 8px margin", () => {
    viewport(800, 600);
    expect(conversationRowMenuPosition({ kind: "point", x: 700, y: 550 }, 180, 103)).toEqual({ left: 520, top: 447 });
    expect(conversationRowMenuPosition({ kind: "point", x: 100, y: 2 }, 180, 103)).toEqual({ left: 100, top: 8 });
  });

  it("opens right-aligned 4px under the ⋯ and flips above it near the bottom", () => {
    viewport(800, 600);
    expect(conversationRowMenuPosition({ kind: "button", element: button({ left: 215, top: 50, right: 243, bottom: 78 }) }, 180, 103)).toEqual({ left: 63, top: 82 });
    viewport(390, 340);
    expect(conversationRowMenuPosition({ kind: "button", element: button({ left: 298, top: 283, right: 342, bottom: 327 }) }, 180, 151)).toEqual({ left: 162, top: 128 });
  });
});
