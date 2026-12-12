import "./styles.css";
import "@testing-library/jest-dom/vitest";
import type { ComponentProps } from "react";
import type { NavigationExtraItem } from "./index";
import { createRef, useState } from "react";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  AppTitlebar,
  Composer,
  mapSelectionThroughEdit,
  installOverlayScrollbars,
  isRecipientPosition,
  NavButtons,
  Panel,
  RecipientPanel,
  RecipientChipInput,
  ResizeHandle,
  StatusPopover,
  ConnectionDot,
  ConversationList,
  UPDATE_PAUSED_DESCRIPTION,
  isPopoutMode,
} from "./index";

const people = [{ id: "conv-a", name: "Aurora", preview: "Hi", unread: 0 }];

function _assertNavigationExtraIdStrict() {
  // @ts-expect-error extra rail items need a plugin: id
  const id: NavigationExtraItem["id"] = "example";
  return id;
}

it("navigates to an extra rail item between notifications and settings", () => {
  const onView = vi.fn();
  render(<Panel activeView="conversations" onView={onView} extraItems={[{ id: "plugin:example/view", label: "Example", icon: "E" }]} />);
  const buttons = within(screen.getByRole("navigation")).getAllByRole("button");
  expect(buttons.map(button => button.getAttribute("data-rail-item"))).toEqual([
    "conversations", "contacts", "notifications", "plugin:example/view", "settings",
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Example" }));
  expect(onView).toHaveBeenCalledWith("plugin:example/view");
});

function TestComposer({ draft, onDraftChange }: { draft: string; onDraftChange(value: string): void }) {
  return <Composer attachments={[]} draft={draft} sendSupported onDraftChange={onDraftChange} onSend={() => {}} />;
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("Composer external draft updates", () => {
  it.each([
    ["insertion", "abc", "aXbc", 2, 3],
    ["deletion", "abc", "ac", 2, 1],
    ["replaced region", "hello world", "hello there", 8, 6],
    ["start boundary", "abc", "zabc", 0, 0],
    ["end boundary", "abc", "abcz", 3, 4],
    ["emoji replacement", "😀", "😁", 1, 0],
    ["empty source", "", "text", 0, 4],
    ["unrelated replacement", "abc", "xyz", 2, 0],
  ])("maps %s without landing inside a surrogate pair", (_name, oldText, newText, position, expected) => {
    expect(mapSelectionThroughEdit(oldText, newText, position)).toBe(expected);
  });

  it("maps the caret through an external draft update", () => {
    const { rerender } = render(<TestComposer draft="hello brave world" onDraftChange={() => {}} />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    textarea.focus();
    textarea.setSelectionRange(11, 11);

    rerender(<TestComposer draft="hello kind brave world" onDraftChange={() => {}} />);

    expect(textarea.selectionStart).toBe(16);
    expect(textarea.selectionEnd).toBe(16);
  });

  it("applies the latest external update after composition ends without a local edit", () => {
    const { rerender } = render(<TestComposer draft="hello" onDraftChange={() => {}} />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.compositionStart(textarea);

    rerender(<TestComposer draft="remote" onDraftChange={() => {}} />);
    expect(textarea).toHaveValue("hello");

    fireEvent.compositionEnd(textarea);
    expect(textarea).toHaveValue("remote");
  });

  it("defers external updates during composition and drops them after a local edit", () => {
    function ControlledComposer() {
      const [draft, setDraft] = useState("hello");
      const [externalDraft, setExternalDraft] = useState<string | null>(null);
      return <>
        <button type="button" onClick={() => setExternalDraft("remote")}>Apply remote</button>
        <TestComposer draft={externalDraft ?? draft} onDraftChange={(value) => {
          setExternalDraft(null);
          setDraft(value);
        }} />
      </>;
    }

    render(<ControlledComposer />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.compositionStart(textarea);
    fireEvent.click(screen.getByRole("button", { name: "Apply remote" }));
    expect(textarea).toHaveValue("hello");

    fireEvent.change(textarea, { target: { value: "hello!" } });
    fireEvent.compositionEnd(textarea);

    expect(textarea).toHaveValue("hello!");
  });

  it("keeps a local IME edit when a first-save alias rekeys the draft", () => {
    function ControlledComposer() {
      const [draft, setDraft] = useState("hello");
      const [draftKey, setDraftKey] = useState("new:1");
      return <>
        <button type="button" onClick={() => setDraftKey("conversation-1")}>Save draft</button>
        <Composer attachments={[]} draft={draft} draftIdentity="new-draft" draftKey={draftKey} sendSupported onDraftChange={setDraft} onSend={() => {}} />
      </>;
    }

    render(<ControlledComposer />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.compositionStart(textarea);
    fireEvent.change(textarea, { target: { value: "hello!" } });
    fireEvent.click(screen.getByRole("button", { name: "Save draft" }));
    fireEvent.compositionEnd(textarea);

    expect(textarea).toHaveValue("hello!");
  });

  it("clears transient composer state when navigation follows a new draft", () => {
    function ControlledComposer() {
      const [draft, setDraft] = useState("hello");
      const [draftKey, setDraftKey] = useState("new:1");
      const [draftIdentity, setDraftIdentity] = useState("new:1");
      return <>
        <button type="button" onClick={() => {
          setDraft("remote");
          setDraftKey("conversation-2");
          setDraftIdentity("conversation-2");
        }}>Open conversation</button>
        <Composer attachments={[]} draft={draft} draftIdentity={draftIdentity} draftKey={draftKey} sendSupported onDraftChange={setDraft} onPasteImages={() => {}} onSend={() => {}} />
      </>;
    }

    render(<ControlledComposer />);
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.paste(textarea, { clipboardData: { files: [new File(["x"], "invalid.bmp", { type: "image/bmp" })], getData: () => "" } });
    expect(screen.getByRole("alert")).toBeInTheDocument();
    fireEvent.compositionStart(textarea);
    fireEvent.change(textarea, { target: { value: "hello!" } });
    fireEvent.click(screen.getByRole("button", { name: "Open conversation" }));
    fireEvent.compositionEnd(textarea);

    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(textarea).toHaveValue("remote");
  });
});

describe("isPopoutMode", () => {
  it("accepts supported popout modes only", () => {
    expect(isPopoutMode("bubble")).toBe(true);
    expect(isPopoutMode("window")).toBe(true);
    expect(isPopoutMode("floating")).toBe(false);
    expect(isPopoutMode(undefined)).toBe(false);
  });
});

describe("StatusPopover", () => {
  it("opens after pointer entry and closes after pointer departure", () => {
    vi.useFakeTimers();
    render(<StatusPopover tone="warning" summary="Connection: offline"><p>Status detail</p></StatusPopover>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: offline" });
    fireEvent.pointerEnter(trigger);
    act(() => vi.advanceTimersByTime(120));
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    fireEvent.pointerLeave(trigger);
    act(() => vi.advanceTimersByTime(200));
    expect(trigger).toHaveAttribute("aria-expanded", "false");
  });

  it("opens on focus, pins on click, and dismisses on Escape without stale reopening", () => {
    render(<StatusPopover tone="error" summary="Connection: unavailable"><p>Status detail</p></StatusPopover>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: unavailable" });
    act(() => trigger.focus());
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    fireEvent.click(trigger);
    fireEvent.keyDown(document, { key: "Escape" });
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    expect(trigger).toHaveFocus();
  });

  it("reopens when focus re-enters after Escape dismissal", () => {
    render(<><StatusPopover tone="error" summary="Connection: unavailable"><p>Status detail</p></StatusPopover><button type="button">Elsewhere</button></>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: unavailable" });
    fireEvent.focus(trigger);
    fireEvent.keyDown(document, { key: "Escape" });
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    fireEvent.focus(screen.getByRole("button", { name: "Elsewhere" }));
    fireEvent.focus(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
  });

  it("retains a click-pinned card after its scheduled hover close elapses", () => {
    vi.useFakeTimers();
    render(<StatusPopover tone="neutral" summary="Connection: offline"><p>Status detail</p></StatusPopover>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: offline" });
    fireEvent.pointerEnter(trigger);
    act(() => vi.advanceTimersByTime(120));
    fireEvent.pointerLeave(trigger);
    fireEvent.click(trigger);
    act(() => vi.advanceTimersByTime(200));
    expect(trigger).toHaveAttribute("aria-expanded", "true");
  });

  it("pins open after dismissing a pending hover open", () => {
    vi.useFakeTimers();
    render(<StatusPopover tone="neutral" summary="Connection: offline"><p>Status detail</p></StatusPopover>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: offline" });
    fireEvent.pointerEnter(trigger);
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(trigger);
    act(() => vi.advanceTimersByTime(120));
    expect(trigger).toHaveAttribute("aria-expanded", "true");
  });

  it("keeps the card open while crossing from the trigger and dismisses pinned state outside", () => {
    vi.useFakeTimers();
    render(<StatusPopover tone="neutral" summary="Connection: offline"><p>Status detail</p></StatusPopover>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: offline" });
    const wrapper = trigger.closest("[data-status-popover]")!;
    fireEvent.pointerEnter(wrapper);
    act(() => vi.advanceTimersByTime(120));
    fireEvent.click(trigger);
    fireEvent.pointerLeave(trigger, { relatedTarget: document.querySelector("[data-status-panel]") });
    act(() => vi.advanceTimersByTime(200));
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    fireEvent.pointerDown(document.body);
    expect(trigger).toHaveAttribute("aria-expanded", "false");
  });

  it("unpins on a second click and closes on blur outside", () => {
    render(<><StatusPopover tone="neutral" summary="Connection: offline"><p>Status detail</p></StatusPopover><button type="button">Elsewhere</button></>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: offline" });
    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    act(() => trigger.focus());
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    fireEvent.blur(trigger, { relatedTarget: screen.getByRole("button", { name: "Elsewhere" }) });
    expect(trigger).toHaveAttribute("aria-expanded", "false");
  });

  it("cancels a pending hover open during unmount", () => {
    vi.useFakeTimers();
    const { unmount } = render(<StatusPopover tone="neutral" summary="Connection: offline"><p>Status detail</p></StatusPopover>);
    fireEvent.pointerEnter(screen.getByRole("button", { name: "Status: Connection: offline" }));
    unmount();
    expect(() => act(() => vi.advanceTimersByTime(120))).not.toThrow();
  });

  it("keeps accessible details mounted and binds generic tone without connection selectors", () => {
    render(<StatusPopover tone="ok" summary="Connection: connected"><p>Status detail</p></StatusPopover>);
    const trigger = screen.getByRole("button", { name: "Status: Connection: connected" });
    const panel = document.querySelector("[data-status-panel]");
    expect(panel).toHaveAttribute("id", trigger.getAttribute("aria-controls"));
    expect(panel).toHaveAttribute("hidden");
    expect(trigger).toHaveAttribute("data-status-tone", "ok");
    expect(trigger).not.toHaveAttribute("data-connection-state");
  });
});

describe("ConnectionDot", () => {
  it("uses the supplied accessible label verbatim and exposes its state", () => {
    render(<ConnectionDot state="missing-native-host" label="Connection: Native host unavailable" />);
    const dot = screen.getByRole("status", { name: "Connection: Native host unavailable" });
    expect(dot).toHaveAttribute("title", "Connection: Native host unavailable");
    expect(dot).toHaveAttribute("data-connection-state", "missing-native-host");
  });

  it("marks confirmed server outages for the amber presentation", () => {
    render(<ConnectionDot state="offline" label="Connection: Offline" serverUnreachable />);
    expect(screen.getByRole("status")).toHaveAttribute("data-server-unreachable");
  });
});

function renderRecipientPanel(props: Partial<ComponentProps<typeof RecipientPanel>> = {}, withLayer = false) {
  const rect = (width: number, height: number) => ({
    width, height, top: 0, left: 0, right: width, bottom: height, x: 0, y: 0,
    toJSON: () => ({}),
  }) as DOMRect;
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    if (this.id === "conversation-stage") return rect(400, 300);
    if (this.id === "recipient-rail-layer") return rect(400, 220);
    return rect(160, 40);
  });
  const panel = <RecipientPanel
    recipients={[]}
    onCommit={() => {}}
    position={{ x: 20, y: 30 }}
    onPositionChange={() => {}}
    {...props}
  />;
  return render(<div id="conversation-stage">{withLayer ? <div id="recipient-rail-layer">{panel}</div> : panel}</div>);
}

function firePointer(target: Element, type: string, pointerId: number, clientX: number, clientY: number) {
  const event = new Event(type, { bubbles: true });
  Object.defineProperties(event, {
    pointerId: { value: pointerId },
    button: { value: 0 },
    clientX: { value: clientX },
    clientY: { value: clientY },
  });
  fireEvent(target, event);
}

describe("closable recipient panel", () => {
  it("discards the typed number when a close starts, so a later blur does not commit it, while a newly typed number still commits", () => {
    const onCommit = vi.fn();
    let input: HTMLElement;
    renderRecipientPanel({ onCommit, onClose: () => fireEvent.blur(input, { relatedTarget: null }) });
    input = screen.getByRole("textbox", { name: "Recipients" });
    fireEvent.change(input, { target: { value: "4155551234" } });
    expect(fireEvent.mouseDown(screen.getByRole("button", { name: "Close recipients panel" }))).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Close recipients panel" }));
    expect(onCommit).not.toHaveBeenCalled();
    expect(input).toHaveValue("");
    fireEvent.blur(input, { relatedTarget: null });
    expect(onCommit).not.toHaveBeenCalled();
    act(() => input.focus());
    fireEvent.change(input, { target: { value: "4155559999" } });
    fireEvent.blur(input, { relatedTarget: null });
    expect(onCommit).toHaveBeenCalledWith(["+14155559999"]);
  });

  it("suppresses blur during Escape and stops propagation", () => {
    const onCommit = vi.fn();
    const documentKey = vi.fn();
    document.addEventListener("keydown", documentKey);
    let input: HTMLElement;
    const onClose = vi.fn(() => fireEvent.blur(input, { relatedTarget: null }));
    renderRecipientPanel({ onClose, onCommit });
    input = screen.getByRole("textbox", { name: "Recipients" });
    fireEvent.change(input, { target: { value: "4155551234" } });
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onCommit).not.toHaveBeenCalled();
    expect(documentKey).not.toHaveBeenCalled();
    fireEvent.keyDown(screen.getByRole("button", { name: "Close recipients panel" }), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(2);
    document.removeEventListener("keydown", documentKey);
  });

  it("discards the token after Escape even if close unmounts later", () => {
    const onCommit = vi.fn();
    renderRecipientPanel({ onClose: () => {}, onCommit });
    const input = screen.getByRole("textbox", { name: "Recipients" });
    fireEvent.change(input, { target: { value: "4155551234" } });
    fireEvent.keyDown(input, { key: "Escape" });
    fireEvent.blur(input, { relatedTarget: null });
    expect(onCommit).not.toHaveBeenCalled();
  });

  it("passes hint and input ref through and only marks a closable panel", () => {
    const inputRef = createRef<HTMLInputElement>();
    const { unmount } = renderRecipientPanel({ inputRef, hint: "Hint", hintVisible: true });
    expect(inputRef.current).toBe(screen.getByRole("textbox", { name: "Recipients" }));
    expect(screen.getByText("Hint")).toHaveClass("recipient-chip-hint");
    expect(screen.queryByRole("button", { name: "Close recipients panel" })).toBeNull();
    expect(screen.getByRole("region", { name: "Message recipients" })).not.toHaveAttribute("data-closable");
    unmount();
  });

  it("focuses the chip at the limit and restores the remounted input after removal", () => {
    function Field() {
      const [ids, setIds] = useState<string[]>([]);
      return <RecipientChipInput recipients={ids.map((id) => ({ id, label: id }))} onCommit={setIds} maxRecipients={1} />;
    }
    render(<Field />);
    const input = screen.getByRole("textbox", { name: "Recipients" });
    input.focus();
    fireEvent.change(input, { target: { value: "4155551234" } });
    fireEvent.keyDown(input, { key: "Enter" });
    const remove = screen.getByRole("button", { name: /Remove/ });
    expect(remove).toHaveFocus();
    fireEvent.click(remove);
    expect(screen.getByRole("textbox", { name: "Recipients" })).toHaveFocus();
  });

  it("keeps focus on the next control when blur commits at the limit", () => {
    function Field() {
      const [ids, setIds] = useState<string[]>([]);
      return <><RecipientChipInput recipients={ids.map((id) => ({ id, label: id }))} onCommit={setIds} maxRecipients={1} /><button>Next</button></>;
    }
    render(<Field />);
    const input = screen.getByRole("textbox", { name: "Recipients" });
    input.focus();
    fireEvent.change(input, { target: { value: "4155551234" } });
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    act(() => { screen.getByRole("button", { name: "Next" }).focus(); });
    expect(screen.getByRole("button", { name: "Next" })).toHaveFocus();
    expect(focus.mock.instances).not.toContain(screen.getByRole("button", { name: /Remove/ }));
    focus.mockRestore();
  });

  it("does not retain a focus request after a rejected commit or removal", async () => {
    const onCommit = vi.fn();
    const next = document.body.appendChild(document.createElement("button"));
    const { rerender } = render(<RecipientChipInput recipients={[]} onCommit={onCommit} maxRecipients={1} />);
    const input = screen.getByRole("textbox", { name: "Recipients" });
    input.focus();
    fireEvent.change(input, { target: { value: "4155551234" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await act(async () => {});
    next.focus();
    rerender(<RecipientChipInput recipients={[{ id: "+14155551234", label: "Alice" }]} onCommit={onCommit} maxRecipients={1} />);
    expect(next).toHaveFocus();
    const remove = screen.getByRole("button", { name: "Remove Alice" });
    remove.focus();
    fireEvent.click(remove);
    await act(async () => {});
    next.focus();
    rerender(<RecipientChipInput recipients={[]} onCommit={onCommit} maxRecipients={1} />);
    expect(next).toHaveFocus();
    next.remove();
  });

  it("clears a trailing incomplete token when a paste reaches the limit", () => {
    const onPendingChange = vi.fn();
    function Field() {
      const [ids, setIds] = useState<string[]>([]);
      return <RecipientChipInput recipients={ids.map((id) => ({ id, label: id }))} onCommit={setIds} onPendingChange={onPendingChange} maxRecipients={1} />;
    }
    render(<Field />);
    const input = screen.getByRole("textbox", { name: "Recipients" });
    fireEvent.change(input, { target: { value: "+" } });
    fireEvent.change(input, { target: { value: "" } });
    fireEvent.paste(input, { clipboardData: { getData: () => "+14155550100,415" } });
    expect(screen.queryByRole("textbox", { name: "Recipients" })).toBeNull();
    expect(onPendingChange).toHaveBeenLastCalledWith(false);
  });
  it("discards a pending token when close is pressed", () => {
    const onClose = vi.fn();
    const onCommit = vi.fn();
    renderRecipientPanel({ onClose, onCommit, closeLabel: "Cancel recipients" });
    const input = screen.getByRole("textbox", { name: "Recipients" });
    fireEvent.change(input, { target: { value: "4155551234" } });
    const close = screen.getByRole("button", { name: "Cancel recipients" });
    expect(close).toHaveAttribute("title", "Cancel recipients");
    fireEvent.pointerDown(close);
    fireEvent.blur(input, { relatedTarget: close });
    fireEvent.click(close);
    expect(onCommit).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("closes on Escape only when closable", () => {
    const onClose = vi.fn();
    const { unmount } = renderRecipientPanel({ onClose });
    const input = screen.getByRole("textbox", { name: "Recipients" });
    expect(fireEvent.keyDown(input, { key: "Escape" })).toBe(false);
    expect(onClose).toHaveBeenCalledOnce();
    unmount();
    renderRecipientPanel();
    expect(fireEvent.keyDown(screen.getByRole("textbox", { name: "Recipients" }), { key: "Escape" })).toBe(true);
  });

  it("leaves Escape in a field marked data-rail-escape=ignore to that field, and still closes from the recipient input", () => {
    const onClose = vi.fn();
    renderRecipientPanel({ onClose, nameField: <div data-rail-escape="ignore"><input aria-label="Group name" /></div> });
    expect(fireEvent.keyDown(screen.getByRole("textbox", { name: "Group name" }), { key: "Escape" })).toBe(true);
    expect(onClose).not.toHaveBeenCalled();
    expect(fireEvent.keyDown(screen.getByRole("textbox", { name: "Recipients" }), { key: "Escape" })).toBe(false);
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("rejects an over-limit recipient batch", () => {
    const onCommit = vi.fn();
    const onLimit = vi.fn();
    render(<RecipientChipInput recipients={[]} onCommit={onCommit} maxRecipients={1} onLimit={onLimit} />);
    fireEvent.paste(screen.getByRole("textbox", { name: "Recipients" }), {
      clipboardData: { getData: () => "4155551234,4155551235" },
    });
    expect(onCommit).not.toHaveBeenCalled();
    expect(onLimit).toHaveBeenCalledOnce();
  });

  it("hides the input at the limit and keeps removal available", () => {
    const onCommit = vi.fn();
    render(<RecipientChipInput recipients={[{ id: "+14155551234", label: "Alice" }]} onCommit={onCommit} maxRecipients={1} />);
    expect(screen.queryByRole("textbox", { name: "Recipients" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Remove Alice" }));
    expect(onCommit).toHaveBeenCalledWith([]);
  });

  it("dismisses suggestions before closing the panel", async () => {
    const onClose = vi.fn();
    renderRecipientPanel({ onClose, searchContacts: async () => [{ id: "+14155551234", label: "Alice" }] });
    const input = screen.getByRole("textbox", { name: "Recipients" });
    fireEvent.change(input, { target: { value: "Alice" } });
    await screen.findByRole("option", { name: /Alice/ });
    fireEvent.keyDown(input, { key: "Escape", isComposing: true });
    expect(screen.getByRole("option", { name: /Alice/ })).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
    const dispatch = vi.spyOn(input, "dispatchEvent");
    fireEvent.keyDown(screen.getByRole("button", { name: "Move recipients panel" }), { key: "Escape" });
    expect(dispatch).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.queryByRole("option")).toBeNull();
    fireEvent.keyDown(input, { key: "Escape", isComposing: true });
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("closes the suggestion list on the first Escape from the recipient input and the rail on the second", async () => {
    const onClose = vi.fn();
    renderRecipientPanel({ onClose, searchContacts: async () => [{ id: "+14155551234", label: "Alice" }] });
    const input = screen.getByRole("textbox", { name: "Recipients" });
    fireEvent.change(input, { target: { value: "Alice" } });
    await screen.findByRole("option", { name: /Alice/ });
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("option")).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("rejects a suggestion if the limit changed before selection", async () => {
    const onCommit = vi.fn();
    const onLimit = vi.fn();
    const searchContacts = async () => [{ id: "+14155551234", label: "Alice" }];
    const { rerender } = render(<RecipientChipInput recipients={[]} onCommit={onCommit} onLimit={onLimit} maxRecipients={1} searchContacts={searchContacts} />);
    fireEvent.change(screen.getByRole("textbox", { name: "Recipients" }), { target: { value: "Alice" } });
    const option = await screen.findByRole("option", { name: /Alice/ });
    rerender(<RecipientChipInput recipients={[]} onCommit={onCommit} onLimit={onLimit} maxRecipients={0} searchContacts={searchContacts} />);
    fireEvent.mouseDown(option);
    expect(onCommit).not.toHaveBeenCalled();
    expect(onLimit).toHaveBeenCalledOnce();
  });
  it("focuses the remove control when a suggestion fills the limit", async () => {
    function Field() {
      const [ids, setIds] = useState<string[]>([]);
      return <RecipientChipInput recipients={ids.map((id) => ({ id, label: id }))} onCommit={setIds} maxRecipients={1} searchContacts={async () => [{ id: "+14155551234", label: "Alice" }]} />;
    }
    render(<Field />);
    const input = screen.getByRole("textbox", { name: "Recipients" });
    input.focus();
    fireEvent.change(input, { target: { value: "Alice" } });
    fireEvent.mouseDown(await screen.findByRole("option", { name: /Alice/ }));
    expect(screen.getByRole("button", { name: /Remove/ })).toHaveFocus();
  });
});

describe("ConversationList interactions", () => {
  const threads = [
    { id: "conv-a", name: "Aurora", preview: "Hi", unread: 0 },
    { id: "conv-b", name: "Bravo", preview: "Yo", unread: 0 },
    { id: "conv-c", name: "Cobalt", preview: "Hey", unread: 0 },
  ];
  const drafts = [
    { id: "draft-a", name: "Draft one", preview: "Draft", unread: 0, recipientlessDraft: true, draftOnly: true },
    { id: "draft-b", name: "Draft two", preview: "Draft", unread: 0, recipientlessDraft: true, draftOnly: true },
  ];
  const warning = "Deleting this draft permanently removes its text and attachments.";

  const rowOf = (id: string) => document.querySelector<HTMLElement>(`[data-conversation-row="${id}"]`)!;
  const moreButton = (id: string) => document.querySelector<HTMLButtonElement>(`[data-more-conversation-id="${id}"]`);
  const openMenuByRightClick = (id: string) => {
    fireEvent.contextMenu(rowOf(id).querySelector(".conversation-select")!, { clientX: 40, clientY: 60 });
    return screen.getByRole("menu");
  };
  const menuItemNames = () => within(screen.getByRole("menu")).getAllByRole("menuitem").map((item) => item.textContent);

  it("keeps pin and folder actions in the menu but unavailable during an update", () => {
    const onTogglePin = vi.fn();
    const { rerender } = render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={onTogglePin} onRequestFolderChange={() => {}} actionsPaused />);
    openMenuByRightClick("conv-a");
    const pin = screen.getByRole("menuitem", { name: "Pin" });
    expect(pin).toHaveAttribute("aria-disabled", "true");
    expect(pin).toHaveAccessibleDescription(UPDATE_PAUSED_DESCRIPTION);
    fireEvent.click(pin);
    expect(onTogglePin).not.toHaveBeenCalled();
    rerender(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={onTogglePin} onRequestFolderChange={() => {}} />);
    expect(screen.getByRole("menuitem", { name: "Pin" })).not.toHaveAttribute("aria-disabled");
    expect(document.getElementById("conversation-row-menu-note")).toBeNull();
  });

  it("shows a passive pin marker and no pin or folder buttons on rows", () => {
    render(<ConversationList conversations={[{ ...threads[0], pinned: true }, threads[1]]} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    expect(within(rowOf("conv-a")).getByRole("img", { name: "Pinned" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^(Pin conversation|Unpin conversation|Archive conversation|Mark conversation as spam)$/ })).not.toBeInTheDocument();
    expect(document.querySelector("[data-pin-conversation-id], [data-archive-conversation-id], [data-spam-conversation-id], [data-folder-conversation-id]")).toBeNull();
  });

  it("opens the row menu on right-click without selecting the conversation", () => {
    const onSelect = vi.fn();
    render(<ConversationList conversations={threads} selectedId="conv-b" onSelect={onSelect} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    const select = rowOf("conv-a").querySelector<HTMLElement>(".conversation-select")!;
    expect(fireEvent.mouseDown(select, { button: 2 })).toBe(false);
    expect(fireEvent.contextMenu(select, { clientX: 40, clientY: 60 })).toBe(false);
    const menu = screen.getByRole("menu", { name: "Actions for Aurora" });
    expect(menu).toHaveAttribute("data-conversation-menu-for", "conv-a");
    expect(menuItemNames()).toEqual(["Pin", "Archive…", "Mark as spam…"]);
    expect(within(menu).getAllByRole("separator")).toHaveLength(1);
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
    expect(rowOf("conv-a")).toHaveAttribute("data-row-menu", "open");
    expect(moreButton("conv-a")).toHaveAttribute("aria-expanded", "true");
    expect(moreButton("conv-a")).toHaveAttribute("aria-controls", "conversation-row-menu");
    expect(onSelect).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Bravo Yo" })).toHaveAttribute("aria-current", "location");
  });

  it("offers the items each folder and pin state calls for", () => {
    const rows = [
      { id: "inbox-a", name: "Inbox A", preview: "", unread: 0 },
      { id: "pinned-b", name: "Pinned B", preview: "", unread: 0, pinned: true },
      { id: "archived-c", name: "Archived C", preview: "", unread: 0, folder: "archived" as const },
      { id: "spam-d", name: "Spam D", preview: "", unread: 0, folder: "spam" as const, pinned: true },
      { id: "blocked-e", name: "Blocked E", preview: "", unread: 0, folder: "spam" as const, folderReason: "blocked" as const },
    ];
    render(<ConversationList conversations={rows} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    const expected: Array<[string, string[]]> = [
      ["inbox-a", ["Pin", "Archive…", "Mark as spam…"]],
      ["pinned-b", ["Unpin", "Archive…", "Mark as spam…"]],
      ["archived-c", ["Pin", "Move to Inbox", "Mark as spam…"]],
      ["spam-d", ["Not spam"]],
      ["blocked-e", ["Not spam…"]],
    ];
    for (const [id, names] of expected) {
      openMenuByRightClick(id);
      expect(menuItemNames()).toEqual(names);
      fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    }
    openMenuByRightClick("blocked-e");
    expect(screen.getByRole("menuitem", { name: "Not spam…" })).toHaveAttribute("aria-haspopup", "dialog");
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    openMenuByRightClick("spam-d");
    expect(screen.getByRole("menuitem", { name: "Not spam" })).not.toHaveAttribute("aria-haspopup");
    expect(within(rowOf("spam-d")).getByRole("img", { name: "Pinned" })).toBeInTheDocument();
  });

  it("pins from the keyboard and moves focus to the row's ⋯ before the change", () => {
    const focusedAtToggle: Array<Element | null> = [];
    const onTogglePin = vi.fn((_id: string, _pinned: boolean) => { focusedAtToggle.push(document.activeElement); });
    render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={onTogglePin} onRequestFolderChange={() => {}} />);
    const select = screen.getByRole("button", { name: "Aurora Hi" });
    expect(select).toHaveAttribute("aria-keyshortcuts", "Shift+F10");
    select.focus();
    fireEvent.keyDown(select, { key: "F10", shiftKey: true });
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(screen.getByRole("menuitem", { name: "Archive…" })).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, { key: "Home" });
    fireEvent.click(screen.getByRole("menuitem", { name: "Pin" }));
    expect(onTogglePin).toHaveBeenCalledExactlyOnceWith("conv-a", true);
    expect(focusedAtToggle).toEqual([moreButton("conv-a")]);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("opens from the ⋯, toggles closed, returns focus on Escape, and lets Tab continue from the ⋯", () => {
    render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    const more = moreButton("conv-b")!;
    expect(more).toHaveAccessibleName("More actions for Bravo");
    expect(more).toHaveAttribute("aria-haspopup", "menu");
    expect(more).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(more);
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
    fireEvent.click(more);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    expect(more).toHaveFocus();
    fireEvent.keyDown(more, { key: "ArrowUp" });
    expect(screen.getByRole("menuitem", { name: "Mark as spam…" })).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    expect(more).toHaveFocus();
    fireEvent.keyDown(more, { key: "ArrowDown" });
    expect(fireEvent.keyDown(document.activeElement!, { key: "Tab" })).toBe(true);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    expect(more).toHaveFocus();
  });

  it("keeps focus on the pin toggle when a saved pin turns Pin into Unpin", () => {
    const { rerender } = render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={() => {}} pendingPinId="conv-a" />);
    openMenuByRightClick("conv-a");
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveAttribute("aria-disabled", "true");
    rerender(<ConversationList conversations={[{ ...threads[0], pinned: true }, ...threads.slice(1)]} selectedId="" onSelect={() => {}} onTogglePin={() => {}} />);
    expect(screen.getByRole("menuitem", { name: "Unpin" })).toHaveFocus();
    expect(screen.getByRole("menuitem", { name: "Unpin" })).not.toHaveAttribute("aria-disabled");
  });

  it("opens the menu under the ⋯ from a menu key on another control in the row", () => {
    render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onPopout={() => {}} onTogglePin={() => {}} />);
    const popout = screen.getByTitle("Open Aurora as chat bubble");
    popout.focus();
    fireEvent.keyDown(popout, { key: "ContextMenu" });
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
    expect(fireEvent.contextMenu(screen.getByRole("menuitem", { name: "Pin" }))).toBe(false);
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(moreButton("conv-a")).toHaveFocus();
  });

  it("ignores menu keys and keyboard context menus on a row whose confirmation is open", () => {
    render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onRequestFolderChange={() => {}} confirmingFolderId="conv-a" onDismissConfirmation={() => {}} />);
    const more = moreButton("conv-a")!;
    more.focus();
    fireEvent.keyDown(more, { key: "ArrowDown" });
    fireEvent.keyDown(more, { key: "ArrowUp" });
    fireEvent.keyDown(more, { key: "ContextMenu" });
    fireEvent.keyDown(more, { key: "F10", shiftKey: true });
    expect(fireEvent.contextMenu(more)).toBe(false);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("returns focus to the previously focused control after a right-click menu closes", () => {
    render(<><input aria-label="Composer" /><ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} /></>);
    const composer = screen.getByRole("textbox", { name: "Composer" });
    composer.focus();
    openMenuByRightClick("conv-c");
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(composer).toHaveFocus();
  });

  it("closes on an outside press and reopens on another row", () => {
    render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    openMenuByRightClick("conv-a");
    fireEvent.pointerDown(rowOf("conv-b"));
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    openMenuByRightClick("conv-b");
    expect(screen.getByRole("menu", { name: "Actions for Bravo" })).toBeInTheDocument();
    expect(rowOf("conv-a")).not.toHaveAttribute("data-row-menu");
  });

  it("requests folder changes with the row's ⋯ as the trigger, without selecting the row", () => {
    const onSelect = vi.fn();
    const onRequestFolderChange = vi.fn();
    const rows = [threads[0], { id: "spam-c", name: "Spam C", preview: "", unread: 0, folder: "spam" as const }];
    render(<ConversationList conversations={rows} selectedId="" onSelect={onSelect} onRequestFolderChange={onRequestFolderChange} />);
    openMenuByRightClick("conv-a");
    fireEvent.click(screen.getByRole("menuitem", { name: "Archive…" }));
    openMenuByRightClick("spam-c");
    fireEvent.click(screen.getByRole("menuitem", { name: "Not spam" }));
    expect(onRequestFolderChange).toHaveBeenNthCalledWith(1, "conv-a", "archived", moreButton("conv-a"));
    expect(onRequestFolderChange).toHaveBeenNthCalledWith(2, "spam-c", "inbox", moreButton("spam-c"));
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("marks the confirming row and lets its ⋯ close the confirmation", () => {
    const onDismissConfirmation = vi.fn();
    const { rerender } = render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onRequestFolderChange={() => {}} confirmingFolderId="conv-a" onDismissConfirmation={onDismissConfirmation} />);
    const more = moreButton("conv-a")!;
    expect(rowOf("conv-a")).toHaveAttribute("data-row-menu", "confirming");
    expect(more).toHaveAttribute("aria-expanded", "false");
    expect(more).not.toHaveAttribute("aria-controls");
    fireEvent.click(more);
    expect(onDismissConfirmation).toHaveBeenCalledOnce();
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    expect(more).toHaveFocus();
    rerender(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onRequestFolderChange={() => {}} onDismissConfirmation={onDismissConfirmation} />);
    expect(rowOf("conv-a")).not.toHaveAttribute("data-row-menu");
  });

  it("shows which row is saving and makes every menu wait for it", () => {
    const { rerender } = render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} pendingFolderId="conv-a" />);
    expect(within(rowOf("conv-a")).getByRole("img", { name: "Saving change to Aurora" })).toHaveAttribute("data-conversation-pending", "folder");
    expect(rowOf("conv-a").querySelector('.busy-indicator-icon[data-motion="live"]')).not.toBeNull();
    expect(moreButton("conv-a")).toBeEnabled();
    openMenuByRightClick("conv-b");
    expect(document.getElementById("conversation-row-menu-note")).toHaveTextContent("Waiting for the last change to save.");
    for (const item of screen.getAllByRole("menuitem")) expect(item).toHaveAttribute("aria-disabled", "true");
    rerender(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} pendingPinId="conv-c" actionsPaused />);
    expect(within(rowOf("conv-c")).getByRole("img", { name: "Saving pin" })).toHaveAttribute("data-conversation-pending", "pin");
    expect(rowOf("conv-c").querySelector('.busy-indicator-icon[data-motion="live"]')).not.toBeNull();
    expect(document.getElementById("conversation-row-menu-note")).toHaveTextContent(UPDATE_PAUSED_DESCRIPTION);
  });

  it("offers no menu, ⋯ or right-click handling without actions", () => {
    const draft = { id: "draft-x", name: "Draft X", preview: "", unread: 0, recipientlessDraft: true, draftOnly: true };
    render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onPopout={() => {}} />);
    expect(document.querySelector("[data-more-conversation-id]")).toBeNull();
    expect(fireEvent.contextMenu(rowOf("conv-a"))).toBe(true);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Aurora Hi" })).not.toHaveAttribute("aria-keyshortcuts");
    cleanup();
    render(<ConversationList conversations={[draft]} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    expect(moreButton("draft-x")).toBeNull();
    expect(fireEvent.contextMenu(rowOf("draft-x"))).toBe(true);
  });

  it("closes the menu when its row leaves the list or loses its actions", () => {
    const { rerender } = render(<ConversationList conversations={threads} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    openMenuByRightClick("conv-b");
    rerender(<ConversationList conversations={[threads[0], threads[2]]} selectedId="" onSelect={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    openMenuByRightClick("conv-a");
    rerender(<ConversationList conversations={[threads[0], threads[2]]} selectedId="" onSelect={() => {}} />);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("keeps the menu for network rows, which have no pop-out", () => {
    const network = { id: "wa-family", name: "Rivera family", preview: "", unread: 0, source: { kind: "network" as const, network: "whatsapp", accountId: "acct-1", label: "WhatsApp" } };
    render(<ConversationList conversations={[network]} selectedId="" onSelect={() => {}} onPopout={() => {}} onTogglePin={() => {}} onRequestFolderChange={() => {}} />);
    expect(moreButton("wa-family")).toBeInTheDocument();
    expect(document.querySelector('[data-conversation-row="wa-family"] [data-popout-conversation-id]')).toBeNull();
  });

  it("keeps selection and popout independent across rows", () => {
    const onSelect = vi.fn();
    const onPopout = vi.fn();
    render(<ConversationList conversations={threads} selectedId="conv-a" onSelect={onSelect} onPopout={onPopout} />);

    fireEvent.click(screen.getByRole("button", { name: "Bravo Yo" }));
    expect(onSelect).toHaveBeenLastCalledWith("conv-b");
    expect(onPopout).not.toHaveBeenCalled();

    fireEvent.click(screen.getByTitle("Open Cobalt as chat bubble"));
    expect(onPopout).toHaveBeenCalledOnce();
    expect(onPopout).toHaveBeenCalledWith("conv-c");
    expect(onSelect).toHaveBeenCalledOnce();
  });

  it("marks a network row with its network and offers no popout", () => {
    const network = { id: "wa-family", name: "Rivera family", preview: "Dad: Who's bringing dessert?", unread: 0, source: { kind: "network" as const, network: "whatsapp", accountId: "acct-1", label: "WhatsApp" } };
    const { container } = render(<ConversationList conversations={[...threads, network]} selectedId="" onSelect={() => {}} onPopout={() => {}} />);
    const marker = container.querySelector<HTMLElement>('[data-conversation-row="wa-family"] .conversation-network-marker');
    expect(marker).toHaveAttribute("data-network-marker", "whatsapp");
    expect(marker).toHaveAttribute("role", "img");
    expect(marker).toHaveAttribute("aria-label", "WhatsApp");
    expect(container.querySelector('[data-conversation-row="wa-family"] [data-popout-conversation-id]')).toBeNull();
    expect(container.querySelector('[data-conversation-row="conv-a"] [data-popout-conversation-id]')).not.toBeNull();
    expect(container.querySelector('[data-conversation-row="conv-a"] .conversation-network-marker')).toBeNull();
  });

  it("labels popout actions for the selected popout mode", () => {
    const { rerender } = render(<ConversationList conversations={threads} selectedId="conv-a" onSelect={() => {}} onPopout={() => {}} />);

    expect(screen.getByTitle("Open Aurora as chat bubble")).toHaveAccessibleName("Open as chat bubble");

    rerender(<ConversationList conversations={threads} selectedId="conv-a" onSelect={() => {}} onPopout={() => {}} popoutMode="window" />);
    expect(screen.getByTitle("Open Aurora in new window")).toHaveAccessibleName("Open in new window");
  });

  it("marks only the selected row as the current location", () => {
    render(<ConversationList conversations={threads} selectedId="conv-b" onSelect={() => {}} />);
    expect(screen.getByRole("button", { name: "Bravo Yo" })).toHaveAttribute("aria-current", "location");
    expect(screen.getByRole("button", { name: "Aurora Hi" })).not.toHaveAttribute("aria-current");
    expect(screen.getByRole("button", { name: "Cobalt Hey" })).not.toHaveAttribute("aria-current");
  });

  it("omits popout and delete actions when their callbacks are absent", () => {
    const onSelect = vi.fn();
    render(<ConversationList conversations={[...threads, ...drafts]} selectedId="conv-a" onSelect={onSelect} />);

    expect(screen.queryByRole("button", { name: "Open as chat bubble" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Delete draft for/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Draft two Draft" }));
    expect(onSelect).toHaveBeenCalledWith("draft-b");
  });

  it("describes a confirming delete with its warning across multiple drafts", () => {
    const onDelete = vi.fn();
    render(<ConversationList conversations={drafts} selectedId="draft-a" onSelect={() => {}} onDelete={onDelete} onCancelDelete={() => {}} deleteConfirmationId="draft-b" />);

    expect(screen.getByRole("button", { name: "Delete draft for Draft one" })).not.toHaveAttribute("aria-describedby");
    const confirmation = screen.getByRole("button", { name: "Confirm delete draft for Draft two" });
    expect(confirmation).toHaveAccessibleDescription(warning);
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("resolves a supplied delete warning id for the confirming draft", () => {
    render(<ConversationList conversations={drafts} selectedId="draft-b" onSelect={() => {}} onDelete={() => {}} onCancelDelete={() => {}} deleteConfirmationId="draft-b" deleteWarningId="custom-delete-warning" />);

    const confirmation = screen.getByRole("button", { name: "Confirm delete draft for Draft two" });
    expect(confirmation).toHaveAttribute("aria-describedby", "custom-delete-warning");
    expect(confirmation).toHaveAccessibleDescription(warning);
  });

  it("does not invoke delete for a disabled deleting draft while other drafts stay deletable", () => {
    const onDelete = vi.fn();
    render(<ConversationList conversations={drafts} selectedId="draft-a" onSelect={() => {}} onDelete={onDelete} deletingId="draft-b" />);

    const deleting = screen.getByRole("button", { name: "Delete draft for Draft two" });
    expect(deleting).toBeDisabled();
    expect(deleting.querySelector('.busy-indicator-icon[data-motion="live"]')).not.toBeNull();
    fireEvent.click(deleting);
    expect(onDelete).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Delete draft for Draft one" }));
    expect(onDelete).toHaveBeenCalledOnce();
    expect(onDelete).toHaveBeenCalledWith("draft-a");
  });

  it("shows the delete warning as a visible status in place of the draft preview while confirming", () => {
    const unsent = [{ id: "draft-b", name: "Draft two", preview: "Unsent words", unread: 0, recipientlessDraft: true, draftOnly: true }];
    render(<ConversationList conversations={unsent} selectedId="draft-b" onSelect={() => {}} onDelete={() => {}} onCancelDelete={() => {}} deleteConfirmationId="draft-b" />);

    const status = screen.getByRole("status");
    expect(status).toHaveTextContent(/permanently removes its text and attachments/);
    expect(status).not.toHaveClass("sr-only");
    expect(status.closest("[hidden], [aria-hidden='true']")).toBeNull();
    expect(screen.queryByText("Unsent words")).not.toBeInTheDocument();
  });

  it("restores the draft preview and removes the warning when confirmation is cancelled", () => {
    const unsent = [{ id: "draft-b", name: "Draft two", preview: "Unsent words", unread: 0, recipientlessDraft: true, draftOnly: true }];
    const { rerender } = render(<ConversationList conversations={unsent} selectedId="draft-b" onSelect={() => {}} onDelete={() => {}} onCancelDelete={() => {}} deleteConfirmationId="draft-b" />);
    expect(screen.getByRole("status")).toBeInTheDocument();

    rerender(<ConversationList conversations={unsent} selectedId="draft-b" onSelect={() => {}} onDelete={() => {}} onCancelDelete={() => {}} />);
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(screen.getByText("Unsent words")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Delete draft for Draft two" })).not.toHaveAttribute("aria-describedby");
  });

  it("exposes the default warning id as a visible status that the confirming delete describes", () => {
    render(<ConversationList conversations={drafts} selectedId="draft-b" onSelect={() => {}} onDelete={() => {}} onCancelDelete={() => {}} deleteConfirmationId="draft-b" />);

    const status = document.getElementById("delete-draft-warning-draft-b");
    expect(status).toHaveAttribute("role", "status");
    expect(status).toHaveTextContent(/permanently removes its text and attachments/);
    expect(status).not.toHaveClass("sr-only");
    expect(screen.getByRole("button", { name: "Confirm delete draft for Draft two" })).toHaveAccessibleDescription(warning);
  });

  it("shows the empty label for an empty folder view and defaults to the inbox label", () => {
    const { unmount } = render(<ConversationList conversations={[]} selectedId="" onSelect={() => {}} emptyLabel="No archived conversations" />);
    expect(screen.getByText("No archived conversations")).toBeInTheDocument();
    unmount();

    render(<ConversationList conversations={[]} selectedId="" onSelect={() => {}} />);
    expect(screen.getByText("No conversations yet")).toBeInTheDocument();
  });
});

describe("desktop UI controls", () => {
  it("renders standalone recipient chips and commits typed phone numbers", () => {
    const committed = vi.fn();
    render(<RecipientChipInput recipients={[{ id: "aurora", label: "Aurora" }]} onCommit={committed} />);

    expect(screen.getByText("Aurora")).toBeInTheDocument();
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "2025550100" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(committed).toHaveBeenCalledWith(["aurora", "+12025550100"]);
  });

  it("removes standalone recipient chips by Backspace and remove button", () => {
    const committed = vi.fn();
    render(<RecipientChipInput recipients={[{ id: "aurora", label: "Aurora" }, { id: "sol", label: "Sol" }]} onCommit={committed} />);

    fireEvent.keyDown(screen.getByLabelText("Recipients"), { key: "Backspace" });
    expect(committed).toHaveBeenLastCalledWith(["aurora"]);
    fireEvent.click(screen.getByRole("button", { name: "Remove Aurora" }));
    expect(committed).toHaveBeenLastCalledWith(["sol"]);
  });

  it("chooses standalone contact suggestions and generates distinct ids", async () => {
    const committed = vi.fn();
    const chosen = vi.fn();
    render(<>
      <RecipientChipInput recipients={[]} onCommit={committed} onSuggestionChosen={chosen} searchContacts={async () => [{ id: "+12025550100", label: "Aurora" }]} />
      <RecipientChipInput recipients={[]} onCommit={() => {}} />
    </>);

    const inputs = screen.getAllByLabelText("Recipients");
    expect(inputs[0].getAttribute("aria-describedby")).not.toBe(inputs[1].getAttribute("aria-describedby"));
    fireEvent.change(inputs[0], { target: { value: "Aur" } });
    const option = await screen.findByRole("option", { name: "Aurora" });
    fireEvent.mouseDown(option);

    expect(chosen).toHaveBeenCalledWith({ id: "+12025550100", label: "Aurora" });
    expect(committed).toHaveBeenCalledWith(["+12025550100"]);
  });

  it("marks a standalone chip input invalid and appends its external description", () => {
    render(<>
      <p id="field-error">Add at least one contact.</p>
      <RecipientChipInput recipients={[]} onCommit={() => {}} hint="Pick contacts." inputLabel="Contacts" invalid describedBy="field-error" />
    </>);

    const input = screen.getByLabelText("Contacts");
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input.getAttribute("aria-describedby")).toMatch(/ field-error$/);
  });

  it("keeps the input valid when no error is present", () => {
    render(<RecipientChipInput recipients={[]} onCommit={() => {}} inputLabel="Contacts" />);

    expect(screen.getByLabelText("Contacts")).not.toHaveAttribute("aria-invalid");
  });

  it("shows the hint as visible text only when asked", () => {
    const { unmount } = render(<RecipientChipInput recipients={[]} onCommit={() => {}} hint="Visible hint" hintVisible inputLabel="Contacts" />);
    expect(screen.getByText("Visible hint")).not.toHaveClass("sr-only");
    expect(screen.getByLabelText("Contacts")).toHaveAccessibleDescription("Visible hint");
    unmount();

    render(<RecipientChipInput recipients={[]} onCommit={() => {}} hint="Hidden hint" inputLabel="Contacts" />);
    expect(screen.getByText("Hidden hint")).toHaveClass("sr-only");
  });

  it("uses a deterministic fallback avatar for conversations without an identity", () => {
    render(<ConversationList conversations={people} selectedId="conv-a" onSelect={() => {}} />);
    const avatar = screen.getByRole("button", { name: /Aurora/ }).querySelector(".contact-avatar");
    expect(avatar).toHaveAttribute("data-avatar-kind", "person");
    expect(avatar).toHaveAttribute("data-avatar-color");
  });

  it("binds a full long mixed phone and name title to the conversation tooltip", () => {
    const name = "+1 (202) 555-0147 · Alexandrina Montgomery-Wright and household";
    render(<ConversationList conversations={[{ id: "long-title", name, preview: "Hi", unread: 0 }]} selectedId="long-title" onSelect={() => {}} />);

    const conversation = screen.getByRole("button", { name: `${name} Hi` });
    const title = within(conversation).getByText(name);
    expect(title).toHaveTextContent(name);
    expect(title.closest("b")).toHaveAttribute("title", name);
  });

  it("offers a cancellable inline delete confirmation only for blank draft rows", () => {
    const onDelete = vi.fn();
    const onCancelDelete = vi.fn();
    const draft = { id: "draft", name: "New message", preview: "Draft", unread: 0, recipientlessDraft: true, draftOnly: true };
    const { rerender } = render(<ConversationList conversations={[draft, people[0]]} selectedId="draft" onSelect={() => {}} onDelete={onDelete} onCancelDelete={onCancelDelete} />);

    expect(screen.getByRole("button", { name: "Delete draft for New message" })).toHaveAttribute("data-delete-conversation-id", "draft");
    expect(screen.queryByRole("button", { name: /Delete draft for Aurora/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Delete draft for New message" }));
    expect(onDelete).toHaveBeenCalledWith("draft");
    expect(screen.getByRole("button", { name: "Delete draft for New message" })).toHaveFocus();

    rerender(<ConversationList conversations={[draft]} selectedId="draft" onSelect={() => {}} onDelete={onDelete} onCancelDelete={onCancelDelete} deleteConfirmationId="draft" />);
    const confirmation = screen.getByRole("button", { name: "Confirm delete draft for New message" });
    fireEvent.keyDown(confirmation, { key: "Escape" });
    expect(onCancelDelete).toHaveBeenCalledOnce();
    fireEvent.blur(confirmation);
    expect(onCancelDelete).toHaveBeenCalledTimes(2);

    rerender(<ConversationList conversations={[draft]} selectedId="draft" onSelect={() => {}} onDelete={onDelete} onCancelDelete={onCancelDelete} />);
    fireEvent.keyDown(screen.getByRole("button", { name: "Delete draft for New message" }), { key: "Escape" });
    expect(onCancelDelete).toHaveBeenCalledTimes(2);
  });

  it("does not send Enter during IME composition", () => {
    const sent = vi.fn();
    render(
      <Composer
        draft="こんにちは"
        attachments={[]}
        sendSupported
        onDraftChange={() => {}}
        onSend={sent}
      />,
    );
    fireEvent.keyDown(screen.getByLabelText("Message"), {
      key: "Enter",
      isComposing: true,
    });
    expect(sent).not.toHaveBeenCalled();
  });

  it("keeps a read-only composer focusable without editing or sending", () => {
    const changed = vi.fn();
    const sent = vi.fn();
    render(
      <Composer
        draft="saved text"
        attachments={[]}
        sendSupported
        readOnly
        onDraftChange={changed}
        onSend={sent}
      />,
    );
    const textarea = screen.getByLabelText("Message");
    expect(textarea).toHaveAttribute("readonly");
    textarea.focus();
    expect(textarea).toHaveFocus();
    fireEvent.change(textarea, { target: { value: "edited" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(changed).not.toHaveBeenCalled();
    expect(sent).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(sent).not.toHaveBeenCalled();
  });

  it("keeps the default placeholder and editing unchanged when readOnly is absent", () => {
    const changed = vi.fn();
    render(<Composer draft="" attachments={[]} sendSupported onDraftChange={changed} onSend={() => {}} />);
    const textarea = screen.getByLabelText("Message");
    expect(textarea).toHaveAttribute("placeholder", "Type a message");
    expect(textarea).not.toHaveAttribute("readonly");
    fireEvent.change(textarea, { target: { value: "hi" } });
    expect(changed).toHaveBeenCalledWith("hi");
  });

  it("hides the SMS counter without adding transport controls", () => {
    render(<Composer draft={"a".repeat(161)} attachments={[]} sendSupported onDraftChange={() => {}} onSend={() => {}} gatewaySlot={<span id="gateway-slot" />} hideSmsCounter />);

    expect(document.querySelector("#sms-counter")).toBeNull();
    const toolbar = document.getElementById("composer-toolbar")!;
    expect(toolbar.children).toHaveLength(5);
    expect(toolbar.children[0]).toHaveAttribute("aria-label", "Add attachment");
    expect(toolbar.children[1]).toHaveAttribute("id", "gateway-slot");
    expect(toolbar.children[2]).toHaveClass("composer-toolbar-spacer");
    expect(toolbar.children[3]).toHaveAttribute("id", "shift-enter-hint");
    expect(toolbar.children[4]).toHaveAttribute("aria-label", "Send");
    expect(screen.queryByRole("button", { name: /route|transport|send as/i })).toBeNull();
  });

  it("renders inline status after the gateway slot only when provided", () => {
    const { rerender } = render(
      <Composer
        draft=""
        attachments={[]}
        sendSupported
        onDraftChange={() => {}}
        onSend={() => {}}
        gatewaySlot={<span id="gateway-slot" />}
        inlineStatusSlot={<span id="probe">Saving…</span>}
      />,
    );

    const toolbar = document.getElementById("composer-toolbar")!;
    expect(toolbar.children[0]).toHaveAttribute("aria-label", "Add attachment");
    expect(toolbar.children[1]).toHaveAttribute("id", "gateway-slot");
    expect(toolbar.children[2]).toHaveAttribute("id", "composer-inline-status");
    expect(toolbar.children[2]).toContainElement(document.getElementById("probe"));
    expect(toolbar.children[3]).toHaveClass("composer-toolbar-spacer");
    expect(toolbar.children[toolbar.children.length - 1]).toHaveAttribute("aria-label", "Send");

    rerender(<Composer draft="" attachments={[]} sendSupported onDraftChange={() => {}} onSend={() => {}} gatewaySlot={<span id="gateway-slot" />} />);
    expect(document.getElementById("composer-inline-status")).toBeNull();
  });

  it("exposes the typing sender state on the shared composer", () => {
    render(<Composer draft="" attachments={[]} sendSupported onDraftChange={() => {}} onSend={() => {}} typingSendState="active" />);
    expect(document.getElementById("shared-composer")).toHaveAttribute("data-typing-send", "active");
  });

  it("keeps an empty toolbar spacer while preserving typing sender state", () => {
    render(<Composer draft="" attachments={[]} sendSupported onDraftChange={() => {}} onSend={() => {}} />);

    const slot = document.getElementById("composer-toolbar-spacer");
    expect(slot).toBeInTheDocument();
    expect(slot).toHaveClass("composer-toolbar-spacer");
    expect(slot).toBeEmptyDOMElement();
    expect(slot).toHaveAttribute("aria-hidden", "true");
  });

  it("allows attachment-only sends and explains why sending is unavailable", () => {
    const sent = vi.fn();
    const { rerender } = render(
      <Composer
        draft=""
        attachments={[{ id: "a", name: "a.png", state: "ready" }]}
        sendSupported
        onDraftChange={() => {}}
        onSend={sent}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(sent).toHaveBeenCalledTimes(1);
    rerender(
      <Composer
        draft="hi"
        attachments={[]}
        sendSupported={false}
        unavailableReason="choose a gateway and SIM"
        onDraftChange={() => {}}
        onSend={sent}
      />,
    );
    expect(document.querySelectorAll("#unavailable-hint")).toHaveLength(1);
    expect(screen.getByText("Choose a gateway and SIM.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    rerender(
      <Composer
        draft="hi"
        attachments={[]}
        sendSupported={false}
        gatewaySlot={<span id="unavailable-hint">Gateway unavailable</span>}
        onDraftChange={() => {}}
        onSend={sent}
      />,
    );
    expect(document.querySelectorAll("#unavailable-hint")).toHaveLength(1);
  });

  it("renders titlebar status only when provided", () => {
    const noop = () => {};
    const { rerender } = render(
      <AppTitlebar onMinimize={noop} onMaximize={noop} onClose={noop} status={<span>Status node</span>} />,
    );
    expect(document.getElementById("titlebar-status")).toHaveTextContent("Status node");
    rerender(<AppTitlebar onMinimize={noop} onMaximize={noop} onClose={noop} />);
    expect(document.getElementById("titlebar-status")).not.toBeInTheDocument();
  });

  it("omits the window-control group when the host supplies no window handlers", () => {
    render(<AppTitlebar />);
    expect(document.getElementById("window-controls")).not.toBeInTheDocument();
  });

  it("provides macOS traffic lights and keyboard resizing", () => {
    const resize = vi.fn();
    const resizeTo = vi.fn();
    render(<main data-platform="macos"><AppTitlebar platform="macos" onMinimize={() => {}} onMaximize={() => {}} onClose={() => {}} /><ResizeHandle direction="horizontal" ariaLabel="Resize list" value={280} min={200} max={480} valueUnit="pixels" onResize={resize} onResizeTo={resizeTo} collapsible={{ side: "before", restoreValue: 280 }} /></main>);
    expect(screen.getByRole("button", { name: "Close window" })).toHaveClass("traffic-light");
    const handle = screen.getByRole("separator");
    fireEvent.keyDown(handle, { key: "ArrowLeft" });
    fireEvent.keyDown(handle, { key: "ArrowRight", shiftKey: true });
    fireEvent.keyDown(handle, { key: "Home" });
    fireEvent.keyDown(handle, { key: "Enter" });
    expect(resize).toHaveBeenNthCalledWith(1, -8);
    expect(resize).toHaveBeenNthCalledWith(2, 32);
    expect(resizeTo).toHaveBeenCalledWith(200);
    expect(resizeTo).toHaveBeenCalledWith(0);
  });

  it("renders a native macOS window-controls spacer without HTML traffic lights", () => {
    render(<AppTitlebar platform="macos" nativeWindowControls onMinimize={() => {}} onMaximize={() => {}} onClose={() => {}} />);

    const controls = document.getElementById("window-controls");
    expect(controls).toHaveAttribute("data-native-window-controls");
    expect(controls).toHaveAttribute("aria-hidden", "true");
    expect(controls).toHaveClass("window-controls-macos");
    expect(screen.queryByRole("button", { name: "Close window" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Minimize window" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Maximize window" })).not.toBeInTheDocument();
  });

  it("keeps Windows controls when native window controls are requested", () => {
    render(<AppTitlebar platform="windows" nativeWindowControls onMinimize={() => {}} onMaximize={() => {}} onClose={() => {}} />);

    expect(document.getElementById("window-controls")).toHaveClass("window-controls-windows");
    expect(screen.getByRole("button", { name: "Close window" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Minimize window" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Maximize window" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Maximize window" })).toHaveAttribute("id", "window-maximize");
  });

  it("renders main-window conversation controls and invokes their callbacks", () => {
    const toggleSidebar = vi.fn();
    const newMessage = vi.fn();
    render(<AppTitlebar
      onMinimize={() => {}}
      onMaximize={() => {}}
      onClose={() => {}}
      onToggleSidebar={toggleSidebar}
      sidebarExpanded
      sidebarControls="thread-list"
      onNewMessage={newMessage}
    />);
    const toggle = screen.getByRole("button", { name: "Toggle conversation list" });
    expect(toggle).toHaveAttribute("title", "Toggle conversation list");
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(toggle).toHaveAttribute("aria-controls", "thread-list");
    fireEvent.click(toggle);
    fireEvent.click(screen.getByRole("button", { name: "New conversation" }));
    expect(screen.getByRole("button", { name: "New conversation" }).querySelector("svg")).toHaveClass("lucide-message-square-plus");
    expect(toggleSidebar).toHaveBeenCalledOnce();
    expect(newMessage).toHaveBeenCalledOnce();
  });

  it("renders titlebar actions after the new conversation button", () => {
    render(<AppTitlebar onNewMessage={() => {}} actions={<button type="button" id="titlebar-extra-action">Extra action</button>} />);

    const actions = document.getElementById("titlebar-actions")!;
    expect(actions).toContainElement(document.getElementById("titlebar-extra-action"));
    expect(actions.querySelector('[data-action="new-message"]')?.nextElementSibling).toBe(document.getElementById("titlebar-extra-action"));
  });

  it("renders titlebar actions without built-in conversation controls", () => {
    render(<AppTitlebar actions={<button type="button">Extra action</button>} />);

    expect(document.getElementById("titlebar-actions")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Extra action" })).toBeInTheDocument();
  });

  it("does not render main-window conversation controls in the composer", () => {
    render(<AppTitlebar isComposer onMinimize={() => {}} onMaximize={() => {}} onClose={() => {}} onToggleSidebar={() => {}} onNewMessage={() => {}} actions={<button type="button">Extra action</button>} />);
    expect(document.getElementById("titlebar-actions")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Extra action" })).not.toBeInTheDocument();
  });

  it("renders the view-switch slot in the composer", () => {
    render(<AppTitlebar isComposer viewSwitch={<span id="view-switch-slot">Views</span>} onMinimize={() => {}} onMaximize={() => {}} onClose={() => {}} />);
    const slot = document.getElementById("titlebar-view-switch");
    expect(slot).toHaveClass("titlebar-view-switch");
    expect(slot).toContainElement(document.getElementById("view-switch-slot"));
  });

  it("does not render the view-switch slot outside the composer", () => {
    render(<AppTitlebar viewSwitch={<span id="view-switch-slot">Views</span>} onMinimize={() => {}} onMaximize={() => {}} onClose={() => {}} />);
    expect(document.getElementById("titlebar-view-switch")).not.toBeInTheDocument();
    expect(document.getElementById("view-switch-slot")).not.toBeInTheDocument();
  });

  it("keeps the view-switch wrapper out of the window drag region", () => {
    render(<AppTitlebar isComposer viewSwitch={<span>Views</span>} />);
    expect(document.getElementById("titlebar-view-switch")).not.toHaveAttribute("data-tauri-drag-region");
  });

  it("places the view-switch slot after the spacer and before the status", () => {
    render(<AppTitlebar isComposer viewSwitch={<span>Views</span>} status={<span>Status node</span>} />);
    const spacer = document.querySelector(".titlebar-spacer")!;
    const slot = document.getElementById("titlebar-view-switch")!;
    const status = document.getElementById("titlebar-status")!;
    expect(spacer.nextElementSibling).toBe(slot);
    expect(slot.nextElementSibling).toBe(status);
  });

  it.each(["macos", "windows", "linux"] as const)("places the main search directly after the product on %s", (platform) => {
    render(<AppTitlebar platform={platform} search={<span id="search-slot">Search</span>} />);
    const product = document.querySelector(".titlebar-product")!;
    expect(product.nextElementSibling).toHaveAttribute("id", "search-slot");
    expect(document.querySelector(".titlebar-wordmark")).not.toBeInTheDocument();
  });

  it("keeps the composer wordmark and excludes the main search slot", () => {
    render(<AppTitlebar isComposer title="Aurora" search={<span id="search-slot">Search</span>} />);
    expect(document.getElementById("search-slot")).not.toBeInTheDocument();
    expect(document.querySelector(".titlebar-wordmark")).toHaveTextContent("Aurora");
  });

  it.each(["rail", "titlebar"] as const)("renders %s navigation buttons with badges and view behavior", (orientation) => {
    const onView = vi.fn();
    const onToggleList = vi.fn();
    render(<NavButtons
      orientation={orientation}
      activeView="conversations"
      onView={onView}
      onToggleList={onToggleList}
      listCollapsed={false}
      threadListId="thread-list"
      notificationUnread={100}
      contactsPending={100}
    />);
    const navigation = screen.getByRole("navigation", { name: "Main navigation" });
    const conversations = screen.getByRole("button", { name: "Conversations" });
    expect(navigation).toHaveAttribute("data-orientation", orientation);
    expect(conversations).toHaveAttribute("aria-current", "page");
    expect(conversations).toHaveAttribute("aria-expanded", "true");
    expect(conversations).toHaveAttribute("aria-controls", "thread-list");
    expect(screen.getByRole("button", { name: "Contacts, 100 pending" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Notifications, 100 unread" })).toBeInTheDocument();
    expect(screen.getAllByText("99+")).toHaveLength(2);
    fireEvent.click(conversations);
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(onToggleList).toHaveBeenCalledOnce();
    expect(onView).toHaveBeenCalledWith("settings");
    if (orientation === "titlebar") expect(navigation).toHaveAttribute("id", "titlebar-navigation");
    else expect(navigation).not.toHaveAttribute("id");
  });

  it("places titlebar navigation after status on macOS and first on Windows and Linux", () => {
    const navigation = <NavButtons orientation="titlebar" activeView="conversations" onView={() => {}} />;
    const { rerender } = render(<AppTitlebar platform="macos" status={<span>Status node</span>} navigation={navigation} />);
    const titlebar = document.getElementById("desktop-titlebar")!;
    const titlebarNavigation = document.getElementById("titlebar-navigation")!;
    expect(titlebar).toHaveAttribute("data-navigation-placement", "trailing");
    expect(titlebar.lastElementChild).toBe(titlebarNavigation);
    expect(titlebarNavigation.previousElementSibling).toHaveAttribute("id", "titlebar-status");
    expect(titlebarNavigation).not.toHaveAttribute("data-tauri-drag-region");

    rerender(<AppTitlebar platform="windows" navigation={navigation} />);
    expect(titlebar).toHaveAttribute("data-navigation-placement", "leading");
    expect(titlebar.firstElementChild).toBe(document.getElementById("titlebar-navigation"));

    rerender(<AppTitlebar platform="linux" navigation={navigation} />);
    expect(titlebar).toHaveAttribute("data-navigation-placement", "leading");
    expect(titlebar.firstElementChild).toBe(document.getElementById("titlebar-navigation"));
  });

  it("renders the hosted account link after the status and before trailing navigation", () => {
    const navigation = <NavButtons orientation="titlebar" activeView="conversations" onView={() => {}} />;
    render(<AppTitlebar platform="macos" accountUrl="https://account.example.test/account" status={<span>Status node</span>} navigation={navigation} />);
    const link = screen.getByRole("link", { name: "Account (opens in a new tab)" });
    expect(link).toHaveAttribute("id", "titlebar-account-link");
    expect(link).toHaveAttribute("href", "https://account.example.test/account");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(link).toHaveAttribute("title", "Manage your account");
    expect(link.querySelector("svg.lucide-user")).toBeInTheDocument();
    expect(link.querySelector("svg.lucide-external-link")).toBeInTheDocument();
    expect(link.previousElementSibling).toHaveAttribute("id", "titlebar-status");
    expect(link.nextElementSibling).toHaveAttribute("id", "titlebar-navigation");
  });

  it("keeps the hosted account link outside the conversation controls", () => {
    render(<AppTitlebar accountUrl="https://account.example.test/account" onNewMessage={() => {}} />);
    const link = document.getElementById("titlebar-account-link")!;
    expect(document.getElementById("titlebar-actions")).not.toContainElement(link);
    expect(document.querySelector(".titlebar-spacer")!.nextElementSibling).toBe(link);
  });

  it("omits the hosted account link without a URL and in the composer", () => {
    const { rerender } = render(<AppTitlebar />);
    expect(document.getElementById("titlebar-account-link")).not.toBeInTheDocument();
    rerender(<AppTitlebar isComposer accountUrl="https://account.example.test/account" />);
    expect(document.getElementById("titlebar-account-link")).not.toBeInTheDocument();
  });

  it("ignores titlebar navigation in the composer", () => {
    render(<AppTitlebar isComposer platform="macos" navigation={<NavButtons orientation="titlebar" activeView="conversations" onView={() => {}} />} />);
    expect(document.getElementById("titlebar-navigation")).not.toBeInTheDocument();
    expect(document.getElementById("desktop-titlebar")).not.toHaveAttribute("data-navigation-placement");
  });

  it("keeps the desktop rail navigation when Panel uses shared nav buttons", () => {
    render(<Panel activeView="conversations" onView={() => {}} threadListId="thread-list" />);
    const rail = document.getElementById("desktop-rail");
    expect(rail).toBeInTheDocument();
    expect(within(rail!).getByRole("navigation", { name: "Main navigation" })).toHaveAttribute("data-orientation", "rail");
  });

  it("does not end a drag when its parent rerenders", () => {
    const ended = vi.fn();
    const resize = vi.fn();
    const { rerender } = render(
      <ResizeHandle
        direction="horizontal"
        ariaLabel="Resize list"
        value={280}
        min={200}
        max={480}
        valueUnit="pixels"
        onResize={resize}
        onResizeTo={() => {}}
        onResizeEnd={ended}
      />,
    );
    const handle = screen.getByRole("separator") as HTMLDivElement;
    handle.setPointerCapture = vi.fn();
    handle.hasPointerCapture = vi.fn(() => true);
    handle.releasePointerCapture = vi.fn();
    fireEvent.pointerDown(handle, { pointerId: 1, clientX: 100 });
    rerender(
      <ResizeHandle
        direction="horizontal"
        ariaLabel="Resize list"
        value={281}
        min={200}
        max={480}
        valueUnit="pixels"
        onResize={resize}
        onResizeTo={() => {}}
        onResizeEnd={() => ended()}
      />,
    );
    expect(ended).not.toHaveBeenCalled();
    fireEvent.pointerUp(handle, { pointerId: 1, clientX: 101 });
    expect(ended).toHaveBeenCalledOnce();
  });

  it("counts SMS characters only as text approaches the limit", () => {
    const { rerender } = render(<Composer draft={"a".repeat(135)} attachments={[]} sendSupported onDraftChange={() => {}} onSend={() => {}} />);
    expect(screen.queryByLabelText("SMS character count")).not.toBeInTheDocument();
    rerender(<Composer draft={"a".repeat(161)} attachments={[]} sendSupported onDraftChange={() => {}} onSend={() => {}} />);
    expect(screen.getByLabelText("SMS character count")).toHaveTextContent("2 SMS · 145 left");
    rerender(<Composer draft={"😀".repeat(60)} attachments={[]} sendSupported onDraftChange={() => {}} onSend={() => {}} />);
    expect(screen.getByLabelText("SMS character count")).toHaveTextContent("2 SMS · 14 left");
    rerender(<Composer draft={"a".repeat(160)} attachments={[{ id: "a", name: "a.png", state: "ready" }]} sendSupported onDraftChange={() => {}} onSend={() => {}} />);
    expect(screen.queryByLabelText("SMS character count")).not.toBeInTheDocument();
  });

  it("caps composer auto-grow at the configured height and defaults to 176px", ({ onTestFinished }) => {
    const original = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "scrollHeight");
    onTestFinished(() => {
      if (original) Object.defineProperty(HTMLTextAreaElement.prototype, "scrollHeight", original);
      else Reflect.deleteProperty(HTMLTextAreaElement.prototype, "scrollHeight");
    });
    Object.defineProperty(HTMLTextAreaElement.prototype, "scrollHeight", {
      configurable: true,
      get: () => 240,
    });
    const props = {
      draft: "Message",
      attachments: [],
      sendSupported: true,
      onDraftChange: () => {},
      onSend: () => {},
    };
    const { rerender } = render(<Composer {...props} maxAutoGrowHeight={100} />);
    expect(screen.getByLabelText("Message")).toHaveStyle({ height: "100px" });

    rerender(<Composer {...props} />);
    expect(screen.getByLabelText("Message")).toHaveStyle({ height: "176px" });
  });

  it("uses panel-specific placeholders without a size attribute", () => {
    const { unmount } = renderRecipientPanel();
    expect(screen.getByLabelText("Recipients")).toHaveAttribute("placeholder", "Name or phone number");
    expect(screen.getByLabelText("Recipients")).not.toHaveAttribute("size");
    unmount();
    renderRecipientPanel({ recipients: [{ id: "one", label: "One" }] });
    expect(screen.getByLabelText("Recipients")).toHaveAttribute("placeholder", "Add another");
  });

  it("keeps only recipients in the inline list and the input outside both variants' lists", () => {
    const { container, unmount } = renderRecipientPanel({ recipients: [{ id: "one", label: "One" }, { id: "two", label: "Two" }] });
    const list = container.querySelector("#recipient-chips")!;
    expect(list).toHaveAttribute("role", "list");
    expect(list.querySelector("[data-recipient-id='one']")).toBeInTheDocument();
    expect(list.querySelector("[data-recipient-id='two']")).toBeInTheDocument();
    expect(list.querySelectorAll("li")).toHaveLength(2);
    list.querySelectorAll("li").forEach((item) => expect(item).toHaveAttribute("role", "listitem"));
    expect(list).not.toContainElement(screen.getByLabelText("Recipients"));
    unmount();
    const standalone = render(<RecipientChipInput variant="standalone" recipients={[]} onCommit={() => {}} />);
    expect(standalone.container.querySelector("ul")).not.toContainElement(screen.getByLabelText("Recipients"));
  });

  it("reports bottom clearance only after measurement and when it changes", () => {
    const changed = vi.fn();
    const { rerender } = renderRecipientPanel({ position: null, onBottomClearanceChange: changed }, true);
    expect(changed).toHaveBeenLastCalledWith(48);
    rerender(<div id="conversation-stage"><div id="recipient-rail-layer"><RecipientPanel
      recipients={[]} onCommit={() => {}} position={{ x: 20, y: 10 }} onPositionChange={() => {}}
      onBottomClearanceChange={changed}
    /></div></div>);
    expect(changed).toHaveBeenLastCalledWith(0);
    expect(changed).toHaveBeenCalledTimes(2);
  });

  it("renders stage status before bounds are measured", () => {
    const changed = vi.fn();
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0, x: 0, y: 0, toJSON: () => ({}),
    } as DOMRect);
    const { container } = render(<div id="recipient-rail-layer"><RecipientPanel
      recipients={[]} onCommit={() => {}} position={null} onPositionChange={() => {}}
      stageStatus={<span>Loading</span>} onBottomClearanceChange={changed}
    /></div>);
    expect(container.querySelector("#recipient-stage-status")).toHaveTextContent("Loading");
    expect(changed).not.toHaveBeenCalled();
  });

  it("places the stage status in the larger gap and omits it when unset", () => {
    const { container, unmount } = renderRecipientPanel({ stageStatus: <span role="status">Loading</span> }, true);
    const status = container.querySelector("#recipient-stage-status");
    expect(status).toHaveStyle({ top: "145px" });
    expect(status).not.toHaveAttribute("data-fits", "false");
    expect(screen.getByRole("status")).toHaveTextContent("Loading");
    unmount();
    const withoutStatus = renderRecipientPanel({}, true);
    expect(withoutStatus.container.querySelector("#recipient-stage-status")).not.toBeInTheDocument();
  });

  it("hides a measured stage status when neither gap fits", () => {
    const { container } = renderRecipientPanel({ position: { x: 20, y: 20 }, stageStatus: <span>Loading</span> }, true);
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const height = this.id === "recipient-rail-layer" ? 80 : 40;
      return { width: 400, height, top: 0, left: 0, right: 400, bottom: height, x: 0, y: 0, toJSON: () => ({}) } as DOMRect;
    });
    fireEvent(window, new Event("resize"));
    const status = container.querySelector("#recipient-stage-status")!;
    expect(status).toHaveAttribute("data-fits", "false");
  });

  it("formats a pending recipient without committing until a commit action", () => {
    const committed = vi.fn();
    renderRecipientPanel({ onCommit: committed });
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "2025550100" } });
    expect(committed).not.toHaveBeenCalled();
    expect(input).toHaveValue("(202) 555-0100");
    fireEvent.keyDown(input, { key: "," });
    expect(committed).toHaveBeenCalledWith(["+12025550100"]);
  });

  it("commits canonical recipients on Enter, blur, and separated paste without duplicates", () => {
    const committed = vi.fn();
    const { rerender } = renderRecipientPanel({ recipients: [{ id: "one", label: "One" }], onCommit: committed });
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "2025550100;+12025550100" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(committed).toHaveBeenLastCalledWith(["one", "+12025550100"]);
    rerender(<div id="conversation-stage"><RecipientPanel recipients={[{ id: "one", label: "One" }, { id: "+12025550100", label: "+12025550100" }]} onCommit={committed} position={{ x: 20, y: 30 }} onPositionChange={() => {}} /></div>);
    fireEvent.change(input, { target: { value: "2025550101" } });
    fireEvent.blur(input);
    expect(committed).toHaveBeenLastCalledWith(["one", "+12025550100", "+12025550101"]);
    fireEvent.paste(input, { clipboardData: { getData: () => "2025550102, 2025550103" } });
    expect(committed).toHaveBeenLastCalledWith(["one", "+12025550100", "+12025550102"]);
    expect(input).toHaveValue("2025550103");
  });

  it("retains an invalid recipient batch without committing a valid subset", () => {
    const committed = vi.fn();
    renderRecipientPanel({ onCommit: committed });
    const input = screen.getByLabelText("Recipients");
    fireEvent.paste(input, { clipboardData: { getData: () => "2025550100, invalid" } });
    expect(committed).not.toHaveBeenCalled();
    expect(input).toHaveValue("2025550100, invalid");
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(screen.getByRole("alert")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "2025550100" } });
    expect(input).not.toHaveAttribute("aria-invalid");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(committed).toHaveBeenCalledWith(["+12025550100"]);
  });

  it("retains a rejected delimiter-terminated recipient paste as pending input", () => {
    const committed = vi.fn();
    const pending = vi.fn();
    renderRecipientPanel({
      recipients: [{ id: "+12025550199", label: "+12025550199" }],
      onCommit: committed,
      onPendingChange: pending,
    });
    const input = screen.getByLabelText("Recipients");
    fireEvent.paste(input, { clipboardData: { getData: () => "2025550123,not-a-phone," } });
    expect(committed).not.toHaveBeenCalled();
    expect(input).toHaveValue("2025550123,not-a-phone,");
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(pending).toHaveBeenLastCalledWith(true);
  });

  it("deduplicates new recipient formats against existing canonical and legacy ids", () => {
    const committed = vi.fn();
    renderRecipientPanel({
      recipients: [
        { id: "+12025550100", label: "+12025550100" },
        { id: "2025550101", label: "Legacy" },
      ],
      onCommit: committed,
    });
    const input = screen.getByLabelText("Recipients");
    expect(screen.getByText("(202) 555-0100")).toBeInTheDocument();
    expect(screen.getByText("Legacy")).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "(202) 555-0100; +1 202 555 0101" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(committed).not.toHaveBeenCalled();
  });

  it("preserves equivalent loaded recipient ids while appending a new canonical id", () => {
    const committed = vi.fn();
    renderRecipientPanel({
      recipients: [
        { id: "2025550100", label: "Legacy" },
        { id: "+12025550100", label: "Canonical" },
      ],
      onCommit: committed,
    });
    const input = screen.getByLabelText("Recipients");
    fireEvent.blur(input);
    expect(committed).not.toHaveBeenCalled();
    fireEvent.change(input, { target: { value: "2025550102" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(committed).toHaveBeenCalledWith(["2025550100", "+12025550100", "+12025550102"]);
  });

  it("does not trap Backspace at leading phone-number formatting characters", () => {
    renderRecipientPanel();
    const input = screen.getByLabelText("Recipients") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "(" } });
    input.setSelectionRange(1, 1);
    const openingParen = new KeyboardEvent("keydown", { key: "Backspace", cancelable: true, bubbles: true });
    act(() => input.dispatchEvent(openingParen));
    expect(openingParen.defaultPrevented).toBe(false);

    fireEvent.change(input, { target: { value: "+" } });
    input.setSelectionRange(1, 1);
    const plus = new KeyboardEvent("keydown", { key: "Backspace", cancelable: true, bubbles: true });
    act(() => input.dispatchEvent(plus));
    expect(plus.defaultPrevented).toBe(false);
  });

  it("removes the preceding digit when Backspace follows phone-number punctuation", () => {
    renderRecipientPanel();
    const input = screen.getByLabelText("Recipients") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "2025550100" } });
    input.setSelectionRange(6, 6);
    const punctuation = new KeyboardEvent("keydown", { key: "Backspace", cancelable: true, bubbles: true });
    act(() => input.dispatchEvent(punctuation));
    expect(punctuation.defaultPrevented).toBe(true);
    expect((input.value.match(/\d/g) ?? [])).toHaveLength(9);
    expect(input).not.toHaveValue("(202) 555-0100");
  });

  it("reports pending recipient text without emitting a cleanup callback", () => {
    const pending = vi.fn();
    const { unmount } = renderRecipientPanel({ onPendingChange: pending });
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "202" } });
    expect(pending).toHaveBeenLastCalledWith(true);
    fireEvent.change(input, { target: { value: "" } });
    expect(pending).toHaveBeenLastCalledWith(false);
    const calls = pending.mock.calls.length;
    unmount();
    expect(pending).toHaveBeenCalledTimes(calls);
  });

  it("removes recipient chips by Backspace and their remove button", () => {
    const committed = vi.fn();
    renderRecipientPanel({ recipients: [{ id: "one", label: "One" }, { id: "two", label: "Two" }], onCommit: committed });
    const input = screen.getByLabelText("Recipients");
    fireEvent.keyDown(input, { key: "Backspace" });
    expect(committed).toHaveBeenLastCalledWith(["one"]);
    fireEvent.click(screen.getByRole("button", { name: "Remove One" }));
    expect(committed).toHaveBeenLastCalledWith(["two"]);
    expect(input).toHaveFocus();
  });

  it("removes the last chip by its stored id with an empty recipient commit", () => {
    const committed = vi.fn();
    renderRecipientPanel({ recipients: [{ id: "legacy-id", label: "(202) 555-0100" }], onCommit: committed });
    fireEvent.click(screen.getByRole("button", { name: "Remove (202) 555-0100" }));
    expect(committed).toHaveBeenCalledWith([]);
  });

  it("keeps pending recipient input when removing a chip", () => {
    const committed = vi.fn();
    renderRecipientPanel({ recipients: [{ id: "legacy-id", label: "Aurora" }], onCommit: committed });
    const input = screen.getByLabelText("Recipients");
    input.focus();
    fireEvent.change(input, { target: { value: "202" } });
    fireEvent.pointerDown(screen.getByRole("button", { name: "Remove Aurora" }));
    fireEvent.blur(input, { relatedTarget: screen.getByRole("button", { name: "Remove Aurora" }) });
    fireEvent.click(screen.getByRole("button", { name: "Remove Aurora" }));
    expect(committed).toHaveBeenCalledWith([]);
    expect(input).toHaveValue("(202)");
  });

  it("moves recipients by exact pixels with arrow keys while preserving focus and pending input", () => {
    const changed = vi.fn();
    renderRecipientPanel({ onPositionChange: changed });
    const input = screen.getByLabelText("Recipients");
    const grip = screen.getByRole("button", { name: "Move recipients panel" });
    input.focus();
    fireEvent.change(input, { target: { value: "uncommitted" } });
    fireEvent.keyDown(grip, { key: "ArrowDown", shiftKey: true });
    expect(changed).toHaveBeenCalledWith({ x: 20, y: 62 });
    expect(input).toHaveFocus();
    expect(input).toHaveValue("uncommitted");
  });

  it("previews exact free pointer positions, persists on release, and reverts cancellation", () => {
    const changed = vi.fn();
    renderRecipientPanel({ onPositionChange: changed });
    const grip = screen.getByRole("button", { name: "Move recipients panel" });
    firePointer(grip, "pointerdown", 1, 100, 100);
    firePointer(grip, "pointermove", 1, 137, 153);
    expect(document.getElementById("draft-recipients")).toHaveStyle({ left: "57px", top: "83px" });
    firePointer(grip, "pointerup", 1, 137, 153);
    expect(changed).toHaveBeenLastCalledWith({ x: 57, y: 83 });
    firePointer(grip, "pointerdown", 2, 100, 100);
    firePointer(grip, "pointermove", 2, 180, 180);
    firePointer(grip, "pointercancel", 2, 180, 180);
    expect(changed).toHaveBeenCalledTimes(1);
    expect(document.getElementById("draft-recipients")).toHaveStyle({ left: "20px", top: "30px" });
  });

  it("clamps rendered and keyboard positions to the stage bounds", () => {
    const changed = vi.fn();
    renderRecipientPanel({ position: { x: 900, y: 900 }, onPositionChange: changed });
    const panel = document.getElementById("draft-recipients");
    expect(panel).toHaveStyle({ left: "240px", top: "260px" });
    fireEvent.keyDown(screen.getByRole("button", { name: "Move recipients panel" }), { key: "ArrowRight" });
    expect(changed).toHaveBeenCalledWith({ x: 240, y: 260 });
  });

  it("uses the rail layer as a hard bottom stop for pointer and keyboard movement", () => {
    const changed = vi.fn();
    renderRecipientPanel({ onPositionChange: changed }, true);
    const grip = screen.getByRole("button", { name: "Move recipients panel" });
    firePointer(grip, "pointerdown", 1, 100, 100);
    firePointer(grip, "pointermove", 1, 100, 500);
    expect(document.getElementById("draft-recipients")).toHaveStyle({ top: "180px" });
    firePointer(grip, "pointerup", 1, 100, 500);
    expect(changed).toHaveBeenLastCalledWith({ x: 20, y: 180 });
    fireEvent.keyDown(grip, { key: "ArrowDown" });
    expect(changed).toHaveBeenLastCalledWith({ x: 20, y: 180 });
  });

  it("clamps to layer and panel resize geometry without persisting", () => {
    let layerHeight = 220;
    let panelHeight = 40;
    const rect = (width: number, height: number) => ({
      width, height, top: 0, left: 0, right: width, bottom: height, x: 0, y: 0,
      toJSON: () => ({}),
    }) as DOMRect;
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      if (this.id === "conversation-stage") return rect(400, 300);
      if (this.id === "recipient-rail-layer") return rect(400, layerHeight);
      return rect(160, panelHeight);
    });
    const changed = vi.fn();
    const { rerender } = render(<div id="conversation-stage"><div id="recipient-rail-layer"><RecipientPanel recipients={[]} onCommit={() => {}} position={{ x: 20, y: 180 }} onPositionChange={changed} /></div></div>);
    layerHeight = 120;
    panelHeight = 80;
    rerender(<div id="conversation-stage"><div id="recipient-rail-layer"><RecipientPanel recipients={[{ id: "one", label: "One" }]} onCommit={() => {}} position={{ x: 20, y: 180 }} onPositionChange={changed} /></div></div>);
    expect(document.getElementById("draft-recipients")).toHaveStyle({ top: "40px" });
    expect(changed).not.toHaveBeenCalled();
  });

  it("preserves a supplied position until geometry is measurable", () => {
    render(<div id="conversation-stage"><RecipientPanel
      recipients={[]}
      onCommit={() => {}}
      position={{ x: 37, y: 53 }}
      onPositionChange={() => {}}
    /></div>);
    expect(document.getElementById("draft-recipients")).toHaveStyle({ left: "37px", top: "53px" });
  });

  it("uses controlled keyboard updates and clamps later resizes without persisting them", () => {
    let stageWidth = 400;
    let stageHeight = 300;
    const rect = (width: number, height: number) => ({
      width, height, top: 0, left: 0, right: width, bottom: height, x: 0, y: 0,
      toJSON: () => ({}),
    }) as DOMRect;
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      return this.id === "conversation-stage" ? rect(stageWidth, stageHeight) : rect(160, 40);
    });
    const changed = vi.fn();
    const { rerender } = render(<div id="conversation-stage"><RecipientPanel recipients={[]} onCommit={() => {}} position={{ x: 20, y: 30 }} onPositionChange={changed} /></div>);
    fireEvent.keyDown(screen.getByRole("button", { name: "Move recipients panel" }), { key: "ArrowRight" });
    expect(changed).toHaveBeenCalledWith({ x: 28, y: 30 });
    stageWidth = 200;
    stageHeight = 120;
    rerender(<div id="conversation-stage"><RecipientPanel recipients={[{ id: "one", label: "One" }]} onCommit={() => {}} position={{ x: 300, y: 200 }} onPositionChange={changed} /></div>);
    expect(document.getElementById("draft-recipients")).toHaveStyle({ left: "40px", top: "80px" });
    expect(changed).toHaveBeenCalledTimes(1);
  });

  it("accumulates batched keyboard movements before a controlled rerender", () => {
    const changed = vi.fn();
    renderRecipientPanel({ onPositionChange: changed });
    const grip = screen.getByRole("button", { name: "Move recipients panel" });
    act(() => {
      fireEvent.keyDown(grip, { key: "ArrowRight" });
      fireEvent.keyDown(grip, { key: "ArrowRight" });
    });
    expect(changed).toHaveBeenNthCalledWith(1, { x: 28, y: 30 });
    expect(changed).toHaveBeenNthCalledWith(2, { x: 36, y: 30 });
  });

  it("moves from the released pointer position before its controlled rerender", () => {
    const changed = vi.fn();
    renderRecipientPanel({ onPositionChange: changed });
    const grip = screen.getByRole("button", { name: "Move recipients panel" });
    act(() => {
      firePointer(grip, "pointerdown", 1, 100, 100);
      firePointer(grip, "pointermove", 1, 137, 153);
      firePointer(grip, "pointerup", 1, 137, 153);
      fireEvent.keyDown(grip, { key: "ArrowRight" });
    });
    expect(changed).toHaveBeenNthCalledWith(1, { x: 57, y: 83 });
    expect(changed).toHaveBeenNthCalledWith(2, { x: 65, y: 83 });
  });

  it("validates finite nonnegative recipient positions", () => {
    expect(isRecipientPosition({ x: 0, y: 12 })).toBe(true);
    expect(isRecipientPosition({ x: Number.NaN, y: 0 })).toBe(false);
    expect(isRecipientPosition({ x: -1, y: 0 })).toBe(false);
    expect(isRecipientPosition({ x: 0, y: Infinity })).toBe(false);
  });
});

describe("installOverlayScrollbars", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows a thumb while scrolling and hides it after the final scroll", () => {
    vi.useFakeTimers();
    const target = document.createElement("div");
    document.body.append(target);
    const cleanup = installOverlayScrollbars(document);

    fireEvent.scroll(target);
    expect(target).toHaveAttribute("data-scrolling", "true");
    vi.advanceTimersByTime(999);
    expect(target).toHaveAttribute("data-scrolling", "true");
    vi.advanceTimersByTime(1);
    expect(target).not.toHaveAttribute("data-scrolling");

    cleanup();
    target.remove();
  });

  it("resets each target's hide timer after another scroll", () => {
    vi.useFakeTimers();
    const target = document.createElement("div");
    document.body.append(target);
    const cleanup = installOverlayScrollbars(document);

    fireEvent.scroll(target);
    vi.advanceTimersByTime(750);
    fireEvent.scroll(target);
    vi.advanceTimersByTime(250);
    expect(target).toHaveAttribute("data-scrolling", "true");
    vi.advanceTimersByTime(750);
    expect(target).not.toHaveAttribute("data-scrolling");

    cleanup();
    target.remove();
  });

  it("ignores programmatic scrolling", () => {
    const target = document.createElement("div");
    target.setAttribute("data-scroll-programmatic", "");
    document.body.append(target);
    const cleanup = installOverlayScrollbars(document);

    fireEvent.scroll(target);
    expect(target).not.toHaveAttribute("data-scrolling");

    cleanup();
    target.remove();
  });

  it("removes its listener, timers, and active attributes during cleanup", () => {
    vi.useFakeTimers();
    const target = document.createElement("div");
    document.body.append(target);
    const cleanup = installOverlayScrollbars(document);

    fireEvent.scroll(target);
    cleanup();
    expect(target).not.toHaveAttribute("data-scrolling");
    fireEvent.scroll(target);
    expect(target).not.toHaveAttribute("data-scrolling");

    target.remove();
  });
});

describe("contact recipient discovery", () => {
  const sol = [
    { id: "+12025550160", label: "Sol Rivera", detail: "mobile · (202) 555-0160" },
    { id: "+12025550161", label: "Sol Rivera", detail: "work · (202) 555-0161" },
  ];
  const duplicateAddressSuggestions = [
    { id: "+12025550160", rowId: '["book-a","contact-a","phone-a"]', label: "Ada One", detail: "home · (202) 555-0160" },
    { id: "+12025550160", rowId: '["book-b","contact-b","phone-b"]', label: "Ada Two", detail: "work · (202) 555-0160" },
  ];

  it("keeps duplicate-address suggestion rows stable across reorders without changing the committed address", async () => {
    const committed = vi.fn();
    const chosen = vi.fn();
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    let results = duplicateAddressSuggestions;
    renderRecipientPanel({
      onCommit: committed,
      onSuggestionChosen: chosen,
      searchContacts: async () => results,
    });
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "Ada" } });
    const firstOptions = await screen.findAllByRole("option");
    const firstIds = firstOptions.map((option) => option.id);
    expect(new Set(firstIds).size).toBe(2);

    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(input).toHaveAttribute("aria-activedescendant", firstIds[1]);
    fireEvent.mouseDown(firstOptions[1]);
    expect(chosen).toHaveBeenLastCalledWith(duplicateAddressSuggestions[1]);
    expect(committed).toHaveBeenLastCalledWith(["+12025550160"]);

    results = [...duplicateAddressSuggestions].reverse();
    fireEvent.change(input, { target: { value: "Ada" } });
    const reorderedOptions = await screen.findAllByRole("option");
    expect(reorderedOptions[0].id).toBe(firstIds[1]);
    fireEvent.mouseDown(reorderedOptions[1]);
    expect(chosen).toHaveBeenLastCalledWith(duplicateAddressSuggestions[0]);
    expect(committed).toHaveBeenLastCalledWith(["+12025550160"]);
    expect(consoleError).not.toHaveBeenCalled();
  });

  it("offers every phone of a matching contact and commits the chosen phone address", async () => {
    const committed = vi.fn();
    const chosen = vi.fn();
    const search = vi.fn(async (query: string) => (query.toLowerCase().startsWith("sol") ? sol : []));
    renderRecipientPanel({ onCommit: committed, searchContacts: search, onSuggestionChosen: chosen });
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "Sol" } });
    const options = await screen.findAllByRole("option");
    expect(options).toHaveLength(2);
    expect(screen.getByRole("listbox", { name: "Contact suggestions" })).toBeInTheDocument();
    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(committed).toHaveBeenCalledWith(["+12025550161"]);
    expect(chosen).toHaveBeenCalledWith(sol[1]);
    expect(input).toHaveValue("");
  });

  it("keeps a complete typed number as the recipient even when contacts match", async () => {
    const committed = vi.fn();
    renderRecipientPanel({ onCommit: committed, searchContacts: async () => sol });
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "2025550199" } });
    await screen.findAllByRole("option");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(committed).toHaveBeenCalledWith(["+12025550199"]);
  });

  it("ignores a stale search response that resolves after a newer query", async () => {
    let resolveOld: (value: typeof sol) => void = () => {};
    const search = vi.fn((query: string) =>
      query === "So" ? new Promise<typeof sol>((resolve) => { resolveOld = resolve; }) : Promise.resolve([sol[0]]),
    );
    renderRecipientPanel({ searchContacts: search });
    const input = screen.getByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "So" } });
    await vi.waitFor(() => expect(search).toHaveBeenCalledWith("So"));
    fireEvent.change(input, { target: { value: "Sol" } });
    expect(await screen.findAllByRole("option")).toHaveLength(1);
    await act(async () => resolveOld(sol));
    expect(screen.getAllByRole("option")).toHaveLength(1);
  });
});

describe("Composer toolbar action slot", () => {
  it("draws supplied toolbar actions after Add attachment and never sends", () => {
    const onSend = vi.fn();
    render(<Composer attachments={[]} draft="" sendSupported onDraftChange={() => {}} onSend={onSend} onAddAttachment={() => {}} toolbarActionsSlot={<button type="button" data-composer-action="com.example.notes/template" aria-label="Template (Notes)">T</button>} />);
    const toolbar = document.getElementById("composer-toolbar");
    const buttons = Array.from(toolbar?.querySelectorAll("button") ?? []);
    expect(buttons.map(button => button.getAttribute("aria-label"))[0]).toBe("Add attachment");
    expect(buttons.map(button => button.getAttribute("aria-label"))[1]).toBe("Template (Notes)");
    expect(onSend).not.toHaveBeenCalled();
  });
});
