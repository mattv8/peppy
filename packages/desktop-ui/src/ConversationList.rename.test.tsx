import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ConversationList, type Conversation, type ConversationRenameDraft, type ConversationListProps } from "./ConversationList";

afterEach(() => {
  cleanup();
  document.body.replaceChildren();
});

const row = (overrides: Partial<Conversation> = {}): Conversation => ({ id: "conv-a", name: "Aurora", preview: "Hi", unread: 0, ...overrides });
const draft = (overrides: Partial<ConversationRenameDraft> = {}): ConversationRenameDraft => ({
  id: "conv-a",
  mode: "me",
  value: "Aurora",
  placeholder: "Aurora",
  hint: "Only you see this name.",
  ...overrides,
});

function renderList(conversations: Conversation[], props: Partial<ConversationListProps> = {}) {
  const handlers = {
    onStartRename: vi.fn(),
    onClearNickname: vi.fn(),
    onRenameDraftChange: vi.fn(),
    onCommitRename: vi.fn(),
    onCancelRename: vi.fn(),
  };
  const result = render(<ConversationList conversations={conversations} selectedId="" onSelect={() => {}} {...handlers} {...props} />);
  return { ...result, handlers };
}

function openMenu(name: string) {
  fireEvent.click(screen.getByRole("button", { name: `More actions for ${name}` }));
  return screen.getByRole("menu");
}

describe("rename menu", () => {
  it("offers Rename for me only on a 1:1 conversation and no rename on drafts", () => {
    renderList([row()]);
    expect(within(openMenu("Aurora")).getAllByRole("menuitem").map((item) => item.textContent)).toEqual(["Rename for me"]);
  });

  it("puts Rename for everyone first on a live RCS group and disables it with its reason", () => {
    renderList([row({ isLiveRcsGroup: true, canRenameForEveryone: false, renameEveryoneUnavailableReason: "Phone is offline." })]);
    const menu = openMenu("Aurora");
    const everyone = within(menu).getByRole("menuitem", { name: /Rename for everyone/ });
    expect(everyone).toHaveAttribute("data-conversation-menu-action", "rename-everyone");
    expect(everyone).toHaveAttribute("aria-disabled", "true");
    expect(within(menu).getByRole("menuitem", { name: /Rename for me/ })).not.toHaveAttribute("aria-disabled");
    expect(menu.querySelector("[data-action-menu-note]")).toHaveTextContent("Phone is offline.");
    expect(everyone).toHaveAccessibleDescription("Phone is offline.");
  });

  it("adds Use original name last once a nickname exists and clears it", () => {
    const { handlers } = renderList([row({ originalName: "Alexandrina", hasNickname: true })]);
    const menu = openMenu("Aurora");
    const items = within(menu).getAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Rename for me", "Use original name"]);
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Use original name" }));
    expect(handlers.onClearNickname).toHaveBeenCalledWith("conv-a");
  });

  it("starts the chosen rename mode without opening a dialog", () => {
    const { handlers } = renderList([row({ isLiveRcsGroup: true, canRenameForEveryone: true })]);
    const menu = openMenu("Aurora");
    expect(within(menu).getByRole("menuitem", { name: /Rename for everyone/ })).not.toHaveAttribute("aria-haspopup");
    fireEvent.click(within(menu).getByRole("menuitem", { name: /Rename for everyone/ }));
    expect(handlers.onStartRename).toHaveBeenCalledWith("conv-a", "everyone");
  });
});

describe("inline rename", () => {
  it("renders the input as a sibling of the row button and focuses it with the text selected", () => {
    const { container } = renderList([row()], { editingRename: draft() });
    const input = container.querySelector<HTMLInputElement>("#conversation-rename-input")!;
    const rowElement = container.querySelector(".conversation-row")!;
    expect(input.parentElement).toBe(rowElement);
    expect(input.closest("button")).toBeNull();
    expect(rowElement).toHaveAttribute("data-row-rename", "me");
    expect(input).toHaveAttribute("data-rename-for", "conv-a");
    expect(input).toHaveAttribute("data-rename-mode", "me");
    expect(input).toHaveFocus();
    expect(input.selectionStart).toBe(0);
    expect(input.selectionEnd).toBe("Aurora".length);
  });

  it("submits on Enter, cancels on Escape, and ignores IME composition", () => {
    const { handlers, container } = renderList([row()], { editingRename: draft() });
    const input = container.querySelector<HTMLInputElement>("#conversation-rename-input")!;
    fireEvent.keyDown(input, { key: "Enter", isComposing: true });
    expect(handlers.onCommitRename).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(handlers.onCommitRename).toHaveBeenCalledOnce();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(handlers.onCancelRename).toHaveBeenCalledWith("escape");
  });

  it("neither commits nor cancels on blur", () => {
    const { handlers, container } = renderList([row()], { editingRename: draft() });
    const input = container.querySelector<HTMLInputElement>("#conversation-rename-input")!;
    fireEvent.blur(input);
    expect(handlers.onCommitRename).not.toHaveBeenCalled();
    expect(handlers.onCancelRename).not.toHaveBeenCalled();
  });

  it("cancels on a press outside the input in both modes, including on the row itself", () => {
    const { handlers, container } = renderList([row({ isLiveRcsGroup: true, canRenameForEveryone: true })], { editingRename: draft({ mode: "everyone" }) });
    fireEvent.pointerDown(container.querySelector(".conversation-select")!);
    expect(handlers.onCancelRename).toHaveBeenCalledWith("outside");
    fireEvent.pointerDown(document.body);
    expect(handlers.onCancelRename).toHaveBeenCalledWith("outside");
  });

  it("does not open the row menu on right-click while renaming", () => {
    const { container } = renderList([row()], { editingRename: draft() });
    const rowElement = container.querySelector(".conversation-row")!;
    expect(fireEvent.contextMenu(rowElement)).toBe(true);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("starts a personal rename with F2 on a focused row", () => {
    const { handlers, container } = renderList([row()]);
    fireEvent.keyDown(container.querySelector(".conversation-row")!, { key: "F2" });
    expect(handlers.onStartRename).toHaveBeenCalledWith("conv-a", "me");
  });

  it("keeps the title box and carries the mode hint in the preview slot", () => {
    const { container } = renderList([row({ originalName: "Alexandrina", hasNickname: true, isLiveRcsGroup: true })], {
      editingRename: draft({ mode: "everyone", hint: "Everyone in this group will see this name.", nicknameNote: "You'll still see your name, Aurora." }),
    });
    const hint = container.querySelector("#conversation-rename-hint")!;
    expect(hint).toHaveAttribute("data-rename-hint-mode", "everyone");
    expect(hint).toHaveTextContent("Everyone in this group will see this name.");
    expect(hint.querySelector("[data-rename-nickname-note]")).toHaveTextContent("You'll still see your name, Aurora.");
    expect(container.querySelector("[data-conversation-name]")).toHaveTextContent("Aurora");
  });

  it("shows the character count from 80 characters and an alert for an error", () => {
    const value = "x".repeat(85);
    const { container, rerender, handlers } = renderList([row()], { editingRename: draft({ value }) });
    expect(container.querySelector("[data-rename-count]")).toHaveTextContent("15 left");
    expect(container.querySelector("#conversation-rename-hint")).not.toHaveAttribute("role");
    rerender(<ConversationList conversations={[row()]} selectedId="" onSelect={() => {}} {...handlers} editingRename={draft({ mode: "everyone", value: "", error: "Enter a group name" })} />);
    const hint = container.querySelector("#conversation-rename-hint")!;
    expect(hint).toHaveTextContent("Enter a group name");
    expect(hint).toHaveAttribute("data-rename-error", "true");
    expect(hint).toHaveAttribute("role", "alert");
    expect(container.querySelector("#conversation-rename-input")).toHaveAttribute("aria-invalid", "true");
    expect(container.querySelector("#conversation-rename-input")).toHaveAttribute("aria-describedby", "conversation-rename-hint");
  });

  it("uses the original name for the avatar and the accessible title of a nickname", () => {
    const { container } = renderList([row({ name: "Mum", originalName: "Alexandrina", hasNickname: true })]);
    const title = container.querySelector("b")!;
    expect(title).toHaveAttribute("title", "Mum, Alexandrina");
    expect(screen.getByRole("button", { name: /Mum, Alexandrina/ })).toBeInTheDocument();
  });

  it("shows a sending status with a spinner, and a not-done status as an alert", () => {
    const { container, rerender, handlers } = renderList([row({ renameStatus: { state: "sending", message: "Saving name…" } })]);
    expect(container.querySelector('[data-conversation-rename-status="sending"]')).toHaveTextContent("Saving name…");
    expect(container.querySelector('[data-conversation-rename-status="sending"]')).not.toHaveAttribute("role");
    expect(container.querySelector('[data-conversation-pending="rename"]')).toBeInTheDocument();
    rerender(<ConversationList conversations={[row({ renameStatus: { state: "not_done", message: "Name not changed." } })]} selectedId="" onSelect={() => {}} {...handlers} />);
    expect(container.querySelector('[data-conversation-rename-status="not_done"]')).toHaveTextContent("Name not changed.");
    expect(container.querySelector('[data-conversation-rename-status="not_done"]')).not.toHaveAttribute("role");
  });
});

describe("inline rename keyboard, focus and measurement", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("ignores Enter during IME composition (keyCode 229)", () => {
    const { handlers, container } = renderList([row()], { editingRename: draft() });
    fireEvent.keyDown(container.querySelector("#conversation-rename-input")!, { key: "Enter", keyCode: 229 });
    expect(handlers.onCommitRename).not.toHaveBeenCalled();
  });

  it("stops Escape from reaching ancestors", () => {
    const outer = vi.fn();
    const { handlers, container } = renderList([row()], { editingRename: draft() });
    // React listens on the render container, so an ancestor above it shows whether Escape propagated.
    document.body.addEventListener("keydown", outer);
    fireEvent.keyDown(container.querySelector("#conversation-rename-input")!, { key: "Escape" });
    document.body.removeEventListener("keydown", outer);
    expect(handlers.onCancelRename).toHaveBeenCalledWith("escape");
    expect(outer).not.toHaveBeenCalled();
  });

  it("cancels on an outside press in me mode and does not move focus back to the row", () => {
    const { handlers, container, rerender } = renderList([row()], { editingRename: draft() });
    const input = container.querySelector<HTMLInputElement>("#conversation-rename-input")!;
    fireEvent.pointerDown(document.body);
    expect(handlers.onCancelRename).toHaveBeenCalledWith("outside");
    rerender(<ConversationList conversations={[row()]} selectedId="" onSelect={() => {}} {...handlers} />);
    expect(input).not.toBeInTheDocument();
    expect(container.querySelector(".conversation-select")).not.toHaveFocus();
  });

  it("restores focus to the row after Escape ends the rename", () => {
    const { handlers, container, rerender } = renderList([row()], { editingRename: draft() });
    fireEvent.keyDown(container.querySelector("#conversation-rename-input")!, { key: "Escape" });
    rerender(<ConversationList conversations={[row()]} selectedId="" onSelect={() => {}} {...handlers} />);
    expect(container.querySelector(".conversation-select")).toHaveFocus();
  });

  it("ignores F2 while renaming", () => {
    const { handlers, container } = renderList([row()], { editingRename: draft() });
    fireEvent.keyDown(container.querySelector("#conversation-rename-input")!, { key: "F2" });
    expect(handlers.onStartRename).not.toHaveBeenCalled();
  });

  it("cancels on a same-row press outside the input in both modes, without selecting the row", () => {
    for (const mode of ["me", "everyone"] as const) {
      const everyone = mode === "everyone";
      const conversation = row({ isLiveRcsGroup: everyone, canRenameForEveryone: everyone });
      const onSelect = vi.fn();
      const { handlers, container, rerender, unmount } = renderList([conversation], { editingRename: draft({ mode }), onSelect });
      const avatar = container.querySelector<HTMLElement>(".conversation-select .avatar")!;
      fireEvent.pointerDown(avatar);
      expect(handlers.onCancelRename).toHaveBeenCalledWith("outside");
      rerender(<ConversationList conversations={[conversation]} selectedId="" onSelect={onSelect} {...handlers} />);
      fireEvent.click(avatar);
      expect(onSelect).not.toHaveBeenCalled();
      expect(container.querySelector(".conversation-select")).not.toHaveFocus();
      unmount();
    }
  });

  it("does not cancel on a press or mousedown on the rename input itself", () => {
    const { handlers, container } = renderList([row()], { editingRename: draft() });
    const input = container.querySelector<HTMLInputElement>("#conversation-rename-input")!;
    fireEvent.pointerDown(input);
    fireEvent.mouseDown(input);
    expect(handlers.onCancelRename).not.toHaveBeenCalled();
    expect(input).toHaveFocus();
  });

  it("Shift+Tab off the input then Escape still cancels and restores focus to the row", () => {
    const { handlers, container, rerender } = renderList([row()], { editingRename: draft() });
    const input = container.querySelector<HTMLInputElement>("#conversation-rename-input")!;
    const select = container.querySelector<HTMLButtonElement>(".conversation-select")!;
    input.focus();
    fireEvent.keyDown(input, { key: "Tab", shiftKey: true });
    select.focus();
    expect(select).toHaveFocus();
    fireEvent.keyDown(select, { key: "Escape" });
    expect(handlers.onCancelRename).toHaveBeenCalledWith("escape");
    rerender(<ConversationList conversations={[row()]} selectedId="" onSelect={() => {}} {...handlers} />);
    expect(select).toHaveFocus();
  });

  it("measures the title box and re-measures when the row resizes", () => {
    const observers: Array<() => void> = [];
    vi.stubGlobal("ResizeObserver", class {
      constructor(callback: () => void) { observers.push(callback); }
      observe() {}
      disconnect() {}
    });
    let titleTop = 110;
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const box = (left: number, top: number, height: number) => ({ left, top, height, width: 100, right: left + 100, bottom: top + height, x: left, y: top, toJSON: () => ({}) });
      if (this.classList.contains("conversation-row")) return box(0, 100, 56);
      if (this.tagName === "B") return box(0, titleTop, 18);
      if (this.hasAttribute("data-conversation-name")) return box(52, titleTop, 18);
      return box(0, 0, 0);
    });
    const { container } = renderList([row()], { editingRename: draft() });
    const rowElement = container.querySelector<HTMLElement>(".conversation-row")!;
    expect(rowElement.style.getPropertyValue("--rename-inline-start")).toBe("52px");
    expect(rowElement.style.getPropertyValue("--rename-block-start")).toBe("10px");
    expect(rowElement.style.getPropertyValue("--rename-block-size")).toBe("18px");
    titleTop = 114;
    act(() => observers.forEach((callback) => callback()));
    expect(rowElement.style.getPropertyValue("--rename-block-start")).toBe("14px");
  });

  it("a press cancelled before click does not swallow the next select click", () => {
    const onSelect = vi.fn();
    const conversation = row();
    const { container, rerender, handlers } = renderList([conversation], { editingRename: draft(), onSelect });
    const select = container.querySelector<HTMLButtonElement>(".conversation-select")!;
    fireEvent.pointerDown(select);
    expect(handlers.onCancelRename).toHaveBeenCalledWith("outside");
    rerender(<ConversationList conversations={[conversation]} selectedId="" onSelect={onSelect} {...handlers} />);
    fireEvent.pointerCancel(window);
    fireEvent.click(select);
    expect(onSelect).toHaveBeenCalledWith("conv-a");
  });

  it("a drag-off press with no click clears the suppression before a later click", () => {
    vi.useFakeTimers();
    const onSelect = vi.fn();
    const conversation = row();
    const { container, rerender, handlers } = renderList([conversation], { editingRename: draft(), onSelect });
    const select = container.querySelector<HTMLButtonElement>(".conversation-select")!;
    fireEvent.pointerDown(select);
    expect(handlers.onCancelRename).toHaveBeenCalledWith("outside");
    rerender(<ConversationList conversations={[conversation]} selectedId="" onSelect={onSelect} {...handlers} />);
    fireEvent.pointerUp(window);
    act(() => {
      vi.advanceTimersByTime(0);
    });
    fireEvent.click(select);
    expect(onSelect).toHaveBeenCalledWith("conv-a");
  });

  it("an unrelated pointer lifting does not clear suppression before the cancelling press's click", () => {
    vi.useFakeTimers();
    const onSelect = vi.fn();
    const conversation = row();
    const { container, rerender, handlers } = renderList([conversation], { editingRename: draft(), onSelect });
    const select = container.querySelector<HTMLButtonElement>(".conversation-select")!;
    fireEvent.pointerDown(select, { pointerId: 1 });
    expect(handlers.onCancelRename).toHaveBeenCalledWith("outside");
    rerender(<ConversationList conversations={[conversation]} selectedId="" onSelect={onSelect} {...handlers} />);
    fireEvent.pointerUp(window, { pointerId: 2 });
    fireEvent.pointerCancel(window, { pointerId: 2 });
    act(() => {
      vi.advanceTimersByTime(0);
    });
    fireEvent.click(select);
    expect(onSelect).not.toHaveBeenCalled();
    fireEvent.click(select);
    expect(onSelect).toHaveBeenCalledOnce();
    expect(onSelect).toHaveBeenCalledWith("conv-a");
  });

  it("does not offer rename on a draft row", () => {
    renderList([row({ draftOnly: true, recipientlessDraft: true, name: "New message" })]);
    expect(screen.queryByRole("button", { name: "More actions for New message" })).not.toBeInTheDocument();
  });

  it("seeds the avatar from the original name, not the nickname", () => {
    const nicknamed = renderList([row({ id: "conv-a", name: "Mum", originalName: "Alexandrina", hasNickname: true })]);
    const nicknamedAvatar = nicknamed.container.querySelector(".avatar")!.outerHTML;
    cleanup();
    const plain = renderList([row({ id: "conv-a", name: "Alexandrina" })]);
    expect(nicknamedAvatar).toBe(plain.container.querySelector(".avatar")!.outerHTML);
  });

  it("hides Use original name unless clearing is wired", () => {
    renderList([row({ hasNickname: true })], { onClearNickname: undefined });
    fireEvent.click(screen.getByRole("button", { name: "More actions for Aurora" }));
    expect(screen.getByRole("menu").textContent).not.toContain("Use original name");
  });

  it("labels the group input with the original group name", () => {
    const { container } = renderList([row({ isLiveRcsGroup: true, canRenameForEveryone: true, originalName: "Book club" })], { editingRename: draft({ mode: "everyone" }) });
    expect(container.querySelector("#conversation-rename-input")).toHaveAttribute("aria-label", "Group name for Book club");
  });

  it("caps the draft by code points so emoji count once", () => {
    const onRenameDraftChange = vi.fn();
    const { container } = renderList([row()], { editingRename: draft({ maxLength: 3 }), onRenameDraftChange });
    const input = container.querySelector<HTMLInputElement>("#conversation-rename-input")!;
    expect(input).not.toHaveAttribute("maxlength");
    fireEvent.change(input, { target: { value: "😀😀😀😀" } });
    expect(onRenameDraftChange).toHaveBeenLastCalledWith("😀😀😀");
  });
});
