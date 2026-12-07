import "@testing-library/jest-dom/vitest";
import { createRef } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MessageView, ReactionRoute } from "@peppy/desktop-ui/bridge-contracts";
import { MessageReactionLayer, type MessagePluginActions } from "./ReactionLayer";
import { ReactionCapture, type ReactionCaptureProps } from "./ReactionCapture";
import type { ReactionTarget, ReactionTargetControls } from "./useReactionTarget";

// jsdom lays out nothing, so every rect is zero and the real placement would hide the bar.
const mockedPlacement = vi.hoisted(() => ({ left: 16 }));
vi.mock("./placement", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./placement")>()),
  placeReactionBar: () => ({ left: mockedPlacement.left, top: 16, placement: "above" as const }),
}));

let list: HTMLElement;

beforeEach(() => {
  list = document.createElement("div");
  list.id = "message-list";
  const article = document.createElement("article");
  article.className = "message-bubble";
  article.dataset.messageId = "m1";
  list.append(article);
  document.body.append(list);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  list.remove();
  mockedPlacement.left = 16;
});

function messageView(overrides: Partial<MessageView>): MessageView {
  return { id: "m1", sender: "other", transport: "rcs", reactable: "native", ...overrides } as MessageView;
}

describe("reaction bar viewport placement", () => {
  it.each([false, true])("keeps the bar inside the window with plugin actions: %s", (withActions) => {
    const originalWidth = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 1100 });
    mockedPlacement.left = 796;
    const width = withActions ? 320 : 290;
    const offsetWidth = vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(width);
    const pluginActions: MessagePluginActions = {
      plugins: [{ id: "notes", name: "Notes", version: "1", state: "enabled", permissions: [], origins: [], contributes: { messageActions: [{ id: "save", title: "Save" }] }, installedAt: "", updatedAt: "", treeHash: "", source: { kind: "file" } }],
      calls: { render: vi.fn(), reload: vi.fn(), action: vi.fn() },
      onOpenConversation: vi.fn(), onOpenSettings: vi.fn(), onRemove: vi.fn(),
    };
    const { bar } = renderBar({ pluginActions: withActions ? pluginActions : undefined });
    const left = parseFloat(bar.parentElement!.style.left);
    expect(left).toBeGreaterThanOrEqual(8);
    expect(left + width).toBeLessThanOrEqual(1092);
    offsetWidth.mockRestore();
    Object.defineProperty(window, "innerWidth", { configurable: true, value: originalWidth });
  });
});

function controls(target: ReactionTarget): ReactionTargetControls {
  return { target, selecting: false, reveal: vi.fn(), close: vi.fn(), keepOpen: vi.fn(), scheduleClose: vi.fn(), restoreFocus: vi.fn() };
}

type BarOptions = {
  route?: ReactionRoute;
  sender?: "self" | "other";
  writesPaused?: boolean;
  origin?: ReactionTarget["origin"];
  selected?: string;
  listWidth?: number;
  canReply?: boolean;
  pluginActions?: MessagePluginActions;
};

function renderBar({ route = "native", sender = "other", writesPaused = false, origin = "pointer", selected, listWidth = 771, canReply = true, pluginActions }: BarOptions = {}) {
  // The bar sizes itself from the list's width, so the list reports one.
  list.getBoundingClientRect = () => ({ top: 0, bottom: 800, left: 0, right: listWidth, width: listWidth, height: 800, x: 0, y: 0, toJSON() {} });
  const message = messageView({
    reactable: route,
    sender,
    reactions: selected ? [{ emoji: selected, actors: [{ self: true }] }] : undefined,
  } as Partial<MessageView>);
  const article = list.querySelector<HTMLElement>("article")!;
  const reaction = controls({ messageId: "m1", article, origin });
  const onReply = vi.fn();
  const onSubmit = vi.fn(async () => undefined);
  render(<MessageReactionLayer
    reaction={reaction}
    barRef={createRef<HTMLDivElement>()}
    messages={new Map([["m1", message]])}
    routeOffline={false}
    writesPaused={writesPaused}
    nameOf={() => "Alex"}
    announce={vi.fn()}
    isInFlight={() => false}
    onSubmit={onSubmit}
    onReply={onReply}
    canReply={canReply}
    pluginActions={pluginActions}
  />);
  return { reaction, onReply, onSubmit, bar: document.getElementById("message-reaction-bar")! };
}

describe("message action result", () => {
  it.each(["Escape", "Close"])("hides the toolbar and returns focus to the message on %s", async (dismiss) => {
    const article = list.querySelector<HTMLElement>("article")!;
    article.tabIndex = 0;
    const reactionActions: MessagePluginActions = {
      plugins: [{ id: "notes", name: "Notes", version: "1", state: "enabled", permissions: [], origins: [], contributes: { messageActions: [{ id: "save", title: "Save" }] }, installedAt: "", updatedAt: "", treeHash: "", source: { kind: "file" } }],
      calls: { render: vi.fn(), reload: vi.fn(), action: vi.fn().mockResolvedValue({ status: "stopped", reason: "timeout" }) },
      onOpenConversation: vi.fn(), onOpenSettings: vi.fn(), onRemove: vi.fn(),
    };
    const { reaction, bar } = renderBar({ pluginActions: reactionActions });
    vi.mocked(reaction.restoreFocus).mockImplementation(node => node.focus());
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Save" }));
    const panel = await screen.findByRole("dialog", { name: "Save (Notes)" });
    expect(bar).not.toContainElement(panel);
    expect(bar).not.toBeVisible();
    const reload = screen.getByRole("button", { name: "Reload" });
    expect(reload).toHaveClass("secondary-button");
    expect(reload.matches("#message-reaction-bar > button")).toBe(false);
    if (dismiss === "Escape") fireEvent.keyDown(panel, { key: "Escape" });
    else fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(reaction.restoreFocus).toHaveBeenCalledWith(article);
    expect(article).toHaveFocus();
  });
});

describe("reaction bar on a network message", () => {
  it("keeps Reply and drops the emoji picks", () => {
    const message = { id: "m1", sender: "other", network: "whatsapp" } as MessageView;
    list.getBoundingClientRect = () => ({ top: 0, bottom: 800, left: 0, right: 771, width: 771, height: 800, x: 0, y: 0, toJSON() {} });
    const reaction = controls({ messageId: "m1", article: list.querySelector<HTMLElement>("article")!, origin: "pointer" });
    render(<MessageReactionLayer reaction={reaction} barRef={createRef<HTMLDivElement>()} messages={new Map([["m1", message]])} routeOffline={false} nameOf={() => "Alex"} announce={vi.fn()} isInFlight={() => false} onSubmit={vi.fn(async () => undefined)} onReply={vi.fn()} canReply />);
    const bar = document.getElementById("message-reaction-bar")!;
    expect(bar.querySelector("[data-reaction-reply]")).toHaveAccessibleName("Reply to Alex");
    expect(bar.querySelector("[data-reaction-quick]")).toBeNull();
    expect(bar.querySelector("[data-reaction-more]")).toBeNull();
  });
});

describe("reaction bar Reply", () => {
  it("puts Reply first, then the divider and the quick emoji, on the native route", () => {
    const { bar } = renderBar();
    const [first, second, third] = Array.from(bar.children);
    expect(first).toHaveAttribute("data-reaction-reply");
    expect(first).toHaveAccessibleName("Reply to Alex");
    expect(first).toHaveTextContent("Reply");
    expect(second).toHaveAttribute("data-reaction-divider");
    expect(third).toHaveAttribute("data-reaction-quick", "thumbs-up");
    expect(bar.querySelector("[data-reaction-route-label]")).toBeNull();
  });

  it("puts Reply first, then the divider and the quick emoji, with no Text tag on the text route", () => {
    const { bar } = renderBar({ route: "text" });
    const [first, second, third] = Array.from(bar.children);
    expect(first).toHaveAttribute("data-reaction-reply");
    expect(second).toHaveAttribute("data-reaction-divider");
    expect(third).toHaveAttribute("data-reaction-quick", "thumbs-up");
    expect(bar.querySelector("[data-reaction-route-label]")).toBeNull();
  });

  it("names Reply for your own message", () => {
    renderBar({ sender: "self" });
    expect(screen.getByRole("button", { name: "Reply to your message" })).toHaveAttribute("data-reaction-reply");
  });

  it("labels the toolbar as reply or react, for each route and sender", () => {
    renderBar();
    expect(screen.getByRole("toolbar")).toHaveAttribute("aria-label", "Reply or react to message from Alex");
  });

  it("labels the toolbar for your own message and for the text route", () => {
    const { bar } = renderBar({ sender: "self" });
    expect(bar).toHaveAttribute("aria-label", "Reply or react to your message");
    bar.remove();
    cleanup();
    renderBar({ route: "text" });
    expect(screen.getByRole("toolbar")).toHaveAttribute("aria-label", "Reply or react with a text message");
  });

  it("labels the toolbar as react only when the conversation cannot take a reply", () => {
    renderBar({ canReply: false });
    expect(screen.getByRole("toolbar")).toHaveAttribute("aria-label", "React to message from Alex");
    cleanup();
    renderBar({ canReply: false, sender: "self" });
    expect(screen.getByRole("toolbar")).toHaveAttribute("aria-label", "React to your message");
    cleanup();
    renderBar({ canReply: false, route: "text" });
    expect(screen.getByRole("toolbar")).toHaveAttribute("aria-label", "React with a text message");
  });

  it("labels the toolbar as react only while the emoji capture field is open", () => {
    renderBar();
    fireEvent.click(screen.getByRole("button", { name: "More emoji" }));
    expect(screen.getByRole("toolbar")).toHaveAttribute("aria-label", "React to message from Alex");
  });

  it("shows the text-route disclosure in the capture bar when More emoji opens", () => {
    renderBar({ route: "text" });
    fireEvent.click(screen.getByRole("button", { name: "More emoji" }));
    expect(document.getElementById("message-reaction-capture-hint")).toHaveTextContent("Sends as a text message.");
  });

  it("keeps the Reply label visible when the list has room", () => {
    const { bar } = renderBar({ listWidth: 771 });
    expect(bar).not.toHaveAttribute("data-reply-compact");
    expect(screen.getByRole("button", { name: "Reply to Alex" })).toHaveTextContent("Reply");
  });

  it("shows Reply as an icon with its accessible name when the list is too narrow for the label", () => {
    const { bar } = renderBar({ route: "text", listWidth: 200 });
    const reply = screen.getByRole("button", { name: "Reply to Alex" });
    expect(bar).toHaveAttribute("data-reply-compact");
    expect(reply).not.toHaveTextContent("Reply");
    expect(reply).toHaveAttribute("title", "Reply");
  });

  it("leaves Reply and its divider out when the conversation is read-only", () => {
    const { bar } = renderBar({ canReply: false });
    const [first, second] = Array.from(bar.children);
    expect(bar.querySelector("[data-reaction-reply]")).toBeNull();
    expect(first).toHaveAttribute("data-reaction-quick", "thumbs-up");
    expect(second).not.toHaveAttribute("data-reaction-divider");
    expect(first).toHaveAttribute("tabindex", "0");
  });

  it("keyboard open focuses the first emoji when Reply is left out", () => {
    renderBar({ origin: "keyboard", canReply: false });
    expect(document.querySelector('[data-reaction-quick="thumbs-up"]')).toHaveFocus();
  });

  it("starts the tab stop on Reply and moves through it with the arrow keys and Home and End", () => {
    renderBar();
    const reply = screen.getByRole("button", { name: "Reply to Alex" });
    const thumbs = document.querySelector<HTMLElement>('[data-reaction-quick="thumbs-up"]')!;
    expect(reply).toHaveAttribute("tabindex", "0");
    expect(thumbs).toHaveAttribute("tabindex", "-1");

    reply.focus();
    fireEvent.keyDown(reply, { key: "ArrowRight" });
    expect(thumbs).toHaveFocus();
    expect(thumbs).toHaveAttribute("tabindex", "0");

    fireEvent.keyDown(thumbs, { key: "Home" });
    expect(reply).toHaveFocus();

    fireEvent.keyDown(reply, { key: "End" });
    expect(document.querySelector("[data-reaction-more]")).toHaveFocus();
  });

  it("keyboard open focuses Reply when no emoji is selected", () => {
    renderBar({ origin: "keyboard" });
    expect(screen.getByRole("button", { name: "Reply to Alex" })).toHaveFocus();
  });

  it("keyboard open focuses the selected emoji instead of Reply", () => {
    renderBar({ origin: "keyboard", selected: "😂" });
    expect(document.querySelector('[data-reaction-quick="laughing"]')).toHaveFocus();
    expect(screen.getByRole("button", { name: "Reply to Alex" })).toHaveAttribute("tabindex", "-1");
  });

  it.each(["native", "text"] as const)("calls onReply, then closes the bar, on the %s route", (route) => {
    const { reaction, onReply, onSubmit } = renderBar({ route });
    fireEvent.click(screen.getByRole("button", { name: "Reply to Alex" }));
    expect(onReply).toHaveBeenCalledTimes(1);
    expect(onReply).toHaveBeenCalledWith(expect.objectContaining({ id: "m1" }));
    expect(reaction.close).toHaveBeenCalled();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("blocks Reply while writes are paused", () => {
    const { reaction, onReply } = renderBar({ writesPaused: true });
    const reply = screen.getByRole("button", { name: "Reply to Alex" });
    expect(reply).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(reply);
    expect(onReply).not.toHaveBeenCalled();
    expect(reaction.close).not.toHaveBeenCalled();
  });
});

describe("emoji capture help text", () => {
  function renderCapture(props: Partial<ReactionCaptureProps> = {}) {
    return render(<ReactionCapture route="text" platform="macos" coarse={false} onCommit={vi.fn()} onBack={vi.fn()} announce={vi.fn()} {...props} />);
  }

  it("keeps the routine help visually hidden but described by the field", () => {
    renderCapture();
    const hint = document.getElementById("message-reaction-capture-hint")!;
    const input = screen.getByRole("textbox", { name: "Emoji reaction" });
    expect(hint).toHaveClass("sr-only");
    expect(hint).toHaveTextContent("Sends as a text message.");
    expect(input.getAttribute("aria-describedby")).toBe("message-reaction-capture-hint");
    expect(document.getElementById("message-reaction-capture-error")).toBeNull();
  });

  it("shows invalid feedback visibly while the SMS disclosure stays hidden and described", () => {
    const announce = vi.fn();
    renderCapture({ announce });
    const input = screen.getByRole("textbox", { name: "Emoji reaction" });
    fireEvent.input(input, { target: { value: "text" } });
    const error = document.getElementById("message-reaction-capture-error")!;
    const hint = document.getElementById("message-reaction-capture-hint")!;
    expect(error).toHaveTextContent("Pick an emoji, not text.");
    expect(error).not.toHaveClass("sr-only");
    expect(hint).toHaveClass("sr-only");
    expect(hint).toHaveTextContent("Sends as a text message.");
    expect(error).not.toHaveTextContent("Sends as a text message.");
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input.getAttribute("aria-describedby")?.split(" ")).toEqual(["message-reaction-capture-error", "message-reaction-capture-hint"]);
    expect(announce).toHaveBeenCalledWith("Pick an emoji, not text.");
  });

  it("shows native picker launch recovery visibly when the panel fails to open", async () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => { frames.push(callback); return frames.length; });
    vi.stubGlobal("cancelAnimationFrame", vi.fn());
    const openPicker = vi.fn(() => Promise.reject(new Error("no panel")));
    renderCapture({ openPicker, platform: "linux" });
    frames.forEach((callback) => callback(0));
    await vi.waitFor(() => expect(document.getElementById("message-reaction-capture-error")).toHaveTextContent("Couldn't open the emoji panel."));
    const error = document.getElementById("message-reaction-capture-error")!;
    expect(error).not.toHaveClass("sr-only");
    expect(error).toHaveAttribute("data-reaction-capture-hint", "failed");
  });

  it("states the launch recovery once in the field description and once in the DOM, keeping the SMS disclosure", async () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => { frames.push(callback); return frames.length; });
    vi.stubGlobal("cancelAnimationFrame", vi.fn());
    const recovery = "Couldn't open the emoji panel.";
    renderCapture({ openPicker: vi.fn(() => Promise.reject(new Error("no panel"))), platform: "linux", route: "text" });
    frames.forEach((callback) => callback(0));
    await vi.waitFor(() => expect(document.getElementById("message-reaction-capture-error")).toHaveTextContent(recovery));
    const input = screen.getByRole("textbox", { name: "Emoji reaction" });
    const description = input.getAttribute("aria-describedby")!.split(" ").map((id) => document.getElementById(id)?.textContent ?? "").join(" ");
    expect(description.split(recovery)).toHaveLength(2);
    expect(description).toContain("Sends as a text message.");
    expect(document.body.textContent!.split(recovery)).toHaveLength(2);
  });
});
