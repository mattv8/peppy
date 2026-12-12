import "@testing-library/jest-dom/vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationView } from "@peppy/desktop-ui/bridge-contracts";
import { App, reviewedCloseNotice } from "./App";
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
  it("closes an established compose intent without losing the draft", async () => {
    host.drafts.set("aurora", { ...draftFor("aurora", ["+12025550100"]), text: "keep this" });
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    const close = await screen.findByRole("button", { name: "Close recipients panel" });
    fireEvent.click(close);
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalled());
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("keep this");
    expect(host.load("aurora").conversations.find(c => c.id === "aurora")?.composeIntent).toBe(false);
  });

  it("hides source bubbles on commit and reveals destination bubbles without remounting the composer", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.drafts.set("river", draftFor("river", ["+12025550101"]));
    host.composeIntentDraftIds.add("draft-aurora");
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
    host.conversations[0] = { ...host.conversations[0], participants: ["+12025550100", "+12025550109"], group: { name: "Old Group", members: ["+12025550100", "+12025550109"], notices: [], state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false, canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false } };
    host.composeIntentDraftIds.add("draft-aurora");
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
    host.composeIntentDraftIds.add("draft-aurora");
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
    host.composeIntentDraftIds.add("draft-aurora");
    host.conversations[1] = {
      ...host.conversations[1],
      participants: ["+12025550100", "+12025550101"],
      group: { name: "Group", members: ["+12025550100", "+12025550101"], notices: [], state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false, canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false },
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
    host.composeIntentDraftIds.add("draft-aurora");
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

const GROUP_ID = "grp";
const GROUP_MEMBERS = ["+12025550100", "+12025550101"];

/** A group that is the first conversation, so it is the one selected at launch. */
const addGroupConversation = (overrides: { groupState?: "live" | "paused" | "withdrawn"; members?: string[]; index?: number; name?: string; participants?: string[]; withoutGroup?: boolean; source?: ConversationView["source"] } = {}) => {
  const { groupState = "live", members = GROUP_MEMBERS, index = 0, name = "Weekend crew", participants = GROUP_MEMBERS, withoutGroup = false, source } = overrides;
  host.conversations.splice(index, 0, {
    ...conversationWireDefaults,
    id: GROUP_ID,
    name,
    preview: "Hello group",
    unread: 0,
    participants,
    ...(withoutGroup ? {} : { group: { name, members, notices: [], state: groupState, memberRevision: "1", canCreate: false, createNeedsConfirmation: false, canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false } }),
    ...(source ? { source } : {}),
    messages: [{ id: "m-group", revision: "1", sender: "other", senderAddress: GROUP_MEMBERS[0], body: "Hello group", timestamp: "now", transport: "rcs", attachments: [] }],
  } as ConversationView);
};

/** The draft a chip change moved to the new set of people, found by the added number; the fixture host performs the move itself. */
const movedDraftId = () => [...host.drafts.keys()].find((id) => id !== GROUP_ID && host.drafts.get(id)?.recipientIds.includes("+12025550199"));

const addPeopleButton = () => document.getElementById("header-add-people");

describe("recipient rail close and add people", () => {
  it("has no close control on a plain new message with no history", async () => {
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0100");
    expect(screen.queryByRole("button", { name: "Close recipients panel" })).toBeNull();
    expect(document.querySelector('#draft-recipients[data-closable="true"]')).toBeNull();
  });

  it("keeps the rail open when the host rejects a stale end", async () => {
    host.drafts.set("aurora", { ...draftFor("aurora", ["+12025550100"]), text: "keep this" });
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    const close = await screen.findByRole("button", { name: "Close recipients panel" });
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, revision: "9" });
    fireEvent.click(close);
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalled());
    await waitFor(() => expect(screen.getByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeInTheDocument());
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    expect(host.load("aurora").conversations.find(c => c.id === "aurora")?.composeIntent).toBe(true);
  });

  it("does not save a typed recipient that was never committed when the rail closes", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    const input = await screen.findByLabelText("Recipients");
    fireEvent.change(input, { target: { value: "+1 202 555 0199" } });
    fireEvent.click(screen.getByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalled());
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
    expect(bridge.save_draft).not.toHaveBeenCalled();
    expect(host.drafts.get("aurora")?.recipientIds).toEqual(["+12025550100"]);
  });

  it("closes an established intent with Escape from the recipient input", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    fireEvent.keyDown(await screen.findByLabelText("Recipients"), { key: "Escape" });
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledWith(expect.objectContaining({ conversationId: "aurora" })));
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
  });

  it("keeps an established conversation with its rail open behaving as established", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("conversation-delete-draft")).toBeNull();
    expect(screen.getByRole("textbox", { name: "Message" })).toBeEnabled();
  });

  it("shows no add-people button for a one-to-one conversation", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(addPeopleButton()).toBeNull();
  });

  it("begins an add-people session with the group's members, focuses the input and closes on a second click", async () => {
    addGroupConversation();
    render(<App />);
    const button = await screen.findByRole("button", { name: "Add people" });
    expect(button).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(button);
    await screen.findByLabelText("Recipients");
    await waitFor(() => expect(screen.getByLabelText("Recipients")).toHaveFocus());
    expect(bridge.begin_compose_intent).toHaveBeenCalledWith({ conversationId: GROUP_ID, recipientIds: GROUP_MEMBERS });
    expect(host.drafts.get(GROUP_ID)?.recipientIds).toEqual(GROUP_MEMBERS);
    expect(addPeopleButton()).toHaveAttribute("aria-expanded", "true");
    expect(addPeopleButton()).toHaveAttribute("aria-controls", "draft-recipients");
    expect(screen.getByText("Adding people starts a new group. Weekend crew stays as it is.")).toHaveClass("recipient-chip-hint");
    fireEvent.click(addPeopleButton()!);
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
    expect(bridge.end_compose_intent).toHaveBeenCalledWith(expect.not.objectContaining({ returnToConversationId: expect.anything() }));
    await waitFor(() => expect(addPeopleButton()).toHaveFocus());
    expect(addPeopleButton()).toHaveAttribute("aria-expanded", "false");
  });

  it("keeps the button rendered and expanded while a chip is added", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    /* The chip change moves the draft to the new set of people; the session and the button follow it. */
    await waitFor(() => expect([...host.drafts.values()].some((draft) => draft.recipientIds.length === 3)).toBe(true));
    await waitFor(() => expect(addPeopleButton()).toHaveAttribute("aria-expanded", "true"));
  });

  it("returns a new set of people to the group with the typed text when closed", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    type("keep me");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(movedDraftId()).toBeDefined());
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy", "true"));
    const movedId = movedDraftId();
    fireEvent.click(await screen.findByRole("button", { name: "Cancel and go back to Weekend crew" }));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledWith(expect.objectContaining({ conversationId: movedId, returnToConversationId: GROUP_ID })));
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
    await waitFor(() => expect(addPeopleButton()).toHaveFocus());
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("keep me");
    expect(screen.getByText("Your message is back in Weekend crew.")).toBeInTheDocument();
    expect(document.getElementById("recipient-panel-announcer")).toHaveTextContent("Back to Weekend crew, with your message.");
  });

  it("ends in place without a return target when the destination has history", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalled());
    const call = vi.mocked(bridge.end_compose_intent).mock.calls.at(-1)?.[0];
    expect(call?.returnToConversationId).toBeUndefined();
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Message" })).toHaveFocus());
    expect(document.getElementById("recipient-panel-announcer")).toHaveTextContent("Recipients panel closed.");
  });

  it("ends the add-people session when a message is sent", async () => {
    addGroupConversation();
    host.drafts.set(GROUP_ID, { ...draftFor(GROUP_ID, GROUP_MEMBERS), text: "hi group" });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.click(await screen.findByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await waitFor(() => expect(addPeopleButton()).toHaveAttribute("aria-expanded", "false"));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(screen.queryByRole("button", { name: "Close recipients panel" })).toBeNull();
  });

  it("ends the add-people session and the intent on its conversation when another conversation is selected", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledWith(expect.objectContaining({ conversationId: GROUP_ID })));
    expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1);
    expect(vi.mocked(bridge.end_compose_intent).mock.calls[0][0].returnToConversationId).toBeUndefined();
    expect(addPeopleButton()).toBeNull();
  });

  it("ends the intent once when starting a new message leaves the session", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.click(await findNewConversationAction());
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1));
    expect(vi.mocked(bridge.end_compose_intent).mock.calls[0][0]).toMatchObject({ conversationId: GROUP_ID });
    expect(vi.mocked(bridge.end_compose_intent).mock.calls[0][0].returnToConversationId).toBeUndefined();
  });

  it("ends the intent once when an omni start leaves the session", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.change(await screen.findByRole("combobox", { name: "Search Peppy" }), { target: { value: "+1 202 555 0199" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0199"));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1));
    expect(vi.mocked(bridge.end_compose_intent).mock.calls[0][0]).toMatchObject({ conversationId: GROUP_ID });
  });

  it("ends nothing when a chip move, then a new message, leaves a history-less session draft", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(movedDraftId()).toBeDefined());
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy", "true"));
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
    fireEvent.click(await findNewConversationAction());
    await waitFor(() => expect(addPeopleButton()).toBeNull());
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
  });

  it("leaves a history-less destination as an ordinary draft when another conversation is selected", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(movedDraftId()).toBeDefined());
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy", "true"));
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(document.getElementById("draft-recipients")).not.toBeInTheDocument());
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
  });

  it("is aria-disabled with the paused reason and does not start a session", async () => {
    addGroupConversation({ groupState: "paused" });
    render(<App />);
    const button = await screen.findByRole("button", { name: "Add people" });
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveAttribute("aria-describedby", "header-add-people-reason");
    expect(document.getElementById("header-add-people-reason")).toHaveTextContent("Members changed. Checking the group.");
    fireEvent.click(button);
    expect(bridge.begin_compose_intent).not.toHaveBeenCalled();
  });

  it("is aria-disabled with the empty-members reason when no members are known", async () => {
    addGroupConversation({ members: [] });
    render(<App />);
    const button = await screen.findByRole("button", { name: "Add people" });
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(document.getElementById("header-add-people-reason")).toHaveTextContent("Members aren't available yet.");
  });

  it("is not rendered for a withdrawn group", async () => {
    addGroupConversation({ groupState: "withdrawn" });
    render(<App />);
    await waitFor(() => expect(messageList()).toHaveTextContent("Hello group"));
    expect(addPeopleButton()).toBeNull();
  });

  it("starts one add-people session for a double click", async () => {
    addGroupConversation();
    render(<App />);
    const button = await screen.findByRole("button", { name: "Add people" });
    fireEvent.click(button);
    fireEvent.click(button);
    await waitFor(() => expect(addPeopleButton()).toHaveAttribute("aria-expanded", "true"));
    expect(bridge.begin_compose_intent).toHaveBeenCalledTimes(1);
  });

  it("does not open a session on a conversation the user left while the intent was being set", async () => {
    addGroupConversation();
    render(<App />);
    const begun = deferred<boolean>();
    vi.mocked(bridge.begin_compose_intent).mockImplementationOnce(async (input) => {
      const draft = host.beginComposeIntent(input);
      await begun.promise;
      return draft;
    });
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("River"));
    await act(async () => begun.resolve(true));
    await act(async () => {});
    expect(document.getElementById("draft-recipients")).toBeNull();
    expect(addPeopleButton()).toBeNull();
    expect(document.getElementById("recipient-panel-announcer")).not.toHaveTextContent("Adding");
  });

  it("does not finish a close that resolves after the user selected another conversation", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    const ended = deferred<boolean>();
    vi.mocked(bridge.end_compose_intent).mockImplementationOnce(async (input) => {
      const draft = host.endComposeIntent(input);
      await ended.promise;
      return draft;
    });
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("River"));
    await act(async () => ended.resolve(true));
    await act(async () => {});
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("River");
    expect(document.getElementById("recipient-panel-announcer")).not.toHaveTextContent("Recipients panel closed.");
    expect(document.activeElement).not.toBe(document.getElementById("composer-textarea"));
  });

  it("runs a close requested while the destination lookup is unsettled once it settles", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    /* The first load of the new destination stays unsettled until the test releases it. */
    const destination = deferred<LoadedSnapshot>();
    let held: string | undefined;
    vi.mocked(bridge.load_state).mockImplementation(async (id) => {
      if (id?.startsWith("conv-new-") && !held) {
        held = id;
        return destination.promise;
      }
      return host.load(id);
    });
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(held).toBeDefined());
    fireEvent.click(document.getElementById("recipient-panel-close")!);
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
    await act(async () => destination.resolve(host.load(held)));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledWith(expect.objectContaining({ conversationId: held, returnToConversationId: GROUP_ID })));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
  });

  it("returns to an origin that is not the first conversation and announces it", async () => {
    addGroupConversation({ index: 1 });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /^Weekend crew/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(movedDraftId()).toBeDefined());
    const loadsBeforeClose = vi.mocked(bridge.load_state).mock.calls.length;
    fireEvent.click(await screen.findByRole("button", { name: "Cancel and go back to Weekend crew" }));
    await waitFor(() => expect(addPeopleButton()).toHaveFocus());
    expect(document.getElementById("recipient-panel-announcer")).toHaveTextContent("Back to Weekend crew, with your message.");
    expect(vi.mocked(bridge.load_state).mock.calls.slice(loadsBeforeClose).map(([id]) => id)).toContain(GROUP_ID);
  });

  it("carries the composer text into the moved draft without a review notice", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    type("keep me");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(host.drafts.get(movedDraftId()!)?.text).toBe("keep me"));
    await waitFor(() => expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("keep me"));
    expect(screen.queryByText(/Draft changed in another window/)).toBeNull();
  });

  it("moves onto an existing conversation with history: existing hint, announcement, and a close that stays there", async () => {
    addGroupConversation();
    host.conversations.find((conversation) => conversation.id === "aurora")!.participants = [...GROUP_MEMBERS, "+12025550199"];
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(screen.getByText("This goes to your existing conversation with these people. Weekend crew stays as it is.")).toBeInTheDocument());
    await waitFor(() => expect(document.getElementById("recipient-panel-announcer")).toHaveTextContent("Your existing conversation with these people."));
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalled());
    const call = vi.mocked(bridge.end_compose_intent).mock.calls.at(-1)?.[0];
    expect(call?.conversationId).toBe("aurora");
    expect(call?.returnToConversationId).toBeUndefined();
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("Aurora");
  });

  it("moves to a new set of people with the new-group hint and announcement", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(screen.getByText("This will be a new group. Weekend crew stays as it is.")).toBeInTheDocument());
    await waitFor(() => expect(document.getElementById("recipient-panel-announcer")).toHaveTextContent(/^New group with .*0199/));
  });

  it("is disabled while the app is locked", async () => {
    addGroupConversation();
    vi.spyOn(bridge, "get_app_lock_status").mockResolvedValue({ enabled: true, locked: true, storageAvailable: true, pending: false });
    render(<App />);
    expect(await screen.findByRole("button", { name: "Add people" })).toBeDisabled();
  });

  it("does nothing by click or keyboard while writes are paused", async () => {
    addGroupConversation();
    vi.mocked(bridge.load_state).mockImplementation(async (id) => ({ ...host.load(id), writesPaused: true }));
    render(<App />);
    const button = await screen.findByRole("button", { name: "Add people" });
    await waitFor(() => expect(button).toHaveAttribute("aria-disabled", "true"));
    fireEvent.click(button);
    fireEvent.keyDown(button, { key: "Enter" });
    fireEvent.keyDown(button, { key: " " });
    expect(bridge.begin_compose_intent).not.toHaveBeenCalled();
    expect(document.getElementById("draft-recipients")).toBeNull();
  });

  it("ignores a close while a send is in flight", async () => {
    addGroupConversation();
    host.drafts.set(GROUP_ID, { ...draftFor(GROUP_ID, GROUP_MEMBERS), text: "hi group" });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    const settled = deferred<boolean>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async (input) => {
      const result = host.send(input);
      await settled.promise;
      return result;
    });
    fireEvent.click(await screen.findByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    fireEvent.click(document.getElementById("recipient-panel-close")!);
    await waitFor(() => expect(screen.getByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeInTheDocument());
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
    await act(async () => settled.resolve(true));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
    /* The send that the refused close waited on has settled, so its explanation goes with it. */
    expect(screen.queryByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeNull();
  });

  it("closes an established intent from the composer window with the control", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    openComposerWindow("aurora");
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    expect(document.querySelectorAll("#recipient-panel-announcer")).toHaveLength(1);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(document.getElementById("recipient-panel-announcer")).toHaveTextContent("Recipients panel closed."));
  });

  it("closes an established intent from the composer window with Escape, which is not left to the window handler", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    openComposerWindow("aurora");
    render(<App />);
    const input = await screen.findByLabelText("Recipients");
    expect(fireEvent.keyDown(input, { key: "Escape" })).toBe(false);
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
  });

  it("moves focus to the composer when the header button is gone after a second-click close into a one-to-one conversation", async () => {
    addGroupConversation();
    host.conversations.find((conversation) => conversation.id === "aurora")!.participants = [GROUP_MEMBERS[0]];
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.click(screen.getByRole("button", { name: /^Remove .*0101/ }));
    await waitFor(() => expect(host.drafts.get("aurora")?.recipientIds).toEqual([GROUP_MEMBERS[0]]));
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy", "true"));
    fireEvent.click(addPeopleButton()!);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(addPeopleButton()).toBeNull();
    await waitFor(() => expect(document.getElementById("composer-textarea")).toHaveFocus());
  });

  it("announces only the return during a return, never the existing-conversation text", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(movedDraftId()).toBeDefined());
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy", "true"));
    const announcer = document.getElementById("recipient-panel-announcer")!;
    const announced: string[] = [];
    const observer = new MutationObserver(() => announced.push(announcer.textContent ?? ""));
    observer.observe(announcer, { childList: true, characterData: true, subtree: true });
    fireEvent.click(await screen.findByRole("button", { name: "Cancel and go back to Weekend crew" }));
    await waitFor(() => expect(announcer).toHaveTextContent("Back to Weekend crew, with your message."));
    await act(async () => {});
    observer.disconnect();
    expect(announced.some((text) => text.includes("existing"))).toBe(false);
    expect(announced).toContain("Back to Weekend crew, with your message.");
  });

  it("omits the creating status when sending from an established group with its rail open", async () => {
    addGroupConversation();
    host.drafts.set(GROUP_ID, { ...draftFor(GROUP_ID, GROUP_MEMBERS), text: "hi group" });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    const settled = deferred<boolean>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async (input) => {
      const result = host.send(input);
      await settled.promise;
      return result;
    });
    fireEvent.click(await screen.findByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    expect(screen.queryByText("Creating group in Google Messages…")).toBeNull();
    await act(async () => settled.resolve(true));
  });

  it("shows the creating status when sending a brand-new group", async () => {
    render(<App />);
    await startComposeWithRecipient("+1 202 555 0100");
    addRecipient("+1 202 555 0101");
    type("new group text");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    const settled = deferred<boolean>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async (input) => {
      const result = host.send(input);
      await settled.promise;
      return result;
    });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(screen.getByText("Creating group in Google Messages…")).toBeInTheDocument());
    await act(async () => settled.resolve(true));
  });

  it("keeps the rail, the session and the typed text when the origin refuses a return, and a second close works", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(movedDraftId()).toBeDefined());
    await waitFor(() => expect(messageList()).not.toHaveAttribute("aria-busy", "true"));
    type("keep me");
    await waitFor(() => expect(host.drafts.get(movedDraftId()!)?.text).toBe("keep me"));
    const fork = movedDraftId()!;
    vi.mocked(bridge.end_compose_intent).mockRejectedValueOnce({ code: "invalid-request", message: "Conversation is busy. Try again in a moment." });
    /* The second end is held, so the check below happens while it is in flight. */
    const secondEnd = deferred<boolean>();
    vi.mocked(bridge.end_compose_intent).mockImplementationOnce(async (input) => {
      await secondEnd.promise;
      return host.endComposeIntent(input);
    });
    fireEvent.click(await screen.findByRole("button", { name: "Cancel and go back to Weekend crew" }));
    await waitFor(() => expect(screen.getByText("Can't go back to Weekend crew yet. Your message is kept. Close again in a moment.")).toBeInTheDocument());
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("keep me");
    expect(host.drafts.get(fork)?.text).toBe("keep me");
    fireEvent.click(screen.getByRole("button", { name: "Cancel and go back to Weekend crew" }));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(2));
    /* The explanation from the first attempt is already gone while the second end is in flight. */
    expect(screen.queryByText("Can't go back to Weekend crew yet. Your message is kept. Close again in a moment.")).toBeNull();
    await act(async () => secondEnd.resolve(true));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("keep me");
  });

  it("a reviewed close ends the session on the conversation the store names, with one review notice that offers the retained text", async () => {
    addGroupConversation();
    host.conversations.find((conversation) => conversation.id === "aurora")!.participants = [...GROUP_MEMBERS, "+12025550199"];
    host.drafts.set("aurora", { ...draftFor("aurora", [...GROUP_MEMBERS, "+12025550199"]), text: "already typed" });
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    type("mine");
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(screen.getByText("Copy text")).toBeInTheDocument());
    fireEvent.click(document.getElementById("recipient-panel-close")!);
    /* A keyless review is a refusal before the host call: the rail, the session and the text stay, and a close can be repeated. */
    await waitFor(() => expect(screen.getByText("This draft changed. Check it, then close again.")).toBeInTheDocument());
    expect(addPeopleButton()).toHaveAttribute("aria-expanded", "true");
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
    expect(screen.getAllByText("Copy text")).toHaveLength(1);
    fireEvent.click(document.getElementById("recipient-panel-close")!);
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(screen.queryByText("This draft changed. Check it, then close again.")).toBeNull();
  });

  it("ends the intent once when a search result leaves the session", async () => {
    addGroupConversation();
    vi.spyOn(bridge, "search_local").mockImplementation(async ({ query }) => ({
      query,
      items: [{ kind: "conversation", conversationId: "aurora", title: "Aurora", subtitle: "" }],
      hasMore: { conversation: false, message: false, contact: false },
      indexState: "ready",
    }));
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.change(await screen.findByRole("combobox", { name: "Search Peppy" }), { target: { value: "Aurora" } });
    const results = await waitFor(() => {
      const found = document.querySelector<HTMLElement>("[data-omni-search-results]");
      expect(found).toHaveTextContent("Aurora");
      return found!;
    });
    fireEvent.click(within(results).getByText("Aurora"));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1));
    expect(vi.mocked(bridge.end_compose_intent).mock.calls[0][0]).toMatchObject({ conversationId: GROUP_ID });
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
  });

  it("keeps the group name while two recipients remain, and clears it when the draft returns to the origin", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    fireEvent.change(document.getElementById("new-group-name")!, { target: { value: "Team" } });
    await waitFor(() => expect(host.drafts.get(GROUP_ID)?.groupName).toBe("Team"));
    addRecipient("+1 202 555 0199");
    await waitFor(() => expect(movedDraftId()).toBeDefined());
    await waitFor(() => expect(document.getElementById("new-group-name")).toHaveValue("Team"));
    fireEvent.click(screen.getByRole("button", { name: /^Remove .*0101/ }));
    await waitFor(() => expect(host.drafts.get(movedDraftId()!)?.recipientIds).toHaveLength(2));
    await waitFor(() => expect(document.getElementById("new-group-name")).toHaveValue("Team"));
    fireEvent.click(await screen.findByRole("button", { name: "Cancel and go back to Weekend crew" }));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(host.drafts.get(GROUP_ID)?.groupName).toBeUndefined();
  });

  it("allows a second close after the follow-up refresh of a close fails", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    const close = await screen.findByRole("button", { name: "Close recipients panel" });
    vi.mocked(bridge.load_state).mockRejectedValueOnce(new Error("refresh offline"));
    fireEvent.click(close);
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(1));
    await act(async () => {});
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
  });

  it("opens no add-people session when the vault locks while the intent is being set", async () => {
    addGroupConversation();
    render(<App />);
    const begun = deferred<boolean>();
    vi.mocked(bridge.begin_compose_intent).mockImplementationOnce(async (input) => {
      const draft = host.beginComposeIntent(input);
      host.encryption.state = "locked";
      await begun.promise;
      return draft;
    });
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await waitFor(() => expect(bridge.begin_compose_intent).toHaveBeenCalled());
    await act(async () => begun.resolve(true));
    await act(async () => {});
    expect(addPeopleButton()?.getAttribute("aria-expanded") ?? "false").not.toBe("true");
  });

  it("shows the header button for an RCS-only group with no participants, and returns focus to it after a close", async () => {
    addGroupConversation({ participants: [] });
    render(<App />);
    // The details button has its own gate: it is asserted on its own, not through the add-people button.
    await waitFor(() => expect(document.getElementById("header-group-details")).toBeInTheDocument());
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    expect(bridge.begin_compose_intent).toHaveBeenCalledWith({ conversationId: GROUP_ID, recipientIds: GROUP_MEMBERS });
    await waitFor(() => expect(addPeopleButton()).toHaveAttribute("aria-expanded", "true"));
    fireEvent.click(addPeopleButton()!);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    await waitFor(() => expect(addPeopleButton()).toHaveFocus());
  });

  it("reads the hint in sentence case for an unnamed group", async () => {
    addGroupConversation({ name: "" });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    const hint = await waitFor(() => {
      const found = document.querySelector(".recipient-chip-hint");
      expect(found).toBeInTheDocument();
      return found!;
    });
    expect(hint.textContent).toMatch(/^Adding people starts a new group\. .+ stays as it is\.$/);
    expect(hint.textContent).not.toMatch(/\. this /);
  });

  it("does not close the rail when Escape is pressed in the group name field, and keeps the typed name", async () => {
    addGroupConversation();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
    await screen.findByLabelText("Recipients");
    const name = document.getElementById("new-group-name") as HTMLInputElement;
    fireEvent.change(name, { target: { value: "Team" } });
    fireEvent.keyDown(name, { key: "Escape" });
    /* A close that waits for the destination would look the same right away, so let it run first. */
    await act(async () => new Promise((resolve) => setTimeout(resolve, 50)));
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    expect(bridge.end_compose_intent).not.toHaveBeenCalled();
    expect(document.getElementById("new-group-name")).toHaveValue("Team");
  });

  it("shows no header button for a network conversation", async () => {
    addGroupConversation({ source: { network: "whatsapp" } as unknown as ConversationView["source"] });
    render(<App />);
    await waitFor(() => expect(messageList()).toHaveTextContent("Hello group"));
    expect(addPeopleButton()).toBeNull();
  });

  it("announces a close again when the same announcement repeats", async () => {
    addGroupConversation();
    render(<App />);
    const announcer = await waitFor(() => {
      const found = document.getElementById("recipient-panel-announcer");
      expect(found).toBeInTheDocument();
      return found!;
    });
    const announced: string[] = [];
    const observer = new MutationObserver(() => announced.push(announcer.textContent ?? ""));
    observer.observe(announcer, { childList: true, characterData: true, subtree: true });
    for (let round = 0; round < 2; round += 1) {
      fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
      await screen.findByLabelText("Recipients");
      fireEvent.click(addPeopleButton()!);
      await waitFor(() => expect(addPeopleButton()).toHaveAttribute("aria-expanded", "false"));
      await waitFor(() => expect(announced.filter((text) => text === "Recipients panel closed.")).toHaveLength(round + 1));
    }
    observer.disconnect();
  });

  it("replaces the announcement node on every announcement, so a repeat is a new change to the region", async () => {
    addGroupConversation();
    render(<App />);
    const announcer = await waitFor(() => {
      const found = document.getElementById("recipient-panel-announcer");
      expect(found).toBeInTheDocument();
      return found!;
    });
    const nodes: Element[] = [];
    for (let round = 0; round < 2; round += 1) {
      fireEvent.click(await screen.findByRole("button", { name: "Add people" }));
      await screen.findByLabelText("Recipients");
      fireEvent.click(addPeopleButton()!);
      const previous = nodes[nodes.length - 1];
      // Wait for this round's node: the text alone is already right after the first round.
      const node = await waitFor(() => {
        const found = announcer.querySelector("span");
        expect(found).toBeInTheDocument();
        expect(found).not.toBe(previous ?? null);
        return found!;
      });
      expect(node).toHaveTextContent("Recipients panel closed.");
      nodes.push(node);
    }
  });

  it("explains a plain refused close in the composer status, keeps the rail, and closes on a second attempt", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    vi.mocked(bridge.end_compose_intent).mockRejectedValueOnce({ code: "invalid-request", message: "busy" });
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(screen.getByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeInTheDocument());
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(screen.queryByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeNull();
  });

  it("explains a close that is dropped because the refreshed state still reports the intent", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    vi.mocked(bridge.load_state).mockImplementation(async (id) => {
      const state = host.load(id);
      return { ...state, conversations: state.conversations.map((conversation) => conversation.id === "aurora" ? { ...conversation, composeIntent: true } : conversation) };
    });
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(screen.getByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeInTheDocument());
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
  });
});

describe("close notices and send reviews", () => {
  it("drops a refused-close explanation when the rail goes away on the same conversation, without moving anywhere", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    // The first close is refused; the second succeeds on this same conversation, so the rail goes away here.
    vi.mocked(bridge.end_compose_intent).mockRejectedValueOnce({ code: "invalid-request", message: "busy" });
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(screen.getByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("Aurora");
    expect(screen.queryByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeNull();
  });

  it("drops a refused-close explanation when the rail goes away while the user is elsewhere", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    vi.mocked(bridge.end_compose_intent).mockRejectedValueOnce({ code: "invalid-request", message: "busy" });
    fireEvent.click(await screen.findByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(screen.getByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeInTheDocument());
    /* The intent ends on another device while the user is elsewhere. */
    host.composeIntentDraftIds.delete("draft-aurora");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("River"));
    fireEvent.click(await screen.findByRole("button", { name: /^Aurora/ }));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Aurora"));
    expect(document.getElementById("draft-recipients")).toBeNull();
    expect(screen.queryByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeNull();
  });

  it("a close attempt and a successful close leave a real send review in place", async () => {
    host.drafts.set("aurora", draftFor("aurora", ["+12025550100"]));
    host.composeIntentDraftIds.add("draft-aurora");
    render(<App />);
    vi.mocked(bridge.send_draft).mockRejectedValueOnce({ code: "draft-review-required", message: "Review first" });
    fireEvent.change(await screen.findByRole("textbox", { name: "Message" }), { target: { value: "hi" } });
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(screen.getByText("Not sent: Check the latest draft before sending.")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Close recipients panel" }));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(screen.getByText("Not sent: Check the latest draft before sending.")).toBeInTheDocument();
  });
});

describe("add-people button attributes", () => {
  it("points aria-controls at the rail only while the rail is open", async () => {
    addGroupConversation();
    render(<App />);
    const button = await screen.findByRole("button", { name: "Add people" });
    expect(button).not.toHaveAttribute("aria-controls");
    fireEvent.click(button);
    await waitFor(() => expect(addPeopleButton()).toHaveAttribute("aria-controls", "draft-recipients"));
    fireEvent.click(addPeopleButton()!);
    await waitFor(() => expect(addPeopleButton()).not.toHaveAttribute("aria-controls"));
  });
});

describe("reviewed close notice routing", () => {
  it("routes a keyed return review to the returned notice, and any keyless or non-return review to the neutral close line", () => {
    expect(reviewedCloseNotice("grp", "grp", "conv-new-9")).toEqual({ key: "grp", event: "returned" });
    expect(reviewedCloseNotice("aurora", "grp", "conv-new-9")).toEqual({ key: "aurora", event: "close-review" });
    expect(reviewedCloseNotice("conv-new-9", undefined, "conv-new-9")).toEqual({ key: "conv-new-9", event: "close-review" });
    expect(reviewedCloseNotice(undefined, "grp", "conv-new-9")).toEqual({ key: "conv-new-9", event: "close-review" });
  });
});
