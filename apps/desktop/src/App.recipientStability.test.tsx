import "@testing-library/jest-dom/vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { bridge } from "./bridge/bridge";
import { deferred, openComposerWindow, type } from "./test-support/appFixtures";
import { cleanupAppTest, resetAppStorage } from "./test-support/appSetup";
import { createHost, installAppHost, MMS_SIM } from "./test-support/appHost";
import { conversationWireDefaults } from "./test-support/conversationWireDefaults";

type Host = ReturnType<typeof createHost>;
type Draft = ReturnType<Host["save"]>;
type LoadedSnapshot = ReturnType<Host["load"]>;

let host: Host;

const draftFor = (conversationId: string, recipientIds: string[], revision = "1"): Draft => ({
  id: `draft-${conversationId}`,
  conversationId,
  text: "",
  recipientIds,
  attachmentIds: [],
  revision,
});

/** Registers the destination the way the native store reports it after a move: a draft-only slot with the saved recipients. */
const movedDraft = (conversationId: string, recipientIds: string[]): Draft => {
  const draft = draftFor(conversationId, recipientIds, "2");
  host.drafts.set(conversationId, draft);
  return draft;
};

const addRecipient = (address: string) => {
  const input = screen.getByLabelText("Recipients");
  fireEvent.change(input, { target: { value: address } });
  fireEvent.keyDown(input, { key: "Enter" });
};

const findNewConversationAction = async () => {
  const action = within(document.getElementById("desktop-titlebar")!).getByRole("button", { name: "New conversation" });
  await waitFor(() => expect(action).toBeEnabled());
  return action;
};

/** Starts a new compose and commits its first recipient, leaving the draft at conv-new-1. */
const startComposeWithRecipient = async (address: string) => {
  fireEvent.click(await findNewConversationAction());
  await screen.findByLabelText("Recipients");
  addRecipient(address);
  await waitFor(() => expect(host.drafts.get("conv-new-1")?.recipientIds).toHaveLength(1));
};

const messageList = () => document.getElementById("message-list");

const deferredLoadFor = (conversationId: string) => {
  const pending = deferred<LoadedSnapshot>();
  vi.mocked(bridge.load_state).mockImplementation(async (id) => (id === conversationId ? pending.promise : host.load(id)));
  return pending;
};

const listeners: Parameters<typeof installAppHost>[1] = {
  lifecycle: () => {},
  lifecycleFinished: () => {},
  subscribe: () => {},
  drafts: () => {},
  lifecycleDispose: () => {},
  lifecycleFinishedDispose: () => {},
  draftDispose: () => {},
  hintListeners: new Set(),
};

beforeEach(() => {
  resetAppStorage();
  vi.restoreAllMocks();
  host = createHost();
  host.gateways = [MMS_SIM];
  installAppHost(host, listeners);
});

afterEach(() => {
  cleanupAppTest();
  vi.useRealTimers();
});

describe("recipient stage stability across a draft move", () => {
  it("hides source bubbles on commit and reveals destination bubbles without remounting the composer", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.drafts.set("river", draftFor("river", ["+12025550101"]));
    host.conversations[0] = { ...host.conversations[0], draftOnly: true };
    openComposerWindow("aurora");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const panel = document.getElementById("draft-recipients");
    const input = screen.getByLabelText("Recipients");
    const composer = document.getElementById("composer-textarea");
    const destination = deferredLoadFor("river");
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => save.promise);
    addRecipient("+1 202 555 0101");
    expect(screen.queryByText("Hello from Aurora")).toBeNull();
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalled());
    await act(async () => save.resolve(movedDraft("river", ["+12025550100", "+12025550101"])));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river"));
    await act(async () => destination.resolve(host.load("river")));
    await screen.findByText("Hello from River");
    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(input);
    expect(document.getElementById("composer-textarea")).toBe(composer);
  });

  it("shows the history indicator exactly at 250ms", async () => {
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => save.promise);
    vi.useFakeTimers();
    addRecipient("+1 202 555 0101");
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    act(() => vi.advanceTimersByTime(249));
    expect(document.getElementById("message-history-loading")).toBeNull();
    act(() => vi.advanceTimersByTime(1));
    expect(document.getElementById("message-history-loading")).toBeInTheDocument();
    vi.useRealTimers();
    await act(async () => save.resolve(draftFor("conv-new-1", ["+12025550100", "+12025550101"], "2")));
  });

  it("keeps a newer compose and its pending recipient when an older send completes", async () => {
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    type("message A");
    const sent = deferred<ReturnType<Host["send"]>>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(() => sent.promise);
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    const oldInput = screen.getByLabelText("Recipients");
    fireEvent.click(await findNewConversationAction());
    await waitFor(() => expect(screen.getByLabelText("Recipients")).not.toBe(oldInput));
    const input = await screen.findByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "+1 202" } });
    input.focus();
    const panel = document.getElementById("draft-recipients");
    await act(async () => sent.resolve({ accepted: true, status: "queued-local", revision: "3" }));
    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(input);
    expect(input).toHaveValue("+1 202");
    expect(input).toHaveFocus();
  });

  it("restarts the selected draft session after lock and keeps its controls through a move", async () => {
    host.drafts.set("conv-B", draftFor("conv-B", ["+12025550101"]));
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    host.encryption = { state: "locked" };
    await act(async () => listeners.hintListeners.forEach(listener => listener()));
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Search Peppy" })).toBeDisabled());
    host.encryption = { state: "unlocked" };
    await act(async () => listeners.hintListeners.forEach(listener => listener()));
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Search Peppy" })).toBeEnabled());
    const input = await screen.findByLabelText("Recipients");
    await waitFor(() => expect(screen.getByRole("button", { name: /Remove.*202.*0100/ })).toBeInTheDocument());
    const panel = document.getElementById("draft-recipients");
    const composer = document.getElementById("composer-textarea");
    const destination = deferredLoadFor("conv-B");
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => save.promise);
    addRecipient("+1 202 555 0101");
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledWith(expect.objectContaining({ recipientIds: ["+12025550100", "+12025550101"] })));
    await act(async () => save.resolve(movedDraft("conv-B", ["+12025550100", "+12025550101"])));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-B"));
    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(input);
    expect(document.getElementById("composer-textarea")).toBe(composer);
    await act(async () => destination.resolve(host.load("conv-B")));
  });

  it("hides the previous conversation subtitle while recipients are being committed", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.conversations[0] = { ...host.conversations[0], draftOnly: true, participants: ["+12025550100", "+12025550109"], group: { name: "Old Group", members: ["+12025550100", "+12025550109"], notices: [], state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false } };
    host.contactResolution = { "+12025550100": { displayName: "Former Participant" } };
    render(<App />);
    await screen.findByLabelText("Recipients");
    await screen.findByText("Hello from Aurora");
    expect(document.querySelector("[data-conversation-participants]")).toHaveTextContent("Former Participant");
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => save.promise);
    addRecipient("+1 202 555 0101");
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    expect(document.querySelector("[data-conversation-participants]")).toBeNull();
    await act(async () => save.resolve(draftFor("aurora", ["+12025550100", "+12025550101"], "2")));
  });

  it("does not carry the history reveal marker to another conversation", async () => {
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => save.promise);
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledWith(expect.objectContaining({ recipientIds: ["+12025550100", "+12025550101"] })));
    await act(async () => save.resolve(draftFor("conv-new-1", ["+12025550100", "+12025550101"], "3")));
    await waitFor(() => expect(messageList()).toHaveAttribute("data-history-revealed"));
    fireEvent.click(document.querySelector<HTMLElement>('[data-conversation-id="aurora"]')!);
    expect(messageList()).not.toHaveAttribute("data-history-revealed");
    await screen.findByText("Hello from Aurora");
    expect(messageList()).not.toHaveAttribute("data-history-revealed");
  });

  it("restores previous recipients when a blank draft already exists", async () => {
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    vi.mocked(bridge.save_draft).mockRejectedValueOnce({ code: "recipientless-draft-exists", message: "Blank draft exists" });
    fireEvent.click(screen.getByRole("button", { name: /Remove.*202.*0100/ }));
    await screen.findByText("Another blank draft already exists. Your previous recipients were restored.");
    await waitFor(() => expect(screen.getByRole("button", { name: /Remove.*202.*0100/ })).toBeInTheDocument());
  });

  it("uses committed recipients in the held title and restores the destination title", async () => {
    host.contactResolution = {
      "+12025550100": { displayName: "First Person" },
      "+12025550101": { displayName: "Second Person" },
    };
    host.drafts.set("river", draftFor("river", ["+12025550101"]));
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    const destination = deferredLoadFor("river");
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => save.promise);
    addRecipient("+1 202 555 0101");
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("First Person, Second Person");
    expect(document.getElementById("composer-textarea")).toHaveAttribute("placeholder", "Message First Person, Second Person");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(2));
    await act(async () => save.resolve(movedDraft("river", ["+12025550100", "+12025550101"])));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river"));
    await act(async () => destination.resolve(host.load("river")));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("River"));
    expect(document.getElementById("composer-textarea")).toHaveAttribute("placeholder", "Message River");
  });

  it.each([false, true])("uses neutral title for a text move with overlapping recipient commit=%s", async (overlap) => {
    host.contactResolution = {
      "+12025550100": { displayName: "First Person" },
      "+12025550101": { displayName: "Second Person" },
    };
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.conversations[0] = { ...host.conversations[0], draftOnly: true };
    openComposerWindow("aurora");
    const b = deferred<LoadedSnapshot>();
    const c = deferred<LoadedSnapshot>();
    let cReads = 0;
    vi.mocked(bridge.load_state).mockImplementation(async id => {
      if (id === "conv-B") return b.promise;
      if (id === "river" && ++cReads > 1) return c.promise;
      const state = host.load(id);
      return { ...state, conversations: state.conversations.filter(row => row.id === state.activeConversationId) };
    });
    render(<App />);
    await screen.findByLabelText("Recipients");
    vi.mocked(bridge.save_draft).mockImplementationOnce(async () => movedDraft("conv-B", ["+12025550100", "+12025550101"]));
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-B"));
    expect(document.getElementById("desktop-titlebar")).toHaveTextContent("First Person, Second Person");
    host.drafts.set("river", draftFor("river", ["+12025550101"]));
    const textSave = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => textSave.promise);
    type("Edited after move");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(2));
    if (overlap) addRecipient("+1 202 555 0102");
    await act(async () => textSave.reject({ code: "draft-moved", message: "moved", details: { conversationId: "river", draftId: "draft-river", currentRevision: "1" } }));
    await waitFor(() => expect(document.querySelector(".titlebar-conversation-title")).toHaveTextContent("Compose message"));
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    expect(document.querySelector(".titlebar-conversation-title")).toHaveTextContent(/^Compose message$/);
    expect(document.getElementById("composer-textarea")).toHaveAttribute("placeholder", "Type a message");
    await act(async () => b.resolve(host.load("conv-B")));
    await waitFor(() => expect(cReads).toBeGreaterThan(1));
    await act(async () => c.resolve(host.load("river")));
    await waitFor(() => expect(document.getElementById("desktop-titlebar")).toHaveTextContent("River"));
  });

  it("does not resend a refused group message while another recipient is pending", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.conversations[0] = { ...host.conversations[0], draftOnly: true };
    host.conversations[1] = {
      ...host.conversations[1],
      participants: ["+12025550100", "+12025550101"],
      group: { name: "Group", members: ["+12025550100", "+12025550101"], notices: [], state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false },
    };
    openComposerWindow("aurora");
    render(<App />);
    await screen.findByLabelText("Recipients");
    vi.mocked(bridge.save_draft).mockImplementationOnce(async () => movedDraft("river", ["+12025550100", "+12025550101"]));
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(document.getElementById("desktop-titlebar")).toHaveTextContent("Group"));
    const sendDraft = vi.mocked(bridge.send_draft).mockResolvedValueOnce({
      accepted: false, status: "failed-before-submit", reason: "members_changed",
      group: { members: ["+12025550100", "+12025550101"], memberRevision: "2" },
    });
    type("Group message");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-changed");
      expect(found).toBeInTheDocument();
      return found!;
    });
    fireEvent.click(alert.querySelector<HTMLButtonElement>("[data-inline-status-trigger]")!);
    const resend = await waitFor(() => {
      const button = document.getElementById("group-send-updated");
      expect(button).toBeInTheDocument();
      return button!;
    });
    fireEvent.change(screen.getByLabelText("Recipients"), { target: { value: "+1 202" } });
    expect(resend).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(resend);
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    expect(sendDraft).toHaveBeenCalledTimes(1);
    fireEvent.change(screen.getByLabelText("Recipients"), { target: { value: "" } });
    await waitFor(() => expect(resend).not.toHaveAttribute("aria-disabled"));
    fireEvent.click(resend);
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
  });

  it("ignores an earlier destination load after a second recipient commit", async () => {
    host.drafts.set("conv-B", draftFor("conv-B", ["+12025550101"]));
    host.drafts.set("conv-C", draftFor("conv-C", ["+12025550102"]));
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    const loadB = deferred<LoadedSnapshot>();
    vi.mocked(bridge.load_state).mockImplementation(async id => id === "conv-B" ? loadB.promise : host.load(id));
    vi.mocked(bridge.save_draft).mockImplementationOnce(async () => movedDraft("conv-B", ["+12025550100", "+12025550101"]));
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-B"));
    await act(async () => {});
    const nextSave = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => nextSave.promise);
    addRecipient("+1 202 555 0102");
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    await act(async () => loadB.resolve(host.load("conv-B")));
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    await act(async () => nextSave.resolve(draftFor("conv-B", ["+12025550100", "+12025550101", "+12025550102"], "3")));
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy"));
  });
  it("keeps the panel, Add input and composer mounted while the destination loads, then reveals the history", async () => {
    host.drafts.set("conv-B", draftFor("conv-B", ["+12025550101"]));
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");

    const panel = document.getElementById("draft-recipients");
    const addInput = screen.getByLabelText("Recipients");
    const composer = document.getElementById("composer-textarea");
    type("draft text");
    fireEvent.change(addInput, { target: { value: "+1 202" } });
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();

    const destination = deferredLoadFor("conv-B");
    const moving = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => moving.promise);
    addRecipient("+1 202 555 0101");
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("202");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(2));
    fireEvent.change(addInput, { target: { value: "+1 202" } });
    addInput.focus();
    moving.resolve(movedDraft("conv-B", ["+12025550100", "+12025550101"]));

    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-B"));
    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(addInput);
    expect(document.getElementById("composer-textarea")).toBe(composer);
    expect(addInput).toHaveFocus();
    expect(addInput).toHaveValue("+1 202");
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    expect(messageList()?.querySelector("article[data-message-id]")).toBeNull();
    expect(document.getElementById("message-history-loading")).toBeNull();

    await waitFor(() => expect(document.getElementById("message-history-loading")).toBeInTheDocument(), { timeout: 1000 });

    await act(async () => destination.resolve(host.load("conv-B")));
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy"));
    expect(document.getElementById("message-history-loading")).toBeNull();
    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(addInput);
    expect(document.getElementById("composer-textarea")).toBe(composer);
  });

  it("keeps the same panel through a second move from the destination", async () => {
    host.drafts.set("conv-B", draftFor("conv-B", ["+12025550101"]));
    host.drafts.set("conv-C", draftFor("conv-C", ["+12025550102"]));
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    const panel = document.getElementById("draft-recipients");
    const addInput = screen.getByLabelText("Recipients");

    const firstMove = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => firstMove.promise);
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(2));
    firstMove.resolve(movedDraft("conv-B", ["+12025550100", "+12025550101"]));
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy"));

    const destination = deferredLoadFor("conv-C");
    const secondMove = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => secondMove.promise);
    addRecipient("+1 202 555 0102");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(3));
    secondMove.resolve(movedDraft("conv-C", ["+12025550100", "+12025550101", "+12025550102"]));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-C"));

    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(addInput);
    expect(messageList()).toHaveAttribute("aria-busy", "true");

    await act(async () => destination.resolve(host.load("conv-C")));
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy"));
    expect(document.getElementById("message-history-loading")).toBeNull();
  });

  it("clears the hold after a save that does not move the draft", async () => {
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => save.promise);
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(2));
    expect(messageList()).toHaveAttribute("aria-busy", "true");

    save.resolve({ ...draftFor("conv-new-1", ["+12025550100", "+12025550101"], "2") });
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy"));
    expect(document.getElementById("message-history-loading")).toBeNull();
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
  });

  it("clears the hold when the destination load fails", async () => {
    host.drafts.set("conv-B", draftFor("conv-B", ["+12025550101"]));
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    const destination = deferredLoadFor("conv-B");
    const moving = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => moving.promise);
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(2));
    moving.resolve(movedDraft("conv-B", ["+12025550100", "+12025550101"]));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-B"));

    await act(async () => destination.reject(new Error("offline")));
    // The failed load leaves the pre-existing "Loading conversation" state, not the move hold.
    await waitFor(() => expect(messageList()?.querySelector("p")).toHaveTextContent("Loading conversation…"));
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    expect(document.getElementById("message-history-loading")).toBeNull();
  });

  it("keeps the recipient panel through the first move from a detached composer", async () => {
    host.drafts.set("conv-A", draftFor("conv-A", ["+12025550100"]));
    host.drafts.set("conv-B", draftFor("conv-B", ["+12025550101"]));
    openComposerWindow("conv-A");
    render(<App />);
    const addInput = await screen.findByLabelText("Recipients");
    const panel = document.getElementById("draft-recipients");
    const composer = document.getElementById("composer-textarea");

    const moving = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => moving.promise);
    addRecipient("+1 202 555 0102");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(1));
    moving.resolve(movedDraft("conv-B", ["+12025550100", "+12025550102"]));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-B"));
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy"));

    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(addInput);
    expect(document.getElementById("composer-textarea")).toBe(composer);
  });

  it("ends the compose session on send, so no recipient panel remains", async () => {
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    type("hello there");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());

    // Native send turns the draft into an established conversation; the fixture host must do the same.
    vi.mocked(bridge.send_draft).mockImplementationOnce(async (input) => {
      const sent = host.send(input);
      host.drafts.delete("conv-new-1");
      host.conversations.push({ ...conversationWireDefaults, id: "conv-new-1", name: "+12025550100", preview: "hello there", unread: 0, messages: [] });
      return sent;
    });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(host.sent).toHaveLength(1));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(document.getElementById("message-history-loading")).toBeNull();
  });

  it("shows no recipient panel for an established conversation after leaving and returning to it", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await startComposeWithRecipient("+1 202 555 0100");
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();

    fireEvent.click(document.querySelector<HTMLElement>('[data-conversation-id="aurora"]')!);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    fireEvent.click(document.querySelector<HTMLElement>('[data-conversation-id="river"]')!);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    fireEvent.click(document.querySelector<HTMLElement>('[data-conversation-id="aurora"]')!);
    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("draft-recipients")).toBeNull();
    expect(document.getElementById("message-history-loading")).toBeNull();
  });

  it("disables sending until a persisted move's destination arrives without remounting controls", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.conversations[0] = { ...host.conversations[0], draftOnly: true };
    openComposerWindow("aurora");
    render(<App />);
    await screen.findByLabelText("Recipients");
    const panel = document.getElementById("draft-recipients");
    const input = screen.getByLabelText("Recipients");
    const composer = document.getElementById("composer-textarea");
    const destination = deferredLoadFor("conv-B");
    const moving = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockImplementationOnce(() => moving.promise);
    addRecipient("+1 202 555 0101");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledTimes(1));
    moving.resolve(movedDraft("conv-B", ["+12025550100", "+12025550101"]));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-B"));
    expect(messageList()).toHaveAttribute("aria-busy", "true");
    type("first send after move");
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(input);
    expect(document.getElementById("composer-textarea")).toBe(composer);
    await act(async () => destination.resolve(host.load("conv-B")));
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    expect(document.getElementById("draft-recipients")).toBe(panel);
    expect(screen.getByLabelText("Recipients")).toBe(input);
    expect(document.getElementById("composer-textarea")).toBe(composer);
  });
});
