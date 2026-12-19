import "@testing-library/jest-dom/vitest";
import { conversationWireDefaults } from "./test-support/conversationWireDefaults";
import { StrictMode } from "react";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { UPDATE_SEND_FAILURE, conversationAvatar, formatDateTime, isoDateTime, paletteIndex } from "@peppy/desktop-ui";
import { App, DraftStore, nextComposerDraftIdentity, searchRecipientSuggestions, visiblePendingSends, type PendingSend } from "./App";
import { peppyCopy } from "./generated/peppyCopy";
import { UPDATE_STATUS_SERDE_FIXTURE } from "./updates/update-contract";
import { updateApi, useUpdateDistribution } from "./updates/updates";
import { chooseGateway, deferred, message, mockMessageListGeometry, openComposerWindow, routeValue, stubClipboard, TestResizeObserver, type } from "./test-support/appFixtures";
import { cleanupAppTest, resetAppStorage } from "./test-support/appSetup";
import { createHost, installAppHost, MMS_SIM, SMS_ONLY, type HostError } from "./test-support/appHost";
import {
  bridge,
  fixtureBridge,
  type ConversationView,
  type DesktopSnapshot,
  type Draft,
  type DraftInput,
  type EnrollmentView,
  type GatewayView,
  type ContactBookView,
} from "./bridge/bridge";
import {
  cleanupAndRestoreRealTimers,
  restoreRealTimers,
  useFakeTimersAfterJsdomFrame,
} from "./test-support/jsdomTimers";
import { renderApp } from "./test-support/renderApp";
import { stubIntersectionObserver } from "./test-support/browserStubs";
import { rowMenuItem, rowMoreButton } from "./test-support/rowMenu";

// Mock only the distribution hook: its module-level cache would otherwise leak a result across tests.
vi.mock("./updates/updates", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./updates/updates")>()),
  useUpdateDistribution: vi.fn(),
}));

const findNewConversationAction = async () => {
  const action = within(document.getElementById("desktop-titlebar")!).getByRole("button", { name: "New conversation" });
  await waitFor(() => expect(action).toBeEnabled());
  return action;
};
const findEmptyConversationAction = () => waitFor(() => {
  const action = document.getElementById("new-conversation-cta");
  expect(action).toBeVisible();
  return action!;
});

describe("composer draft identity", () => {
  it("preserves identity only for a confirmed DraftStore rekey", async () => {
    const store = new DraftStore(
      async ({ expectedRevision: _, ...input }) => ({ ...input, id: "draft-created", conversationId: "conversation-created", revision: "1" }),
      { changed: () => {}, rekeyed: () => {} },
    );
    const { key, saved } = store.createNew("+15550001");
    await saved;
    const rekeyed = store.resolve(key);

    expect(nextComposerDraftIdentity(key, key, rekeyed, candidate => store.resolve(candidate))).toBe(key);
    expect(nextComposerDraftIdentity(rekeyed, key, "conversation-unrelated", candidate => store.resolve(candidate))).toBe("conversation-unrelated");
  });

  it.each(["missing", "missing conversation", "rotated"] as const)("keeps a saved draft after an older %s snapshot", async (scenario) => {
    if (scenario === "rotated") {
      host.drafts.set("aurora", { id: "draft-old", conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [], revision: "8" });
      vi.mocked(bridge.save_draft).mockImplementationOnce(async (input) => {
        const saved = { ...host.save(input), id: "draft-new" };
        host.drafts.set("aurora", saved);
        return saved;
      });
    }
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const snapshot = scenario === "missing conversation"
      ? { ...host.load("river"), conversations: host.load("river").conversations.filter(({ id }) => id !== "aurora") }
      : host.load("aurora");
    const held = deferred<DesktopSnapshot>();
    const started = deferred<void>();
    vi.mocked(bridge.load_state).mockImplementationOnce(() => { started.resolve(); return held.promise; });
    act(() => broadcastHint());
    await started.promise;
    type("F");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("F"));
    const saved = host.drafts.get("aurora")!;
    await act(async () => { held.resolve(snapshot); await held.promise; });
    expect(document.getElementById("composer-textarea")).toHaveValue("F");
    expect(screen.queryByText("Updated from another window.")).not.toBeInTheDocument();
    type("Fo");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("Fo"));
    expect(vi.mocked(bridge.save_draft).mock.calls.at(-1)?.[0]).toMatchObject({ id: saved.id, expectedRevision: saved.revision });
  });

  it("keeps the next head-panel draft across a delayed post-send snapshot and event", async () => {
    host.drafts.set("aurora", {
      id: "draft-old", conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [],
      gatewayId: SMS_ONLY.id, simId: SMS_ONLY.simId, revision: "8",
    });
    openComposerWindow("aurora", true);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    type("first message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("first message"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(host.sent).toHaveLength(1));
    await waitFor(() => expect(message()).toHaveValue(""));
    await act(async () => lifecycle?.({ id: "collapse-after-send", action: "collapse" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("collapse-after-send", true));

    const cleared = host.drafts.get("aurora")!;
    const snapshot = host.load("aurora");
    const held = deferred<DesktopSnapshot>();
    const started = deferred<void>();
    vi.mocked(bridge.load_state).mockImplementationOnce(() => { started.resolve(); return held.promise; });
    vi.mocked(bridge.save_draft).mockImplementationOnce(async (input) => {
      const saved = { ...host.save(input), id: "draft-new" };
      host.drafts.set("aurora", saved);
      return saved;
    });
    act(() => broadcastHint());
    await started.promise;
    type("F");
    await waitFor(() => expect(host.drafts.get("aurora")).toMatchObject({ id: "draft-new", text: "F" }));
    const saved = host.drafts.get("aurora")!;
    await act(async () => { held.resolve(snapshot); await held.promise; });
    expect(draftHint).toBeDefined();
    await act(async () => draftHint!(cleared));
    expect(message()).toHaveValue("F");
    expect(document.querySelector("[data-draft-notice='remote-update']")).toBeNull();
    type("Fo");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("Fo"));
    expect(vi.mocked(bridge.save_draft).mock.calls.at(-1)?.[0]).toMatchObject({ id: saved.id, expectedRevision: saved.revision });
  });
});

describe("conversation header", () => {
  it("does not repeat a one-to-one contact's name under the title", async () => {
    host.conversations[0] = { ...host.conversations[0], participants: ["+18015551234"] };
    host.contactResolution = { "+18015551234": { bookId: "book-1", contactId: "contact-1", displayName: "Ada" } };
    render(<App />);

    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Ada"));
    expect(document.querySelector("[data-conversation-participants]")).toBeNull();
  });
});

describe("group sender attribution", () => {
  it("shows sender labels and run avatars only for group conversations", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [
        { id: "sender-first", revision: "1", sender: "other", senderAddress: "+18015551234", body: "First", timestamp: "1788434460000", attachments: [] },
        { id: "sender-last", revision: "2", sender: "other", senderAddress: "+18015551234", body: "Last", timestamp: "1788434461000", attachments: [] },
      ],
    };
    host.contactResolution = { "+18015551234": { bookId: "book-1", contactId: "contact-1", displayName: "Ada" } };
    render(<App />);

    await screen.findByText("First");
    expect(document.querySelector('[data-sender-label="+18015551234"]')).toHaveTextContent("Ada");
    expect(document.querySelector('[data-message-row="sender-first"]')).toHaveAttribute("data-sender-run-start");
    expect(document.querySelector('[data-message-row="sender-last"]')).toHaveAttribute("data-sender-run-end");
    expect(document.querySelector('[data-message-row="sender-first"] [data-sender-avatar]')).toBeNull();
    expect(document.querySelector('[data-message-row="sender-last"] [data-sender-avatar="+18015551234"]')).toBeInTheDocument();
    expect(document.querySelector('[data-message-row="sender-first"] .sr-only')).toHaveTextContent("From Ada:");
  });

  it("opens an unknown sender in a prefilled Contacts create form", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [{ id: "unknown-sender", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Hello", timestamp: "1788434460000", attachments: [] }],
    };
    render(<App />);

    fireEvent.click((await screen.findByText("(801) 555-1234")).closest("button")!);

    expect(await screen.findByRole("form", { name: "Create contact" })).toBeInTheDocument();
    expect(screen.getByLabelText("Phone 1 number")).toHaveValue("+18015551234");
  });

  it("opens a known sender's contact target", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [{ id: "known-sender", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Hello", timestamp: "1788434460000", attachments: [] }],
    };
    host.contactResolution = { "+18015551234": { bookId: "book-1", contactId: "contact-1", displayName: "Ada" } };
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Open Ada in Contacts" }));

    expect(await screen.findByRole("region", { name: "Contacts browser" })).toBeInTheDocument();
  });

  it("blocks sender navigation when flushing the active draft fails", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [{ id: "failed-sender", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Hello", timestamp: "1788434460000", attachments: [] }],
    };
    render(<App />);
    await waitFor(() => expect(document.querySelector('[data-message-id="failed-sender"]')).toBeInTheDocument());
    host.failSaves = { code: "offline", message: "offline" };
    type("Unsaved draft");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalled());

    fireEvent.click((await screen.findByText("(801) 555-1234")).closest("button")!);

    expect(await screen.findByText("Sender not opened: offline")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Contacts browser" })).not.toBeInTheDocument();
  });

  it("renders sender labels and avatars as non-interactive while the vault is locked", async () => {
    host.encryption = { state: "locked" };
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [{ id: "locked-sender", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Hello", timestamp: "1788434460000", attachments: [] }],
    };
    render(<App />);

    const label = await screen.findByText("(801) 555-1234");
    expect(label.tagName).toBe("SPAN");
    expect(document.querySelector("[data-sender-avatar]")).not.toHaveAttribute("data-clickable");
  });

  it("keeps sender labels while hiding persisted sender avatars", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ groupSenderAvatars: false }));
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [{ id: "sender-hidden-avatar", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Hello", timestamp: "1788434460000", attachments: [] }],
    };
    render(<App />);

    expect(await screen.findByText("(801) 555-1234")).toBeInTheDocument();
    expect(document.querySelector("[data-sender-avatar]")).not.toBeInTheDocument();
    expect(document.querySelector("[data-sender-gutter]")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const avatars = await screen.findByRole("switch", { name: "Show sender avatars in group conversations" });
    expect(avatars).not.toBeChecked();
    fireEvent.click(avatars);
    expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({ groupSenderAvatars: true });
  });

  it("ends sender runs after visible compact timestamps but not when compact timestamps are disabled", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [
        { id: "sender-time-first", revision: "1", sender: "other", senderAddress: "+18015551234", body: "First", timestamp: "1788434460000", attachments: [] },
        { id: "sender-time-second", revision: "2", sender: "other", senderAddress: "+18015551234", body: "Second", timestamp: "1788441660000", attachments: [] },
        { id: "sender-time-third", revision: "3", sender: "other", senderAddress: "+18015551234", body: "Third", timestamp: "1788448860000", attachments: [] },
      ],
    };
    const view = render(<App />);
    await screen.findByText("Third");
    expect(document.querySelector('[data-message-row="sender-time-first"]')).toHaveAttribute("data-sender-run-end");
    expect(document.querySelectorAll("[data-sender-label]")).toHaveLength(3);

    view.unmount();
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: false }));
    render(<App />);
    await screen.findByText("Third");
    expect(document.querySelector('[data-message-row="sender-time-first"]')).not.toHaveAttribute("data-sender-run-end");
    expect(document.querySelectorAll("[data-sender-label]")).toHaveLength(1);
  });

  it("breaks same-sender runs at reaction notices", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [
        { id: "before-reaction", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Before", timestamp: "1788434460000", attachments: [] },
        { id: "reaction-boundary", revision: "2", sender: "other", senderAddress: "+18015551234", body: "Reacted 😆 to “Before”", timestamp: "1788434461000", attachments: [] },
        { id: "after-reaction", revision: "3", sender: "other", senderAddress: "+18015551234", body: "After", timestamp: "1788434462000", attachments: [] },
      ],
    };
    render(<App />);

    await screen.findByText("After");
    expect(document.querySelector('[data-message-row="before-reaction"]')).toHaveAttribute("data-sender-run-end");
    expect(document.querySelector('[data-message-row="after-reaction"]')).toHaveAttribute("data-sender-run-start");
    expect(document.querySelectorAll("[data-sender-label]")).toHaveLength(2);
  });

  it("keeps same-sender messages within an hour in one compact timestamp run", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [
        { id: "hidden-time-first", revision: "1", sender: "other", senderAddress: "+18015551234", body: "First", timestamp: "1788434460000", attachments: [] },
        { id: "hidden-time-last", revision: "2", sender: "other", senderAddress: "+18015551234", body: "Last", timestamp: "1788434520000", attachments: [] },
      ],
    };
    render(<App />);

    await screen.findByText("Last");
    expect(document.querySelector('[data-message-row="hidden-time-first"]')).not.toHaveAttribute("data-sender-run-end");
    expect(document.querySelector('[data-message-row="hidden-time-last"]')).toHaveAttribute("data-sender-run-end");
    expect(document.querySelectorAll("[data-sender-label]")).toHaveLength(1);
  });

  it("wires sender run edges, labels, and avatars through grouped images", async () => {
    const image = (id: string) => ({ id: `${id}-image`, name: `${id}.jpg`, mediaType: "image/jpeg", byteSize: 1, state: "ready" as const });
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      messages: [
        { id: "image-run-first", revision: "1", sender: "other", senderAddress: "+18015551234", body: "", timestamp: "1788434460000", transport: "mms", attachments: [image("first")] },
        { id: "image-run-last", revision: "2", sender: "other", senderAddress: "+18015551234", body: "", timestamp: "1788434461000", transport: "mms", attachments: [image("last")] },
        { id: "after-images", revision: "3", sender: "other", senderAddress: "+18015551234", body: "After images", timestamp: "1788434462000", attachments: [] },
      ],
    };
    host.contactResolution = { "+18015551234": { bookId: "book-1", contactId: "contact-1", displayName: "Ada" } };
    render(<App />);

    await screen.findByText("After images");
    const imageGroup = document.querySelector('[data-message-group="image-run-first"]')!;
    expect(imageGroup).toHaveAttribute("data-sender-run-start");
    expect(imageGroup).not.toHaveAttribute("data-sender-run-end");
    expect(imageGroup.querySelector('[data-sender-label="+18015551234"]')).toHaveTextContent("Ada");
    expect(imageGroup.querySelector("[data-sender-avatar]")).toBeNull();
    expect(document.querySelector('[data-message-row="after-images"]')).toHaveAttribute("data-sender-run-end");
    expect(document.querySelector('[data-message-row="after-images"] [data-sender-avatar="+18015551234"]')).toBeInTheDocument();
  });

  it("restores sender labels and run avatars for an authoritative unlinked MMS group with one reply participant", async () => {
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234"],
      group: {
        members: ["+18015551234", "+18015551235"],
        state: "unlinked",
        memberRevision: "3",
        canCreate: false,
        createNeedsConfirmation: false, canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false,
        notices: [{ kind: "added", member: "+18015551235", atMs: "1788434459000" }],
      },
      messages: [
        { id: "mms-burst-ada-first", revision: "1", sender: "other", senderAddress: "+18015551234", body: "First", timestamp: "1788434460000", transport: "mms", attachments: [] },
        { id: "mms-burst-ada-last", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Second", timestamp: "1788434461000", transport: "mms", attachments: [] },
        { id: "mms-burst-grace", revision: "1", sender: "other", senderAddress: "+18015551235", body: "Third", timestamp: "1788434462000", transport: "mms", attachments: [] },
      ],
    };
    render(<App />);

    await screen.findByText("Third");
    expect(document.querySelectorAll("[data-sender-label]")).toHaveLength(2);
    expect(document.querySelector('[data-message-row="mms-burst-ada-first"]')).toHaveAttribute("data-sender-run-start");
    expect(document.querySelector('[data-message-row="mms-burst-ada-last"]')).toHaveAttribute("data-sender-run-end");
    expect(document.querySelector('[data-message-row="mms-burst-ada-last"] [data-sender-avatar="+18015551234"]')).toBeInTheDocument();
    expect(document.querySelector('[data-message-row="mms-burst-grace"] [data-sender-avatar="+18015551235"]')).toBeInTheDocument();
  });

  it("keeps sender labels for an unlinked MMS group whose loaded history has one sender", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ groupSenderAvatars: false }));
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234"],
      group: { members: ["+18015551234", "+18015551235"], state: "unlinked", memberRevision: "3", canCreate: false, createNeedsConfirmation: false, canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false, notices: [] },
      messages: [
        { id: "mms-solo-first", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Solo first", timestamp: "1788434460000", transport: "mms", attachments: [] },
        { id: "mms-solo-last", revision: "1", sender: "other", senderAddress: "+18015551234", body: "Solo last", timestamp: "1788434461000", transport: "mms", attachments: [] },
      ],
    };
    render(<App />);

    await screen.findByText("Solo last");
    expect(document.querySelectorAll("[data-sender-label]")).toHaveLength(1);
    expect(document.querySelector('[data-message-row="mms-solo-first"]')).toHaveAttribute("data-sender-run-start");
    expect(document.querySelector("[data-sender-avatar]")).not.toBeInTheDocument();
  });
});

describe("conversation add-contact action", () => {
  const writableBook: ContactBookView = {
    id: "book-1",
    deviceName: "Phone",
    state: "active",
    capabilities: { canWrite: true, canDelete: true, supportsNotes: true, supportsPhoto: true },
    contactCount: 0,
    pendingEditCount: 0,
  };

  it("opens a prefilled contact create form for the raw participant address", async () => {
    host.conversations[0] = { ...host.conversations[0], participants: ["+18015551234"] };
    host.contactBooks = [writableBook];
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Add (801) 555-1234 to contacts" }));

    expect(await screen.findByRole("form", { name: "Create contact" })).toBeInTheDocument();
    expect(screen.getByLabelText("Phone 1 number")).toHaveValue("+18015551234");
  });

  it("hides for saved contacts, groups, drafts, and unusable books", async () => {
    host.conversations[0] = { ...host.conversations[0], participants: ["+18015551234"] };
    host.contactBooks = [writableBook];
    const control = await renderApp({ loaded: () => screen.findByText("Hello from Aurora") });
    expect(await screen.findByRole("button", { name: "Add (801) 555-1234 to contacts" })).toBeInTheDocument();
    control.unmount();
    host.contactResolution = { "+18015551234": { bookId: "book-1", contactId: "contact-1", displayName: "Ada" } };
    const view = await renderApp({ loaded: () => screen.findByText("Hello from Aurora") });
    expect(screen.queryByRole("button", { name: /Add .* to contacts/ })).not.toBeInTheDocument();
    view.unmount();

    host.contactResolution = undefined;
    host.conversations[0] = { ...host.conversations[0], participants: ["+18015551234", "+18015551235"] };
    await renderApp({ loaded: () => screen.findByText("Hello from Aurora") });
    expect(screen.queryByRole("button", { name: /Add .* to contacts/ })).not.toBeInTheDocument();
    cleanup();

    const auroraMessages = host.conversations[0].messages;
    host.conversations[0] = { ...host.conversations[0], participants: ["+18015551234"], messages: [] };
    host.save({ id: "", conversationId: "aurora", text: "", recipientIds: ["+18015551234"], attachmentIds: [], expectedRevision: "0" });
    await renderApp({ loaded: () => screen.findByRole("region", { name: "Message recipients" }) });
    expect(screen.queryByRole("button", { name: /Add .* to contacts/ })).not.toBeInTheDocument();
    cleanup();

    host.conversations[0] = { ...host.conversations[0], messages: auroraMessages };
    host.contactBooks = [{ ...writableBook, capabilities: { ...writableBook.capabilities, canWrite: false } }];
    await renderApp({ loaded: () => screen.findByText("Hello from Aurora") });
    expect(screen.queryByRole("button", { name: /Add .* to contacts/ })).not.toBeInTheDocument();
  });
});
describe("draft lifecycle flushing", () => {
  it("continues saving newer typing after a fresh draft receives its first host identity", async () => {
    const first = deferred<Draft>();
    const inputs: DraftInput[] = [];
    const store = new DraftStore(async input => {
      inputs.push(input);
      if (inputs.length === 1) return first.promise;
      return { ...input, id: "draft-created", revision: "2" };
    }, { changed: () => {}, rekeyed: () => {} });
    const initialSave = store.edit("new:1", { text: "first" });
    await vi.waitFor(() => expect(inputs).toHaveLength(1));
    const newerSave = store.edit("new:1", { text: "newer" });
    first.resolve({ id: "draft-created", conversationId: "created", text: "first", recipientIds: [], attachmentIds: [], revision: "1" });
    await expect(initialSave).resolves.toEqual({ ok: true });
    await expect(newerSave).resolves.toEqual({ ok: true });
    expect(inputs).toMatchObject([{ conversationId: "", text: "first" }, { conversationId: "created", text: "newer", expectedRevision: "1" }]);
    expect(store.get("created")?.content.text).toBe("newer");
    expect(store.retainedText("created")).toBeUndefined();
  });

  it("attempts every dirty slot and reports the first failed save", async () => {
    const persisted: string[] = [];
    const store = new DraftStore(async input => {
      persisted.push(input.conversationId);
      if (input.conversationId === "one") throw { message: "first failed" };
      return { id: `draft-${input.conversationId}`, conversationId: input.conversationId, text: input.text, recipientIds: input.recipientIds, attachmentIds: input.attachmentIds, revision: "1" };
    }, { changed: () => {}, rekeyed: () => {} });
    store.adopt("one", undefined);
    store.adopt("two", undefined);
    void store.edit("one", { text: "a" });
    void store.edit("two", { text: "b" });
    expect(await store.flushAll()).toEqual({ ok: false, error: "first failed", key: "one" });
    expect(persisted).toEqual(expect.arrayContaining(["one", "two"]));
  });

  it("serializes concurrent flushing behind queued revisions", async () => {
    const first = deferred<Draft>();
    const inputs: DraftInput[] = [];
    let active = 0;
    let maximumActive = 0;
    const store = new DraftStore(async input => {
      inputs.push(input);
      active += 1;
      maximumActive = Math.max(maximumActive, active);
      const saved = inputs.length === 1 ? await first.promise : { ...input, id: "draft-one", revision: "2" };
      active -= 1;
      return saved;
    }, { changed: () => {}, rekeyed: () => {} });
    store.adopt("one", undefined);
    const firstEdit = store.edit("one", { text: "a" });
    await vi.waitFor(() => expect(inputs).toHaveLength(1));
    const secondEdit = store.edit("one", { text: "b" });
    const flush = store.flushAll();
    first.resolve({ id: "draft-one", conversationId: "one", text: "a", recipientIds: [], attachmentIds: [], revision: "1" });
    await Promise.all([firstEdit, secondEdit, flush]);
    expect(inputs).toMatchObject([{ text: "a", expectedRevision: "0" }, { text: "b", expectedRevision: "1" }]);
    expect(maximumActive).toBe(1);
  });
});

describe("setup landing routing", () => {
  const signedOut = { available: false, signedIn: false, accountLabel: null, classification: null, entitlement: null, access: null, hasVault: false, resumable: false } as const;
  const enrollment = (stage: "server" | "ready" | "waiting_phone" | "phone_connected", overrides = {}) => ({ mode: "community" as const, stage, ...overrides });
  const landingSnapshot = async (overrides: Partial<DesktopSnapshot>) => {
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, activeConversationId: undefined, ...overrides });
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_discover").mockResolvedValue(enrollment("server"));
    vi.spyOn(bridge, "enrollment_status").mockResolvedValue(enrollment("ready", { owner: true, hasGateway: false }));
    vi.spyOn(bridge, "enrollment_add_phone").mockResolvedValue(enrollment("waiting_phone", { qrPayload: "enrollment", expiresInSeconds: 300 }));
    vi.spyOn(bridge, "enrollment_cancel").mockResolvedValue();
  };
  afterEach(() => localStorage.removeItem("peppy.setup.mode"));

  const revoke = async () => {
    host.connection = { state: "error", origin: "https://example.test", errorCode: "revoked" };
    host.encryption = { state: "locked" };
    host.conversations = [];
    host.gateways = [];
    host.drafts.clear();
    await act(async () => hint?.());
  };

  it.each(["conversations", "Settings", "Contacts", "Notifications"])("keeps revoked recovery stable after leaving populated %s", async (view) => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_discover").mockResolvedValue(enrollment("server"));
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "Private draft", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("Private draft"));
    const lateDraft = draftHint;
    message().focus();
    if (view !== "conversations") fireEvent.click(screen.getByRole("button", { name: view }));

    await revoke();

    const mode = await screen.findByRole("combobox", { name: /server mode/i });
    const landing = document.getElementById("setup-landing");
    expect(landing).toBeVisible();
    expect(screen.queryByLabelText("Message")).not.toBeInTheDocument();
    expect(screen.queryByText("Hello from Aurora")).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue("Private draft")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Load older messages" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Send" })).not.toBeInTheDocument();
    expect(document.getElementById("recipient-rail-layer")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open in new window" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Unlock sync natively" })).not.toBeInTheDocument();
    await waitFor(() => expect(landing).toContainElement(document.activeElement as HTMLElement));
    mode.focus();
    await act(async () => lateDraft?.({ id: "draft-aurora", conversationId: "aurora", text: "Late private draft", recipientIds: [], attachmentIds: [], revision: "2" }));
    await act(async () => hint?.());
    expect(document.getElementById("setup-landing")).toBe(landing);
    expect(mode).toHaveFocus();
    expect(screen.queryByLabelText("Message")).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue("Late private draft")).not.toBeInTheDocument();
    expect(bridge.pick_attachments).not.toHaveBeenCalled();
    expect(bridge.send_draft).not.toHaveBeenCalled();
    expect(host.sent).toEqual([]);
  });

  it.each([false, true])("keeps a revoked detached composer noneditable without privileged setup (head=%s)", async (head) => {
    openComposerWindow("aurora", head);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await revoke();

    expect(document.getElementById("composer-recovery-notice")).toBeVisible();
    expect(screen.queryByLabelText("Message")).not.toBeInTheDocument();
    expect(screen.queryByRole("tab")).not.toBeInTheDocument();
    expect(screen.queryByText("Hello from Aurora")).not.toBeInTheDocument();
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: head ? "Close bubble" : "Close composer" })).toBeEnabled();
    await act(async () => hint?.());
    expect(screen.queryByLabelText("Message")).not.toBeInTheDocument();
    expect(host.sent).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: head ? "Close bubble" : "Close composer" }));
    await waitFor(() => expect(head ? bridge.close_head_panel : bridge.close_composer).toHaveBeenCalledWith());
    expect(bridge.save_draft).not.toHaveBeenCalled();
  });

  it("keeps an ordinary offline selected conversation out of revoked recovery", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.connection = { state: "offline", origin: "https://example.test" };
    await act(async () => hint?.());
    expect(screen.getByText("Hello from Aurora")).toBeVisible();
    expect(message()).toBeInTheDocument();
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
  });

  it("does not restore the old selected conversation after revoked recovery admits a replacement session", async () => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    let scope = "old-session";
    vi.mocked(bridge.load_state).mockImplementation(async id => ({ ...host.load(id), sessionScopeId: scope }));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const replacement = host.conversations[1];
    await revoke();
    await screen.findByRole("combobox", { name: /server mode/i });

    scope = "replacement-session";
    host.connection = { state: "connected", origin: "https://example.test" };
    host.encryption = { state: "unlocked" };
    host.conversations = [replacement];
    await act(async () => hint?.());

    await waitFor(() => expect(document.getElementById("thread-list")).toBeInTheDocument());
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
    expect(screen.queryByText("Hello from Aurora")).not.toBeInTheDocument();
    expect(screen.queryByText("Hello from River")).not.toBeInTheDocument();
    expect(document.querySelector("[data-header-title]")).not.toHaveTextContent("Aurora");
    expect(screen.queryByRole("button", { name: "Open in new window" })).not.toBeInTheDocument();
    expect(host.sent).toEqual([]);
  });

  it("uses enrollment discovery for a fresh server-required desktop", async () => {
    await landingSnapshot({ connection: { state: "offline", errorCode: "server-required" } });
    render(<App />);
    fireEvent.change(await screen.findByRole("combobox", { name: /server mode/i }), { target: { value: "self-hosted" } });
    fireEvent.change(screen.getByLabelText(/server url/i, { selector: "#self-hosted-url-input" }), { target: { value: "https://server.example" } });
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(bridge.enrollment_discover).toHaveBeenCalledWith("https://server.example"));
  });

  it("reconciles a stale browser claim result after a connected-owner subscription snapshot", async () => {
    const creation = deferred<EnrollmentView>();
    const initial = await fixtureBridge.load_state();
    let current: DesktopSnapshot = {
      ...initial,
      activeConversationId: undefined,
      connection: { state: "offline" as const, errorCode: "server-required" },
    };
    vi.spyOn(bridge, "load_state").mockImplementation(async () => current);
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_discover").mockResolvedValue(enrollment("server", { stage: "setup" }));
    vi.spyOn(bridge, "enrollment_create_owner").mockReturnValue(creation.promise);
    vi.spyOn(bridge, "enrollment_status").mockResolvedValue(enrollment("ready", { owner: true, hasGateway: false }));
    vi.spyOn(bridge, "enrollment_add_phone").mockResolvedValue(enrollment("waiting_phone", { qrPayload: "enrollment", expiresInSeconds: 300 }));

    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    fireEvent.click(await screen.findByRole("button", { name: "Create server" }));
    current = {
      ...current,
      connection: { state: "connected", origin: "https://community.example" },
      deviceRole: "owner",
      gateways: [],
    };
    await act(async () => hint?.());
    await act(async () => creation.resolve(enrollment("server", { stage: "setup" })));

    await waitFor(() => expect(bridge.enrollment_status).toHaveBeenCalledOnce());
    await waitFor(() => expect(bridge.enrollment_add_phone).toHaveBeenCalledWith("transfer"));
    expect(await screen.findByRole("img", { name: /pairing qr/i })).toBeInTheDocument();
  });

  it.each([
    ["native", {}, "https://127.0.0.1:7000"],
    ["browser", { hostKind: "browser" as const, fixedOrigin: "https://community.example" }, "https://community.example"],
  ])("waits for the host connection before showing owner recovery actions in the %s host", async (hostKind, appProps, origin) => {
    const creation = deferred<EnrollmentView>();
    const status = deferred<EnrollmentView>();
    const invitation = deferred<EnrollmentView>();
    const initial = await fixtureBridge.load_state();
    let current: DesktopSnapshot = {
      ...initial,
      activeConversationId: undefined,
      connection: { state: "offline", origin, errorCode: "server-required" },
      encryption: { state: "locked" },
      gateways: [],
      deviceRole: undefined,
    };
    vi.spyOn(bridge, "load_state").mockImplementation(async () => current);
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_discover").mockResolvedValue(enrollment("server", { stage: "setup", origin: current.connection.origin, setupCodeRequired: false }));
    vi.spyOn(bridge, "enrollment_create_owner").mockReturnValue(creation.promise);
    vi.spyOn(bridge, "enrollment_status").mockReturnValue(status.promise);
    vi.spyOn(bridge, "enrollment_add_phone").mockReturnValue(invitation.promise);

    if (hostKind === "native") localStorage.setItem("peppy.setup.mode", "self-hosted");
    render(<App {...appProps} />);
    if (hostKind === "native") {
      fireEvent.change(await screen.findByLabelText(/server url/i, { selector: "#self-hosted-url-input" }), { target: { value: origin } });
      fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    }
    fireEvent.click(await screen.findByRole("button", { name: "Create server" }));

    current = {
      ...current,
      connection: { state: "offline", origin, errorCode: "connecting" },
      encryption: { state: "unlocked" },
      deviceRole: "owner",
      gateways: [],
    };
    await act(async () => hint?.());
    await act(async () => creation.resolve(enrollment("server", { stage: "setup", origin: current.connection.origin, setupCodeRequired: false })));

    await waitFor(() => expect(bridge.enrollment_status).toHaveBeenCalledOnce());
    expect(screen.getByRole("button", { name: "Create server" })).toBeDisabled();
    await act(async () => status.resolve(enrollment("ready", { owner: true, hasGateway: false, origin: current.connection.origin })));
    await waitFor(() => expect(bridge.enrollment_add_phone).toHaveBeenCalledWith("transfer"));
    expect(bridge.enrollment_add_phone).toHaveBeenCalledOnce();
    await act(async () => invitation.resolve(enrollment("ready", { owner: true, hasGateway: false, origin })));
    expect(screen.queryByRole("button", { name: "Show connection code" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Set up phone later" })).not.toBeInTheDocument();

    current = {
      ...current,
      connection: { state: "connected", origin },
    };
    await act(async () => hint?.());

    expect(await screen.findByRole("button", { name: "Show connection code" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Set up phone later" })).toBeEnabled();
  });

  it("keeps the deletion result open and reports subscription-management failures", async () => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue({ ...(await fixtureBridge.hosted_account()), signedIn: true });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({ provider: "apple", manageableIn: "app_store", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    vi.spyOn(bridge, "hosted_delete_account").mockResolvedValue("deleted");
    vi.spyOn(bridge, "open_store_subscriptions").mockRejectedValue(new Error("unavailable"));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete account" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "I understand my account will be deleted in 7 days" }));
    fireEvent.click(document.getElementById("account-delete-submit")!);
    await screen.findByRole("heading", { name: "Account deleted" });

    fireEvent.click(screen.getByRole("button", { name: "Manage App Store subscriptions" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("App Store subscriptions couldn't be opened. Try again.");
    expect(document.getElementById("account-deletion-result-dialog")).toBeInTheDocument();
  });

  it("rechecks a remounted connected owner until its stale status becomes ready", async () => {
    const initial = await fixtureBridge.load_state();
    let current: DesktopSnapshot = {
      ...initial,
      activeConversationId: undefined,
      connection: { state: "offline", origin: "https://community.example", errorCode: "server-required" },
      encryption: { state: "locked" },
      deviceRole: undefined,
      gateways: [],
    };
    vi.spyOn(bridge, "load_state").mockImplementation(async () => current);
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_discover").mockResolvedValue(enrollment("server", { stage: "setup" }));
    vi.spyOn(bridge, "enrollment_status")
      .mockResolvedValueOnce(enrollment("server", { stage: "setup" }))
      .mockResolvedValueOnce(enrollment("ready", { owner: true, hasGateway: false }));
    vi.spyOn(bridge, "enrollment_add_phone").mockResolvedValue(enrollment("waiting_phone", { qrPayload: "enrollment", expiresInSeconds: 300 }));

    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    expect(await screen.findByRole("button", { name: "Create server" })).toBeInTheDocument();
    // Keep jsdom's focus-fixup rendering interval on the real clock.
    await useFakeTimersAfterJsdomFrame({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      current = { ...current, connection: { state: "offline", origin: "https://community.example", errorCode: "connecting" } };
      await act(async () => hint?.());
      expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
      current = { ...current, connection: { state: "connected", origin: "https://community.example" }, deviceRole: "owner" };
      current = { ...current, encryption: { state: "unlocked" } };
      await act(async () => hint?.());
      expect(document.getElementById("enrollment-checking")).toBeInTheDocument();
      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });

      expect(screen.queryByRole("button", { name: "Create server" })).not.toBeInTheDocument();
      expect(screen.getByRole("heading", { name: /connect your phone/i })).toBeInTheDocument();
    } finally {
      cleanupAndRestoreRealTimers();
    }
  });

  it("keeps a locked connected owner on the workbench", async () => {
    await landingSnapshot({
      connection: { state: "connected", origin: "https://example.test" },
      encryption: { state: "locked" },
      gateways: [],
      deviceRole: "owner",
    });

    render(<App />);

    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    await waitFor(() => expect(document.getElementById("thread-list")).toBeInTheDocument());
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
    expect(bridge.enrollment_status).not.toHaveBeenCalled();
  });

  it("hides Connect a phone for owners with a gateway", async () => {
    await landingSnapshot({ connection: { state: "connected", origin: "https://example.test" }, gateways: [SMS_ONLY], deviceRole: "owner" });
    vi.mocked(bridge.enrollment_status).mockResolvedValue(enrollment("ready", { owner: true, hasGateway: true }));
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    expect(screen.queryByRole("button", { name: "Connect a phone" })).not.toBeInTheDocument();
  });

  it("hides Connect a phone for non-owners", async () => {
    await landingSnapshot({ connection: { state: "connected", origin: "https://example.test" }, gateways: [], deviceRole: "joined" });
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    expect(screen.queryByRole("button", { name: "Connect a phone" })).not.toBeInTheDocument();
  });

  it("defers automatic phone setup per origin while titlebar Connect a phone remains available", async () => {
    const refreshedSnapshot = {
      ...await fixtureBridge.load_state(),
      activeConversationId: undefined,
      connection: { state: "connected" as const, origin: "https://example.test" },
      gateways: [],
      deviceRole: "owner" as const,
    };
    const refresh = deferred<DesktopSnapshot>();
    await landingSnapshot({ connection: refreshedSnapshot.connection, gateways: [], deviceRole: "owner" });
    vi.mocked(bridge.enrollment_status).mockResolvedValue(enrollment("ready", { owner: true, hasGateway: false }));
    vi.spyOn(bridge, "enrollment_cancel_phone").mockResolvedValue(enrollment("ready", { owner: true }));
    render(<App />);
    const defer = await screen.findByRole("button", { name: "Set up phone later" });
    vi.mocked(bridge.load_state).mockReturnValue(refresh.promise);

    fireEvent.click(defer);
    await waitFor(() => expect(localStorage.getItem("peppy.setup.phoneDeferred:https://example.test")).toBe("1"));
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Connect a phone" }));
    expect(await screen.findByRole("button", { name: "Set up phone later" })).toBeInTheDocument();

    await act(async () => refresh.resolve(refreshedSnapshot));
    expect(screen.getByRole("button", { name: "Set up phone later" })).toBeInTheDocument();
  });

  it("returns to the selected conversation when titlebar phone setup is cancelled", async () => {
    const cancellation = deferred<void>();
    const snapshot = await fixtureBridge.load_state();
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    vi.spyOn(bridge, "load_state").mockResolvedValue({
      ...snapshot,
      connection: { state: "connected", origin },
      gateways: [],
      deviceRole: "owner",
    });
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_status").mockResolvedValue(enrollment("ready", { owner: true, hasGateway: false }));
    vi.spyOn(bridge, "enrollment_add_phone").mockResolvedValue(enrollment("waiting_phone", { qrPayload: "enrollment", expiresInSeconds: 300 }));
    vi.spyOn(bridge, "enrollment_cancel").mockReturnValue(cancellation.promise);
    render(<App />);

    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Connect a phone" }));
    await screen.findByRole("img", { name: /pairing qr/i });
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    expect(bridge.enrollment_cancel).toHaveBeenCalledOnce();
    expect(document.getElementById("conversation-stage")).not.toBeInTheDocument();
    await act(async () => cancellation.resolve());
    await waitFor(() => expect(document.getElementById("conversation-stage")).toBeInTheDocument());
  });

  it("opens phone setup from Settings devices", async () => {
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    await landingSnapshot({ connection: { state: "connected", origin }, gateways: [SMS_ONLY], deviceRole: "owner" });
    vi.mocked(bridge.enrollment_status).mockResolvedValue(enrollment("ready", { owner: true, hasGateway: true }));
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Add new device" }));

    await waitFor(() => expect(bridge.enrollment_add_phone).toHaveBeenCalledWith("transfer"));
    expect(await screen.findByRole("img", { name: /pairing qr/i })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Settings" })).not.toBeInTheDocument();
  });

  it("returns Settings device focus after cancelling a new device setup", async () => {
    const cancellation = deferred<void>();
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    await landingSnapshot({ connection: { state: "connected", origin }, gateways: [SMS_ONLY], deviceRole: "owner" });
    vi.mocked(bridge.enrollment_status).mockResolvedValue(enrollment("ready", { owner: true, hasGateway: true }));
    vi.mocked(bridge.enrollment_cancel).mockReturnValue(cancellation.promise);
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Add new device" }));
    fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
    await act(async () => cancellation.resolve());

    const settings = await screen.findByRole("region", { name: "Settings" });
    const addDevice = within(settings).getByRole("button", { name: "Add new device" });
    expect(document.getElementById("settings-devices")).toBeInTheDocument();
    await waitFor(() => expect(document.activeElement).toBe(addDevice));
  });

  it("returns to Settings after a new phone joins", async () => {
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    await landingSnapshot({ connection: { state: "connected", origin }, gateways: [SMS_ONLY], deviceRole: "owner" });
    vi.mocked(bridge.enrollment_status).mockResolvedValue(enrollment("ready", { owner: true, hasGateway: true }));
    vi.mocked(bridge.enrollment_add_phone).mockResolvedValue(enrollment("phone_connected"));
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Add new device" }));
    await waitFor(() => expect(bridge.enrollment_add_phone).toHaveBeenCalledWith("transfer"));

    const settings = await screen.findByRole("region", { name: "Settings" });
    const addDevice = within(settings).getByRole("button", { name: "Add new device" });
    await waitFor(() => expect(document.activeElement).toBe(addDevice));
    expect(document.getElementById("enrollment-qr-image")).not.toBeInTheDocument();
  });

  it("returns to Settings when a new device setup is put off", async () => {
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    await landingSnapshot({ connection: { state: "connected", origin }, gateways: [SMS_ONLY], deviceRole: "owner" });
    vi.mocked(bridge.enrollment_status).mockResolvedValue(enrollment("ready", { owner: true, hasGateway: true }));
    vi.spyOn(bridge, "enrollment_cancel_phone").mockResolvedValue(enrollment("ready", { owner: true, hasGateway: true }));
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Add new device" }));
    await screen.findByRole("img", { name: /pairing qr/i });
    fireEvent.click(screen.getByRole("button", { name: "Set up phone later" }));

    const settings = await screen.findByRole("region", { name: "Settings" });
    const addDevice = within(settings).getByRole("button", { name: "Add new device" });
    await waitFor(() => expect(document.activeElement).toBe(addDevice));
    expect(document.getElementById("enrollment-qr-image")).not.toBeInTheDocument();
  });

  it("hides Add new device in Settings for non-owners", async () => {
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    await landingSnapshot({ connection: { state: "connected", origin }, gateways: [SMS_ONLY], deviceRole: "joined" });
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));

    expect(await screen.findByRole("region", { name: "Settings" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add new device" })).not.toBeInTheDocument();
  });

  it("disables Connect a phone while disconnected or locked", async () => {
    await landingSnapshot({ connection: { state: "offline", errorCode: "offline" }, gateways: [], deviceRole: "owner" });
    const { unmount } = render(<App />);
    const disconnected = await screen.findByRole("button", { name: "Connect a phone" });
    expect(disconnected).toBeDisabled();
    expect(disconnected).toHaveAttribute("title", "Connect a phone (available when connected and unlocked)");
    unmount();

    await landingSnapshot({ connection: { state: "connected", origin: "https://example.test" }, encryption: { state: "locked" }, gateways: [], deviceRole: "owner" });
    render(<App />);
    const encryptionLocked = await screen.findByRole("button", { name: "Connect a phone" });
    expect(encryptionLocked).toBeDisabled();
    expect(encryptionLocked).toHaveAttribute("title", "Connect a phone (available when connected and unlocked)");
  });

  it("disables Connect a phone while the app lock is engaged", async () => {
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    await landingSnapshot({ connection: { state: "connected", origin }, gateways: [], deviceRole: "owner" });
    vi.spyOn(bridge, "get_app_lock_status").mockResolvedValue({ enabled: true, locked: true, storageAvailable: true, pending: false });
    render(<App />);
    const action = await screen.findByRole("button", { name: "Connect a phone" });
    await waitFor(() => expect(action).toBeDisabled());
    expect(action).toHaveAttribute("title", "Connect a phone (available when connected and unlocked)");
  });

  it("refreshes after phone enrollment without requesting the legacy sync unlock", async () => {
    await landingSnapshot({ mode: "browser", connection: { state: "offline" }, encryption: { state: "preview" } });
    vi.mocked(bridge.enrollment_discover).mockResolvedValue(enrollment("phone_connected"));
    const unlock = vi.spyOn(bridge, "unlock_sync");
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(2));
    expect(unlock).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog", { name: "Unlock Peppy" })).not.toBeInTheDocument();
  });

  it("leaves browser unlock to setup when setup is active", async () => {
    await landingSnapshot({ mode: "browser", connection: { state: "offline", errorCode: "server-required" }, encryption: { state: "locked" } });
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await waitFor(() => expect(document.getElementById("setup-landing")).toBeInTheDocument());
    expect(screen.queryByRole("dialog", { name: "Unlock Peppy" })).not.toBeInTheDocument();
  });

  it("starts native phone pairing without invoking the sync unlock for an unlocked owner", async () => {
    const origin = "https://example.test";
    localStorage.setItem(`peppy.setup.phoneDeferred:${origin}`, "1");
    await landingSnapshot({
      connection: { state: "connected", origin },
      encryption: { state: "unlocked" },
      gateways: [],
      deviceRole: "owner",
    });
    vi.mocked(bridge.enrollment_status).mockResolvedValue(enrollment("ready", { owner: true, hasGateway: false }));
    const unlock = vi.spyOn(bridge, "unlock_sync");
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Connect a phone" }));
    expect(await screen.findByText("Connect your phone")).toBeInTheDocument();
    expect(unlock).not.toHaveBeenCalled();
  });

  it("keeps an unlocked native session that is offline without a selected conversation on the workbench", async () => {
    await landingSnapshot({ connection: { state: "offline", errorCode: "offline" }, encryption: { state: "unlocked" } });
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    await waitFor(() => expect(document.getElementById("thread-list")).toBeInTheDocument());
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
    expect(document.getElementById("system-ribbon")).toHaveTextContent("Server offline");
    expect(document.getElementById("system-ribbon")).toHaveTextContent("Peppy will reconnect automatically.");
    /* One global ribbon: a direct child of the shell, outside the content pane. */
    const ribbon = document.getElementById("system-ribbon")!;
    expect(ribbon.parentElement).toBe(document.getElementById("desktop-shell"));
    expect(ribbon.closest("#desktop-body")).toBeNull();
    expect(ribbon.nextElementSibling?.id).toBe("system-ribbon-announcement");
    expect(document.querySelectorAll("#system-ribbon")).toHaveLength(1);
    expect(document.querySelector("[data-status-trigger]")).toHaveAttribute("data-status-tone", "warning");
    expect(document.getElementById("connection-status")).toHaveAttribute("data-server-unreachable");
  });

  it("retains initial setup through a credentialed outage and clears it after reconnecting", async () => {
    const creation = deferred<EnrollmentView>();
    const initial = await fixtureBridge.load_state();
    let current: DesktopSnapshot = {
      ...initial,
      activeConversationId: undefined,
      connection: { state: "offline", origin: "https://example.test", errorCode: "server-required" },
      encryption: { state: "locked" },
      gateways: [],
      deviceRole: undefined,
    };
    vi.spyOn(bridge, "load_state").mockImplementation(async () => current);
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_discover").mockResolvedValue(enrollment("server", { stage: "setup" }));
    vi.spyOn(bridge, "enrollment_create_owner").mockReturnValue(creation.promise);

    render(<App hostKind="browser" fixedOrigin="https://example.test" />);
    fireEvent.click(await screen.findByRole("button", { name: "Create server" }));
    current = {
      ...current,
      connection: { state: "offline", origin: "https://example.test", errorCode: "server-unavailable" },
      encryption: { state: "unlocked" },
      deviceRole: "owner",
      gateways: [SMS_ONLY],
    };
    await act(async () => hint?.());

    expect(document.getElementById("setup-landing")).toBeInTheDocument();
    expect(document.getElementById("system-ribbon")).toHaveTextContent("Server offline");
    current = { ...current, connection: { state: "connected", origin: "https://example.test" } };
    await act(async () => hint?.());
    await waitFor(() => expect(document.getElementById("setup-landing")).not.toBeInTheDocument());
  });

  it("does not present an offline banner while a connection is unknown", async () => {
    await landingSnapshot({ connection: { state: "offline", errorCode: "connecting" }, encryption: { state: "unlocked" } });
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    expect(document.getElementById("system-ribbon")).not.toBeInTheDocument();
    expect(document.getElementById("system-ribbon-announcement")).toHaveTextContent("");
  });

  it("keeps the onboarding header when SetupLanding is displayed", async () => {
    await landingSnapshot({ connection: { state: "offline", errorCode: "server-required" } });
    render(<App />);
    await waitFor(() => expect(document.getElementById("setup-landing")).toBeInTheDocument());
    expect(document.querySelector("[data-header-title]")?.textContent).toBe("Set up Peppy");
  });

  it("shows the neutral Peppy header for a completed empty inbox", async () => {
    await landingSnapshot({
      connection: { state: "connected", origin: "https://example.test" },
      encryption: { state: "unlocked" },
      gateways: [SMS_ONLY],
      deviceRole: "owner",
      conversations: [],
    });
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    await waitFor(() => expect(document.querySelector("[data-header-title]")?.textContent).toBe("Peppy"));
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
  });

  it("shows the neutral Peppy header for a deferred owner without a phone", async () => {
    localStorage.setItem("peppy.setup.phoneDeferred:https://example.test", "1");
    await landingSnapshot({
      connection: { state: "connected", origin: "https://example.test" },
      encryption: { state: "unlocked" },
      gateways: [],
      deviceRole: "owner",
      conversations: [],
    });
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    await waitFor(() => expect(document.querySelector("[data-header-title]")?.textContent).toBe("Peppy"));
    expect(document.getElementById("setup-landing")).not.toBeInTheDocument();
  });
});

let host: ReturnType<typeof createHost>;
let hint: (() => void) | undefined;
const hintListeners = new Set<() => void>();
const broadcastHint = () => {
  for (const listener of [...hintListeners]) listener();
};
// Native accepts a send before its response returns, so the host row clears first.
const delayAcceptedSend = () => {
  const response = deferred<void>();
  vi.mocked(bridge.send_draft).mockImplementationOnce(async (input) => {
    const accepted = host.send(input);
    await response.promise;
    return accepted;
  });
  return response;
};
// The destination row the host reports after a draft-moved rejection of the send.
const rejectSendAsMovedToRiver = () => {
  host.drafts.set("river", { id: "draft-river", conversationId: "river", text: "destination hello", recipientIds: [], attachmentIds: [], revision: "1" });
  vi.mocked(bridge.send_draft).mockRejectedValueOnce({
    code: "draft-moved",
    message: "moved",
    details: { conversationId: "river", draftId: "draft-river", currentRevision: "4" },
  });
};
let lifecycle: ((request: { id: string; action: "quit" | "close" | "collapse" }) => void) | undefined;
let lifecycleDispose: () => void;
let lifecycleFinished: ((result: { id: string; ok: boolean }) => void) | undefined;
let lifecycleFinishedDispose: () => void;
let draftHint: ((draft: Draft) => void) | undefined;
let draftDispose: () => void;

beforeEach(() => {
  resetAppStorage();
  vi.restoreAllMocks();
  host = createHost();
  hint = undefined;
  hintListeners.clear();
  lifecycle = undefined;
  lifecycleDispose = vi.fn();
  lifecycleFinished = undefined;
  lifecycleFinishedDispose = vi.fn();
  draftHint = undefined;
  draftDispose = vi.fn();
  installAppHost(host, {
    set lifecycle(listener: NonNullable<typeof lifecycle>) { lifecycle = listener; },
    set lifecycleFinished(listener: NonNullable<typeof lifecycleFinished>) { lifecycleFinished = listener; },
    subscribe() { hint = broadcastHint; },
    set drafts(listener: NonNullable<typeof draftHint>) { draftHint = listener; },
    get lifecycleDispose() { return lifecycleDispose; },
    get lifecycleFinishedDispose() { return lifecycleFinishedDispose; },
    get draftDispose() { return draftDispose; },
    hintListeners,
  });
});
afterEach(() => cleanupAppTest());

describe("MCP authorization routing", () => {
  it("does not offer or queue mismatch unlock while setup is shown", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    const mismatch = { ...snapshot, mode: "browser" as const, encryption: { state: "mismatch" as const } };
    const load = vi.spyOn(bridge, "load_state").mockResolvedValue({ ...mismatch, conversations: [], activeConversationId: undefined, connection: { state: "offline", errorCode: "server-required" } });
    const legacy = vi.spyOn(bridge, "unlock_sync");
    bridge.unlock_with_passphrase = vi.fn();
    try {
      render(<App hostKind="browser" fixedOrigin="https://community.example" />);
      await waitFor(() => expect(document.getElementById("setup-landing")).toBeInTheDocument());
      expect(document.getElementById("mcp-authorization-waiting")).toBeInTheDocument();
      expect(document.getElementById("mcp-authorization-mismatch-unlock")).toBeNull();
      expect(screen.queryByRole("dialog", { name: "Unlock new messages" })).not.toBeInTheDocument();
      load.mockResolvedValue(mismatch);
      await act(async () => hint?.());
      await waitFor(() => expect(document.getElementById("mcp-authorization-mismatch-unlock")).toBeInTheDocument());
      expect(screen.queryByRole("dialog", { name: "Unlock new messages" })).not.toBeInTheDocument();
      expect(legacy).not.toHaveBeenCalled();
    } finally { delete bridge.unlock_with_passphrase; }
  });

  it.each(["locked", "mismatch"] as const)("opens the browser %s modal from Settings", async state => {
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, mode: "browser", encryption: { state } });
    const legacy = vi.spyOn(bridge, "unlock_sync");
    bridge.unlock_with_passphrase = vi.fn();
    try {
      render(<App hostKind="browser" fixedOrigin="https://community.example" />);
      if (state === "locked") {
        await screen.findByRole("dialog", { name: "Unlock Peppy" });
        fireEvent.click(screen.getByText("Not now"));
      } else await screen.findByText("Hello from Aurora");
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      const button = await screen.findByRole("button", { name: "Unlock sync" });
      expect(Boolean(document.getElementById("settings-sync-key-changed-note"))).toBe(state === "mismatch");
      fireEvent.click(button);
      expect(await screen.findByRole("dialog", { name: state === "locked" ? "Unlock Peppy" : "Unlock new messages" })).toBeInTheDocument();
      expect(legacy).not.toHaveBeenCalled();
      if (state === "mismatch") {
        fireEvent.click(screen.getByText("Cancel"));
        expect(button).toHaveFocus();
      }
    } finally { delete bridge.unlock_with_passphrase; }
  });

  it("uses the legacy Settings unlock when passphrase unlock is unavailable", async () => {
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, mode: "browser", encryption: { state: "mismatch" } });
    const legacy = vi.spyOn(bridge, "unlock_sync").mockResolvedValue(undefined);
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Unlock sync" }));
    await waitFor(() => expect(legacy).toHaveBeenCalledOnce());
  });

  it.each(["unlocked-browser", "native-snapshot"] as const)("hides ineligible Settings unlock for a modern browser: %s", async state => {
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, mode: state === "native-snapshot" ? "native" : "browser", encryption: { state: "unlocked" } });
    const legacy = vi.spyOn(bridge, "unlock_sync");
    bridge.unlock_with_passphrase = vi.fn();
    try {
      render(<App hostKind="browser" fixedOrigin="https://community.example" />);
      await screen.findByText("Hello from Aurora");
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      expect(screen.queryByRole("button", { name: "Unlock sync" })).not.toBeInTheDocument();
      expect(legacy).not.toHaveBeenCalled();
    } finally { delete bridge.unlock_with_passphrase; }
  });

  it("opens the key-changed modal from the MCP banner and closes it on unlock", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    const mismatch = { ...snapshot, mode: "browser" as const, deviceRole: "owner" as const, sessionScopeId: "session-a", encryption: { state: "mismatch" as const } };
    const load = vi.spyOn(bridge, "load_state").mockResolvedValue(mismatch);
    const legacy = vi.spyOn(bridge, "unlock_sync");
    bridge.unlock_with_passphrase = vi.fn().mockResolvedValue({ remember: "skipped" });
    vi.spyOn(bridge, "mcp_authorization").mockResolvedValue({ id: "request-1", clientName: "Claude", requestedScopes: ["conversations:read"], serverOrigin: "https://push.example.com", resource: "https://push.example.com/mcp", clientId: "client-1", redirectOrigin: "https://client.example", redirectIsLoopback: false });
    try {
      render(<App hostKind="browser" fixedOrigin="https://community.example" />);
      await waitFor(() => expect(document.getElementById("mcp-authorization-mismatch-unlock")).toBeInTheDocument());
      fireEvent.click(document.getElementById("mcp-authorization-mismatch-unlock")!);
      expect(await screen.findByRole("dialog", { name: "Unlock new messages" })).toBeVisible();
      expect(legacy).not.toHaveBeenCalled();
      load.mockResolvedValue({ ...mismatch, encryption: { state: "unlocked" } });
      await act(async () => hint?.());
      await waitFor(() => expect(screen.queryByRole("dialog", { name: "Unlock new messages" })).not.toBeInTheDocument());
      expect(await screen.findByRole("dialog", { name: "Authorize MCP client" })).toBeInTheDocument();
      expect(document.getElementById("browser-unlock-remember-failed")).toBeNull();
      await waitFor(() => expect(document.getElementById("mcp-authorization-waiting")).not.toBeInTheDocument());
    } finally { delete bridge.unlock_with_passphrase; }
  });

  it("waits for an unlocked snapshot after submitting a key-changed phrase", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    const mismatch = { ...snapshot, mode: "browser" as const, deviceRole: "owner" as const, sessionScopeId: "session-a", encryption: { state: "mismatch" as const } };
    const load = vi.spyOn(bridge, "load_state").mockResolvedValue(mismatch);
    const unlock = vi.fn().mockResolvedValue({ remember: "skipped" });
    bridge.unlock_with_passphrase = unlock;
    try {
      render(<App hostKind="browser" fixedOrigin="https://community.example" />);
      await waitFor(() => expect(document.getElementById("mcp-authorization-mismatch-unlock")).toBeInTheDocument());
      fireEvent.click(document.getElementById("mcp-authorization-mismatch-unlock")!);
      fireEvent.change(screen.getByLabelText("Vault key phrase"), { target: { value: "current phrase" } });
      fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
      await waitFor(() => expect(unlock).toHaveBeenCalledWith("current phrase", false));
      expect(screen.queryByRole("dialog", { name: "Authorize MCP client" })).not.toBeInTheDocument();
      expect(screen.getByRole("dialog", { name: "Unlock new messages" })).toBeInTheDocument();
      load.mockResolvedValue({ ...mismatch, encryption: { state: "unlocked" } });
      await act(async () => hint?.());
      await waitFor(() => expect(screen.queryByRole("dialog", { name: "Unlock new messages" })).not.toBeInTheDocument());
      expect(await screen.findByRole("dialog", { name: "Authorize MCP client" })).toBeInTheDocument();
    } finally { delete bridge.unlock_with_passphrase; }
  });

  it("lets a locked browser defer and reopen unlock while suppressing the MCP banner", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, mode: "browser", encryption: { ...snapshot.encryption, state: "locked" } });
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    const dialog = await screen.findByRole("dialog", { name: "Unlock Peppy" });
    expect(dialog.closest("#conversation-pane")).toBeNull();
    expect(document.getElementById("mcp-authorization-waiting")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Not now" }));
    const notice = document.getElementById("browser-locked-notice")!;
    expect(notice.closest("#conversation-pane")).toBeNull();
    expect(notice).toHaveTextContent("An AI client is waiting for your approval. Unlock Peppy to review it.");
    fireEvent.click(within(notice).getByRole("button", { name: "Unlock" }));
    expect(screen.getByRole("dialog", { name: "Unlock Peppy" })).toBeInTheDocument();
  });

  it("recovers from another tab's failed unlock when the next snapshot remains locked", async () => {
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, mode: "browser", encryption: { ...snapshot.encryption, state: "locked" } });
    bridge.unlock_with_passphrase = vi.fn().mockRejectedValue({ code: "busy" });
    try {
      render(<App hostKind="browser" fixedOrigin="https://community.example" />);
      await screen.findByRole("dialog", { name: "Unlock Peppy" });
      await useFakeTimersAfterJsdomFrame({ toFake: ["setTimeout", "clearTimeout", "Date"] });
      fireEvent.change(screen.getByLabelText("Vault key phrase"), { target: { value: "phrase" } });
      await act(async () => { fireEvent.submit(document.getElementById("browser-unlock-modal-form")!); });
      expect(screen.getByText("Another unlock is in progress…")).toBeVisible();
      await act(async () => hint?.());
      act(() => vi.advanceTimersByTime(10_000));
      expect(screen.getByLabelText("Vault key phrase")).toBeEnabled();
      expect(screen.getByText("Not now")).toBeEnabled();
    } finally {
      cleanupAndRestoreRealTimers();
      delete bridge.unlock_with_passphrase;
    }
  });

  it("offers unlock on the browser mismatch banner", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, mode: "browser", encryption: { ...snapshot.encryption, state: "mismatch" } });
    const unlock = vi.spyOn(bridge, "unlock_sync").mockRejectedValue(new Error("offline"));
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await waitFor(() => expect(document.getElementById("mcp-authorization-waiting")).not.toBeNull());
    fireEvent.click(within(document.getElementById("mcp-authorization-waiting")!).getByRole("button", { name: "Unlock" }));
    expect(unlock).toHaveBeenCalledOnce();
    await screen.findByText("Peppy couldn't unlock. Try again.");
    expect(document.getElementById("mcp-authorization-waiting")?.closest("#conversation-pane")).toBeNull();
  });

  it("opens owner consent after browser unlock and reports a failed remember", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    const locked = { ...snapshot, mode: "browser" as const, deviceRole: "owner" as const, sessionScopeId: "session-a", encryption: { ...snapshot.encryption, state: "locked" as const } };
    const load = vi.spyOn(bridge, "load_state").mockResolvedValue(locked);
    bridge.unlock_with_passphrase = vi.fn().mockResolvedValue({ remember: "failed" });
    vi.spyOn(bridge, "mcp_authorization").mockResolvedValue({ id: "request-1", clientName: "Claude", requestedScopes: ["conversations:read"], serverOrigin: "https://push.example.com", resource: "https://push.example.com/mcp", clientId: "client-1", redirectOrigin: "https://client.example", redirectIsLoopback: false });
    vi.spyOn(bridge, "mcp_status").mockResolvedValue({ vaultId: "11111111-1111-4111-8111-111111111111", available: true, serverOrigin: "https://push.example.com", hosted: true, device: null });
    try {
      render(<App hostKind="browser" fixedOrigin="https://community.example" />);
      await screen.findByRole("dialog", { name: "Unlock Peppy" });
      fireEvent.change(screen.getByLabelText("Vault key phrase"), { target: { value: "phrase" } });
      fireEvent.submit(document.getElementById("browser-unlock-modal-form")!);
      await waitFor(() => expect(bridge.unlock_with_passphrase).toHaveBeenCalled());
      load.mockResolvedValue({ ...locked, encryption: { ...locked.encryption, state: "unlocked" } });
      await act(async () => hint?.());
      const consent = await screen.findByRole("dialog", { name: "Authorize MCP client" });
      expect(consent.closest("#conversation-pane")).toBeNull();
      expect(document.getElementById("browser-unlock-remember-failed")?.closest("#conversation-pane")).toBeNull();
      const notice = document.getElementById("browser-unlock-remember-failed")!;
      expect(notice.querySelector("p")?.textContent).toBe("Peppy couldn't remember your key phrase on this browser, so you'll be asked again next time.");
      expect(notice).toHaveAttribute("data-app-notice-severity", "warning");
      expect(notice).not.toHaveAttribute("data-remember-failed-reason");
      expect(within(notice).getAllByRole("button")).toHaveLength(1);
      fireEvent.click(within(notice).getByRole("button", { name: "Dismiss" }));
      expect(document.getElementById("browser-unlock-remember-failed")).toBeNull();
      expect(document.getElementById("browser-unlock-remember-failed-sign-in")).toBeNull();
    } finally {
      delete bridge.unlock_with_passphrase;
    }
  });

  it("times out the approval scope loading notice", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, deviceRole: "owner", sessionScopeId: undefined, encryption: { ...snapshot.encryption, state: "unlocked" } });
    await useFakeTimersAfterJsdomFrame({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      await act(async () => { render(<App />); });
      expect(screen.getByText("Loading the approval request…")).toBeInTheDocument();
      act(() => { vi.advanceTimersByTime(10_000); });
      expect(screen.getByText("Couldn't load the approval request. Reload the page to try again.")).toBeInTheDocument();
      expect(document.getElementById("mcp-authorization-waiting")).toHaveAttribute("data-mcp-authorization-waiting", "timed-out");
      expect(document.getElementById("mcp-authorization-waiting")).toHaveAttribute("data-app-notice-severity", "warning");
    } finally {
      cleanupAndRestoreRealTimers();
    }
  });
  it("does not load a URL authorization request for a locked or nonowner session", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    const authorization = vi.spyOn(bridge, "mcp_authorization");
    vi.spyOn(bridge, "load_state")
      .mockResolvedValueOnce({ ...snapshot, encryption: { ...snapshot.encryption, state: "locked" } })
      .mockResolvedValueOnce({ ...snapshot, deviceRole: "device" });

    const { unmount } = render(<App />);
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalled());
    expect(authorization).not.toHaveBeenCalled();

    unmount();
    render(<App />);
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(2));
    expect(authorization).not.toHaveBeenCalled();
  });

  it("shows a locked owner the waiting notice, and Dismiss clears the URL without denying", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, deviceRole: "owner", encryption: { ...snapshot.encryption, state: "locked" } });
    const authorization = vi.spyOn(bridge, "mcp_authorization");
    const deny = vi.spyOn(bridge, "mcp_deny_authorization");

    render(<App />);
    const notice = await waitFor(() => {
      const element = document.getElementById("mcp-authorization-waiting");
      expect(element).not.toBeNull();
      return element as HTMLElement;
    });
    expect(notice).toHaveAttribute("data-mcp-authorization-waiting", "locked");
    expect(within(notice).getByText("An AI client is waiting for owner approval. Unlock Peppy to continue.")).toBeInTheDocument();

    fireEvent.click(within(notice).getByRole("button", { name: "Dismiss" }));
    await waitFor(() => expect(document.getElementById("mcp-authorization-waiting")).toBeNull());
    expect(new URLSearchParams(window.location.search).has("mcp_authorize")).toBe(false);
    expect(deny).not.toHaveBeenCalled();
    expect(authorization).not.toHaveBeenCalled();
  });

  it("shows a non-owner the approval-device notice while the vault is unlocked", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, deviceRole: "device", sessionScopeId: "session-a", encryption: { ...snapshot.encryption, state: "unlocked" } });
    const authorization = vi.spyOn(bridge, "mcp_authorization");

    render(<App />);
    const notice = await waitFor(() => {
      const element = document.getElementById("mcp-authorization-waiting");
      expect(element).not.toBeNull();
      return element as HTMLElement;
    });
    expect(notice).toHaveAttribute("data-mcp-authorization-waiting", "non-owner");
    expect(within(notice).getByText("Only the vault owner can approve AI clients. Start this connection from the vault owner's browser.")).toBeInTheDocument();
    expect(authorization).not.toHaveBeenCalled();
  });

  it("shows no waiting notice to an unlocked owner, who gets the consent dialog instead", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, sessionScopeId: "session-a", deviceRole: "owner", encryption: { ...snapshot.encryption, state: "unlocked" } });
    vi.spyOn(bridge, "mcp_authorization").mockResolvedValue({ id: "request-1", clientName: "Claude", requestedScopes: ["conversations:read"], serverOrigin: "https://push.example.com", resource: "https://push.example.com/mcp", clientId: "client-1", redirectOrigin: "https://client.example", redirectIsLoopback: false });
    vi.spyOn(bridge, "mcp_status").mockResolvedValue({ vaultId: "11111111-1111-4111-8111-111111111111", available: true, serverOrigin: "https://push.example.com", hosted: true, device: null });

    render(<App />);
    await screen.findByRole("dialog", { name: "Authorize MCP client" });
    expect(document.getElementById("mcp-authorization-waiting")).toBeNull();
  });

  it("returns focus to the desktop shell when URL consent closes from a conversation", async () => {
    window.history.replaceState({}, "", "/?mcp_authorize=request-1");
    const snapshot = await fixtureBridge.load_state();
    vi.spyOn(bridge, "load_state").mockResolvedValue({ ...snapshot, sessionScopeId: "session-a", deviceRole: "owner", encryption: { ...snapshot.encryption, state: "unlocked" } });
    vi.spyOn(bridge, "mcp_authorization").mockResolvedValue({ id: "request-1", clientName: "Claude", requestedScopes: ["conversations:read"], serverOrigin: "https://push.example.com", resource: "https://push.example.com/mcp", clientId: "client-1", redirectOrigin: "https://client.example", redirectIsLoopback: false });
    vi.spyOn(bridge, "mcp_status").mockResolvedValue({ vaultId: "11111111-1111-4111-8111-111111111111", available: true, serverOrigin: "https://push.example.com", hosted: true, device: null });

    render(<App />);
    const dialog = await screen.findByRole("dialog", { name: "Authorize MCP client" });
    fireEvent(dialog, new Event("cancel", { cancelable: true }));

    await waitFor(() => expect(document.getElementById("desktop-shell")).toHaveFocus());
  });
});

describe("lazy conversation history", () => {
  it("marks the initial conversation load busy", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const refresh = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(refresh.promise);
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));

    expect(await screen.findByRole("log", { name: "Messages" })).toHaveAttribute("aria-busy", "true");
  });

  it("loads older history after an upward scroll enters one list viewport from the top", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    const loadHistory = vi.spyOn(bridge, "load_history").mockReturnValue(page.promise);
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await screen.findByRole("button", { name: "Load older messages" });
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      list.scrollTop = 300;
      fireEvent.scroll(list);
      list.scrollTop = 100;
      fireEvent.scroll(list);

      await waitFor(() => expect(loadHistory).toHaveBeenCalledOnce());
      list.scrollTop = 0;
      fireEvent.scroll(list);
      expect(loadHistory).toHaveBeenCalledOnce();

      await act(async () => page.resolve({ conversationId: conversation.id, messages: [], hasMore: true }));
      expect(loadHistory).toHaveBeenCalledOnce();
    } finally {
      restoreGeometry();
    }
  });

  it("does not auto-load history for downward or programmatic scrolls", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    host.conversations[0].hasOlderMessages = true;
    const loadHistory = vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: "aurora",
      messages: [],
      hasMore: true,
    });
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await screen.findByRole("button", { name: "Load older messages" });
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      list.setAttribute("data-scroll-programmatic", "");
      list.scrollTop = 50;
      fireEvent.scroll(list);
      list.removeAttribute("data-scroll-programmatic");
      list.scrollTop = 150;
      fireEvent.scroll(list);
      list.setAttribute("data-scroll-programmatic", "");
      list.scrollTop = 0;
      fireEvent.scroll(list);

      expect(loadHistory).not.toHaveBeenCalled();
    } finally {
      restoreGeometry();
    }
  });

  it("loads history from upward wheel input at the top of a short list", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 100 });
    host.conversations[0].hasOlderMessages = true;
    const loadHistory = vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: "aurora",
      messages: [],
      hasMore: false,
    });
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await screen.findByRole("button", { name: "Load older messages" });
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      list.scrollTop = 0;
      fireEvent.wheel(list, { deltaY: -1 });

      await waitFor(() => expect(loadHistory).toHaveBeenCalledOnce());
    } finally {
      restoreGeometry();
    }
  });

  it("blocks automatic history input after an error until Retry is explicitly activated", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const loadHistory = vi.spyOn(bridge, "load_history")
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce({ conversationId: conversation.id, messages: [], hasMore: false });
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
      await screen.findByRole("button", { name: "Retry loading older messages" });
      list.scrollTop = 0;
      fireEvent.scroll(list);
      fireEvent.wheel(list, { deltaY: -1 });
      expect(loadHistory).toHaveBeenCalledOnce();

      fireEvent.click(screen.getByRole("button", { name: "Retry loading older messages" }));
      await waitFor(() => expect(loadHistory).toHaveBeenCalledTimes(2));
    } finally {
      restoreGeometry();
    }
  });

  it("ignores downward wheels and duplicate upward wheels while a history page is in flight", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    const loadHistory = vi.spyOn(bridge, "load_history").mockReturnValue(page.promise);
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await screen.findByRole("button", { name: "Load older messages" });
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      list.scrollTop = 0;
      fireEvent.wheel(list, { deltaY: 1 });
      expect(loadHistory).not.toHaveBeenCalled();
      fireEvent.wheel(list, { deltaY: -1 });
      await waitFor(() => expect(loadHistory).toHaveBeenCalledOnce());
      fireEvent.wheel(list, { deltaY: -1 });
      expect(loadHistory).toHaveBeenCalledOnce();
      await act(async () => page.resolve({ conversationId: conversation.id, messages: [], hasMore: false }));
    } finally {
      restoreGeometry();
    }
  });

  it("stops automatic history input after exhaustion", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const loadHistory = vi.spyOn(bridge, "load_history").mockResolvedValue({ conversationId: conversation.id, messages: [], hasMore: false });
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await screen.findByRole("button", { name: "Load older messages" });
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      list.scrollTop = 0;
      fireEvent.wheel(list, { deltaY: -1 });
      await waitFor(() => expect(loadHistory).toHaveBeenCalledOnce());
      await screen.findByText("Beginning of conversation");
      list.scrollTop = 0;
      fireEvent.scroll(list);
      fireEvent.wheel(list, { deltaY: -1 });
      expect(loadHistory).toHaveBeenCalledOnce();
    } finally {
      restoreGeometry();
    }
  });

  it("loads a second history page only after a fresh upward wheel", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const loadHistory = vi.spyOn(bridge, "load_history")
      .mockResolvedValueOnce({ conversationId: conversation.id, messages: [], hasMore: true })
      .mockResolvedValueOnce({ conversationId: conversation.id, messages: [], hasMore: false });
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await screen.findByRole("button", { name: "Load older messages" });
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      list.scrollTop = 0;
      fireEvent.wheel(list, { deltaY: -1 });
      await waitFor(() => expect(loadHistory).toHaveBeenCalledOnce());
      await waitFor(() => expect(document.getElementById("history-load-band")).toHaveAttribute("data-history-state", "idle"));
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      expect(loadHistory).toHaveBeenCalledOnce();
      fireEvent.wheel(list, { deltaY: -1 });
      await waitFor(() => expect(loadHistory).toHaveBeenCalledTimes(2));
    } finally {
      restoreGeometry();
    }
  });

  it("clears a detached older-page pending state and reports a mismatched conversation response", async () => {
    const conversation = host.conversations[0];
    const target = conversation.messages[0];
    const older = deferred<Awaited<ReturnType<typeof bridge.load_message_window>>>();
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "target",
      items: [{ kind: "message", conversationId: conversation.id, messageId: target.id, title: "Aurora", snippet: target.body, timestamp: target.timestamp }],
      indexState: "ready",
      hasMore: { conversation: false, message: false, contact: false },
    });
    vi.spyOn(bridge, "load_message_window")
      .mockResolvedValueOnce({ conversationId: conversation.id, messages: [target], hasOlder: true, hasNewer: true })
      .mockReturnValueOnce(older.promise);
    render(<App />);
    await screen.findByText(target.body);
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "target" } });
    const result = await waitFor(() => {
      const hit = document.querySelector<HTMLElement>("[data-search-hit]");
      expect(hit).not.toBeNull();
      return hit!;
    });
    fireEvent.click(result!);
    await screen.findByRole("button", { name: "Load older messages" });

    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    expect((await screen.findByRole("button", { name: "Load newer messages" }))).toBeDisabled();
    await act(async () => older.resolve({ conversationId: "river", messages: [], hasOlder: true, hasNewer: true }));
    await screen.findByRole("alert");
    expect(screen.getByRole("button", { name: "Load newer messages" })).not.toBeDisabled();
  });

  it("rejects an old detached newer page while the new scope latest read fails", async () => {
    const conversation = host.conversations[0];
    const target = conversation.messages[0];
    const newer = deferred<Awaited<ReturnType<typeof bridge.load_message_window>>>();
    const latest = deferred<DesktopSnapshot>();
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "target", items: [{ kind: "message", conversationId: conversation.id, messageId: target.id, title: "Aurora", snippet: target.body, timestamp: target.timestamp }],
      indexState: "ready", hasMore: { conversation: false, message: false, contact: false },
    });
    vi.spyOn(bridge, "load_message_window")
      .mockResolvedValueOnce({ conversationId: conversation.id, messages: [target], hasOlder: true, hasNewer: true })
      .mockReturnValueOnce(newer.promise);
    render(<App />);
    await screen.findByText(target.body);
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "target" } });
    const result = await waitFor(() => {
      const hit = document.querySelector<HTMLElement>("[data-search-hit]");
      expect(hit).not.toBeNull();
      return hit!;
    });
    fireEvent.click(result);
    fireEvent.click(await screen.findByRole("button", { name: "Load newer messages" }));
    await waitFor(() => expect(bridge.load_message_window).toHaveBeenCalledWith({
      direction: "newer", conversationId: conversation.id, messageId: target.id,
    }));
    const replacement = host.load(conversation.id);
    replacement.sessionScopeId = "replacement-scope";
    replacement.conversations = replacement.conversations.map(item => item.id === conversation.id ? { ...item, messages: [] } : item);
    vi.mocked(bridge.load_state).mockResolvedValueOnce(replacement).mockReturnValueOnce(latest.promise);
    await act(async () => hint?.());
    await waitFor(() => expect(bridge.load_state).toHaveBeenLastCalledWith(conversation.id));
    await act(async () => newer.resolve({ conversationId: conversation.id, messages: [{ ...target, id: "old-newer", body: "Old newer page" }], hasOlder: true, hasNewer: false }));
    expect(screen.queryByText("Old newer page")).not.toBeInTheDocument();
    expect(screen.queryByText(target.body)).not.toBeInTheDocument();
    await act(async () => latest.reject(new Error("offline")));
    expect(screen.queryByText("Old newer page")).not.toBeInTheDocument();
    expect(screen.queryByText(target.body)).not.toBeInTheDocument();
  });

  it("loads the latest page after a scope change in detached metadata", async () => {
    const conversation = host.conversations[0];
    const target = conversation.messages[0];
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "target", items: [{ kind: "message", conversationId: conversation.id, messageId: target.id, title: "Aurora", snippet: target.body, timestamp: target.timestamp }],
      indexState: "ready", hasMore: { conversation: false, message: false, contact: false },
    });
    vi.spyOn(bridge, "load_message_window").mockResolvedValue({
      conversationId: conversation.id, messages: [target], hasOlder: true, hasNewer: true,
    });
    render(<App />);
    await screen.findByText(target.body);
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "target" } });
    const result = await waitFor(() => {
      const hit = document.querySelector<HTMLElement>("[data-search-hit]");
      expect(hit).not.toBeNull();
      return hit!;
    });
    fireEvent.click(result);
    await screen.findByRole("button", { name: "Load newer messages" });
    const replacement = host.load(conversation.id);
    replacement.sessionScopeId = "replacement-scope";
    replacement.conversations = replacement.conversations.map(item => item.id === conversation.id ? { ...item, messages: [] } : item);
    vi.mocked(bridge.load_state).mockResolvedValueOnce(replacement);
    conversation.messages = [{ ...target, id: "latest-scope", body: "Latest scoped page" }];
    await act(async () => hint?.());
    await screen.findByText("Latest scoped page");
  });

  it("discards a detached older page after a scope-only replacement", async () => {
    const conversation = host.conversations[0];
    const target = conversation.messages[0];
    const older = deferred<Awaited<ReturnType<typeof bridge.load_message_window>>>();
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "target", items: [{ kind: "message", conversationId: conversation.id, messageId: target.id, title: "Aurora", snippet: target.body, timestamp: target.timestamp }],
      indexState: "ready", hasMore: { conversation: false, message: false, contact: false },
    });
    vi.spyOn(bridge, "load_message_window")
      .mockResolvedValueOnce({ conversationId: conversation.id, messages: [target], hasOlder: true, hasNewer: true })
      .mockReturnValueOnce(older.promise);
    render(<App />);
    await screen.findByText(target.body);
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "target" } });
    const result = await waitFor(() => {
      const hit = document.querySelector<HTMLElement>("[data-search-hit]");
      expect(hit).not.toBeNull();
      return hit!;
    });
    fireEvent.click(result);
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    vi.mocked(bridge.load_state).mockResolvedValueOnce({ ...host.load(conversation.id), sessionScopeId: "replacement-scope" });
    await act(async () => hint?.());
    await act(async () => older.resolve({ conversationId: conversation.id, messages: [{ ...target, id: "old-detached", body: "Old detached page" }], hasOlder: false, hasNewer: true }));
    expect(screen.queryByText("Old detached page")).not.toBeInTheDocument();
  });

  it("keeps keyboard focus in history controls while loading and returns it to the list at exhaustion", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    vi.spyOn(bridge, "load_history").mockReturnValue(page.promise);
    render(<App />);

    const load = await screen.findByRole("button", { name: "Load older messages" });
    load.focus();
    fireEvent.click(load);

    const status = await waitFor(() => {
      const indicator = document.getElementById("history-load-indicator");
      expect(indicator).toHaveAttribute("role", "status");
      return indicator!;
    });
    expect(document.activeElement).toBe(document.getElementById("history-load-band"));
    expect(status.closest("[aria-busy='true']")).toBeNull();

    await act(async () => page.resolve({ conversationId: conversation.id, messages: [], hasMore: false }));
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("log", { name: "Messages" })));
  });

  it("does not steal focus after a manual history load when the reader moves to the composer", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    vi.spyOn(bridge, "load_history").mockReturnValue(page.promise);
    render(<App />);

    const load = await screen.findByRole("button", { name: "Load older messages" });
    load.focus();
    fireEvent.click(load);
    const composer = await screen.findByLabelText("Message");
    composer.focus();
    await act(async () => page.resolve({ conversationId: conversation.id, messages: [], hasMore: false }));

    await waitFor(() => expect(document.activeElement).toBe(composer));
  });

  it("adopts a draft payload without loading state again", async () => {
    render(<App />);
    await screen.findByLabelText("Message");
    await screen.findByText("Hello from Aurora");
    const loadCount = vi.mocked(bridge.load_state).mock.calls.length;

    await act(async () => draftHint?.({
      id: "draft-aurora",
      conversationId: "aurora",
      text: "Saved in another window",
      recipientIds: [],
      attachmentIds: [],
      revision: "1",
    }));

    expect(message()).toHaveValue("Saved in another window");
    expect(bridge.load_state).toHaveBeenCalledTimes(loadCount);
  });

  it("does not adopt a locked draft payload into an existing clean slot after unlock", async () => {
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "clean stored text",
      recipientIds: [],
      attachmentIds: [],
      revision: "1",
    });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("clean stored text"));
    host.encryption = { state: "locked" };
    await act(async () => hint?.());
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Search Peppy" })).toBeDisabled());

    await act(async () => draftHint?.({
      id: "draft-aurora",
      conversationId: "aurora",
      text: "stale locked payload",
      recipientIds: [],
      attachmentIds: [],
      revision: "99",
    }));
    host.encryption = { state: "unlocked" };
    await act(async () => hint?.());
    await waitFor(() => expect(message()).toHaveValue("clean stored text"));
    expect(message()).not.toHaveValue("stale locked payload");
  });

  it("disposes the draft subscription on unmount", async () => {
    const view = render(<App />);
    await screen.findByLabelText("Message");
    view.unmount();
    expect(draftDispose).toHaveBeenCalledOnce();
  });

  it("coalesces state-event refreshes into one trailing load", async () => {
    const first = deferred<DesktopSnapshot>();
    const second = deferred<DesktopSnapshot>();
    const snapshot = await fixtureBridge.load_state();

    render(<App />);
    await screen.findByLabelText("Message");
    const callsBeforeRefresh = vi.mocked(bridge.load_state).mock.calls.length;
    vi.mocked(bridge.load_state)
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    await act(async () => {
      hint?.();
    });
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(callsBeforeRefresh + 1));
    await act(async () => {
      hint?.();
      hint?.();
    });
    expect(bridge.load_state).toHaveBeenCalledTimes(callsBeforeRefresh + 1);

    await act(async () => first.resolve(snapshot));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(callsBeforeRefresh + 2));
    await act(async () => second.resolve(snapshot));
  });

  it("renders compact message metadata with truthful delivery and phone-history timing", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: false }));
    const incoming = host.conversations[0].messages[0];
    Object.assign(incoming, { timestamp: "1788435180000", attachments: [] });
    host.conversations[0].messages.push(
      {
        ...incoming,
        id: "m-delivered-time",
        sender: "self",
        body: "Delivered with evidence",
        timestamp: "1788435100000",
        status: "delivery-confirmed",
        statusAt: "1788435180000",
      },
      {
        ...incoming,
        id: "m-delivered-provider-time",
        sender: "self",
        body: "Delivered with provider time",
        timestamp: "1788435100000",
        status: "delivery-confirmed",
        statusAt: "not-a-date",
      },
      {
        ...incoming,
        id: "m-delivered-without-time",
        sender: "self",
        body: "Delivered without timing evidence",
        timestamp: "not-a-date",
        status: "delivery-confirmed",
        statusAt: undefined,
      },
      {
        ...incoming,
        id: "m-phone-history",
        sender: "self",
        body: "Phone history",
        timestamp: "1788435100000",
        status: undefined,
      },
      {
        ...incoming,
        id: "m-incoming-history",
        sender: "other",
        body: "Incoming history",
        timestamp: "1788435100000",
        status: undefined,
      },
      {
        ...incoming,
        id: "m-sent-without-status-time",
        sender: "self",
        body: "Sent without a status time",
        timestamp: "",
        status: "sent",
        statusAt: undefined,
      },
    );
    render(<App />);

    await screen.findByText("Delivered with evidence");
    const deliveredMeta = document.querySelector<HTMLElement>('[data-message-meta="m-delivered-time"]')!;
    const deliveredIcon = within(deliveredMeta).getByRole("img", { name: "Delivery confirmed" });
    expect(deliveredIcon).toHaveAttribute("title", "Delivery confirmed");
    expect(deliveredMeta).toHaveTextContent(formatDateTime("1788435180000")!);
    expect(deliveredMeta).not.toHaveTextContent("Delivery confirmed");
    expect(deliveredMeta.querySelector(".message-meta-separator")).not.toBeInTheDocument();
    expect(deliveredMeta.querySelector("time")!.compareDocumentPosition(deliveredIcon) & Node.DOCUMENT_POSITION_FOLLOWING)
      .toBe(Node.DOCUMENT_POSITION_FOLLOWING);

    const providerTimeMeta = document.querySelector<HTMLElement>('[data-message-meta="m-delivered-provider-time"]')!;
    const providerTimeIcon = within(providerTimeMeta).getByRole("img", { name: /sent time shown because delivery time is unavailable/i });
    expect(providerTimeIcon)
      .toHaveAttribute("title", "Delivery confirmed; sent time shown because delivery time is unavailable");
    expect(providerTimeMeta.querySelector("time")).toHaveTextContent(formatDateTime("1788435100000")!);
    expect(providerTimeMeta.querySelector("time")!.compareDocumentPosition(providerTimeIcon) & Node.DOCUMENT_POSITION_FOLLOWING)
      .toBe(Node.DOCUMENT_POSITION_FOLLOWING);

    const unavailableTimeMeta = document.querySelector<HTMLElement>('[data-message-meta="m-delivered-without-time"]')!;
    expect(within(unavailableTimeMeta).getByRole("img", { name: /time unavailable/i }))
      .toHaveAttribute("title", "Delivery confirmed; time unavailable");
    expect(unavailableTimeMeta.querySelector("time")).not.toBeInTheDocument();

    const phoneHistoryIcon = document.querySelector<HTMLElement>('[data-message-phone-icon="m-phone-history"]')!;
    expect(phoneHistoryIcon).toHaveAttribute("role", "img");
    expect(phoneHistoryIcon).toHaveAttribute("aria-label", "From phone history");
    expect(phoneHistoryIcon).toHaveAttribute("title", "From phone history");
    expect(document.querySelector('[data-message-phone-icon="m-incoming-history"]')).not.toBeInTheDocument();
    expect(document.querySelector('[data-message-phone-icon="m-sent-without-status-time"]')).not.toBeInTheDocument();
    expect(document.querySelector('[data-message-meta="m-sent-without-status-time"] time')).not.toBeInTheDocument();
  });

  it("renders receipt and status evidence below their bubbles without exposing routing metadata", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: false }));
    const incoming = host.conversations[0].messages[0];
    Object.assign(incoming, {
      timestamp: "1788435180000",
      subject: "Estimate",
      transport: "mms",
      participants: ["+12025550123"],
    });
    host.conversations[0].messages.push(
      {
        ...incoming,
        id: "m-sent",
        sender: "self",
        body: "Sent from status evidence",
        timestamp: "1788435100000",
        status: "sent",
        statusAt: "1788435180000",
        subject: undefined,
        transport: undefined,
        participants: undefined,
        attachments: [],
      },
      {
        ...incoming,
        id: "m-queued",
        sender: "self",
        body: "Queued locally",
        status: "queued-local",
        statusAt: "1788435180000",
        attachments: [],
      },
      {
        ...incoming,
        id: "m-failed",
        sender: "self",
        body: "Failed",
        status: "failed-confirmed",
        statusAt: "1788435180000",
        attachments: [],
      },
      {
        ...incoming,
        id: "m-unknown",
        sender: "self",
        body: "Unknown",
        status: "unknown",
        statusAt: "1788435180000",
        attachments: [],
      },
      {
        ...incoming,
        id: "m-sent-without-status-time",
        sender: "self",
        body: "Sent without a status time",
        timestamp: "",
        status: "sent",
        statusAt: undefined,
        attachments: [],
      },
      {
        ...incoming,
        id: "m-provider-history",
        sender: "self",
        body: "Provider history",
        timestamp: "1788435180000",
        status: undefined,
        statusAt: undefined,
        attachments: [],
      },
      {
        ...incoming,
        id: "m-invalid",
        sender: "other",
        body: "Invalid timestamp",
        timestamp: "not-a-date",
        status: undefined,
        attachments: [],
      },
      {
        ...incoming,
        id: "m-attachment-only",
        body: "",
        subject: undefined,
        attachments: incoming.attachments,
      },
    );
    render(<App />);

    await screen.findByText("Hello from Aurora");
    const incomingBubble = document.querySelector<HTMLElement>('[data-message-id="m-aurora"]')?.closest("article")!;
    const incomingMeta = document.querySelector<HTMLElement>('[data-message-meta="m-aurora"]')!;
    const sentMeta = document.querySelector<HTMLElement>('[data-message-meta="m-sent"]')!;
    expect(incomingMeta.parentElement).toHaveAttribute("data-message-row", "m-aurora");
    expect(incomingMeta).toHaveTextContent(formatDateTime("1788435180000")!);
    expect(incomingMeta.querySelector("time")).toHaveAttribute("dateTime", isoDateTime("1788435180000")!);
    expect(sentMeta).toHaveAttribute("data-status", "sent");
    expect(sentMeta).toHaveTextContent(formatDateTime("1788435180000")!);
    expect(sentMeta).not.toHaveTextContent(formatDateTime("1788435100000")!);
    expect(within(sentMeta).getByRole("img", { name: "Sent" })).toHaveAttribute("title", "Sent");
    expect(sentMeta.querySelector(".message-meta-separator")).not.toBeInTheDocument();
    expect(document.querySelector('[data-message-meta="m-queued"] time')).not.toBeInTheDocument();
    expect(document.querySelector('[data-message-meta="m-queued"]')).toHaveTextContent("Queued locally");
    expect(document.querySelector('[data-message-meta="m-failed"]')).toHaveTextContent("Failed");
    expect(document.querySelector('[data-message-meta="m-unknown"]')).toHaveTextContent("Unknown delivery state — not retried");
    const sentWithoutTime = document.querySelector<HTMLElement>('[data-message-meta="m-sent-without-status-time"]')!;
    expect(sentWithoutTime.querySelector("time")).not.toBeInTheDocument();
    expect(sentWithoutTime).toHaveTextContent("Sent");
    expect(document.querySelector('[data-message-meta="m-provider-history"] time')).toHaveTextContent(formatDateTime("1788435180000")!);
    expect(document.querySelector('[data-message-meta="m-provider-history"] time')).toHaveAttribute("dateTime", isoDateTime("1788435180000")!);
    expect(document.querySelector('[data-message-meta="m-invalid"]')).not.toBeInTheDocument();
    expect(within(incomingBubble).getByText((_, element) => element?.tagName === "P" && element.textContent === "Subject: Estimate")).toBeInTheDocument();
    expect(screen.queryByText(/Transport: MMS/)).not.toBeInTheDocument();
    expect(screen.queryByText(/Participants:/)).not.toBeInTheDocument();
    expect(incomingBubble.querySelector('[data-attachment-id="photo-1"]')).toBeInTheDocument();
    expect(document.querySelector('[data-message-id="m-attachment-only"] p')).not.toBeInTheDocument();
  });

  it("uses the provider timestamp for an outgoing network sent message", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: false }));
    host.conversations[0].messages.push({
      ...host.conversations[0].messages[0],
      id: "network-sent-provider-time",
      sender: "self",
      body: "Network sent provider time",
      network: "whatsapp",
      timestamp: "1788435100000",
      status: "sent",
      statusAt: undefined,
      attachments: [],
    });
    render(<App />);
    await screen.findByText("Network sent provider time");
    const meta = document.querySelector<HTMLElement>('[data-message-meta="network-sent-provider-time"]')!;
    expect(meta.querySelector("time")).toHaveTextContent(formatDateTime("1788435100000")!);
    expect(meta.querySelector('[aria-label="Sent"]')).toHaveAttribute("title", "Sent");
    expect(meta).not.toHaveTextContent("Sent");
  });

  it("uses icon-only progress receipts when their status time is valid", async () => {
    const incoming = host.conversations[0].messages[0];
    const cases = [
      ["gateway-persisted", "Received by phone"],
      ["preparing", "Preparing"],
      ["submitted", "Submitted"],
    ] as const;
    host.conversations[0].messages.push(...cases.map(([status], index) => ({
      ...incoming,
      id: `m-${status}`,
      sender: "self" as const,
      body: status,
      status,
      statusAt: String(1788435180000 + index),
      attachments: [],
    })));
    render(<App />);

    for (const [status, label] of cases) {
      const meta = await waitFor(() => {
        const element = document.querySelector<HTMLElement>(`[data-message-meta="m-${status}"]`);
        if (!element) throw new Error(`Missing ${status} receipt metadata`);
        return element;
      });
      expect(within(meta).getByRole("img", { name: label })).toHaveAttribute("title", label);
      expect(meta).not.toHaveTextContent(label);
      expect(meta.querySelector(".message-meta-separator")).not.toBeInTheDocument();
    }
  });

  it("suppresses earlier burst times by default and immediately restores them when disabled", async () => {
    const first = host.conversations[0].messages[0];
    Object.assign(first, { sender: "self", status: undefined, timestamp: "1788435100000", attachments: [] });
    host.conversations[0].messages.push({
      ...first,
      id: "m-phone-history",
      sender: "self",
      body: "Phone history",
      timestamp: "1788435110000",
      status: undefined,
    }, {
      ...first,
      id: "m-delivery-fallback",
      sender: "self",
      body: "Delivery fallback",
      timestamp: "1788435120000",
      status: "delivery-confirmed",
      statusAt: "not-a-date",
    }, {
      ...first,
      id: "m-sent-progress",
      sender: "self",
      body: "Sent progress",
      timestamp: "1788435130000",
      status: "sent",
      statusAt: "1788435130000",
    }, {
      ...first,
      id: "m-burst-keeper",
      body: "Later message",
      timestamp: "1788435180000",
    });

    const view = render(<App />);
    await screen.findByText("Later message");

    const hiddenBubble = document.querySelector<HTMLElement>('[data-message-id="m-aurora"]')!;
    expect(document.querySelector('[data-message-meta="m-aurora"]')).not.toBeInTheDocument();
    expect(hiddenBubble).toHaveAttribute("title", `${formatDateTime("1788435100000")}, From phone history`);
    expect(document.querySelector('[data-message-meta="m-burst-keeper"] time')).toHaveTextContent(formatDateTime("1788435180000")!);
    const phoneHistory = document.querySelector<HTMLElement>('[data-message-meta="m-phone-history"]')!;
    expect(within(phoneHistory).getByRole("img", { name: "From phone history" })).toBeInTheDocument();
    expect(phoneHistory.querySelector("time")).not.toBeInTheDocument();
    const deliveryFallback = document.querySelector<HTMLElement>('[data-message-meta="m-delivery-fallback"]')!;
    expect(within(deliveryFallback).getByRole("img", { name: "Delivery confirmed; delivery time unavailable" })).toHaveAttribute("title", "Delivery confirmed; delivery time unavailable");
    expect(deliveryFallback.querySelector("time")).not.toBeInTheDocument();
    const sentProgress = document.querySelector<HTMLElement>('[data-message-meta="m-sent-progress"]')!;
    expect(within(sentProgress).getByRole("img", { name: "Sent" })).toBeInTheDocument();
    expect(sentProgress.querySelector("time")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const compactTimestamps = await screen.findByRole("switch", { name: "Group nearby messages" });
    expect(compactTimestamps).toBeChecked();
    fireEvent.click(compactTimestamps);
    fireEvent.click(screen.getByRole("button", { name: "Conversations" }));

    expect(document.querySelector('[data-message-meta="m-aurora"] time')).toHaveTextContent(formatDateTime("1788435100000")!);
    expect(within(document.querySelector<HTMLElement>('[data-message-meta="m-aurora"]')!).getByRole("img", { name: "From phone history" })).toBeInTheDocument();
    expect(within(document.querySelector<HTMLElement>('[data-message-meta="m-phone-history"]')!).getByRole("img", { name: "From phone history" })).toBeInTheDocument();
    expect(document.querySelector<HTMLElement>('[data-message-id="m-aurora"]')).not.toHaveAttribute("title");
    expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({ compactTimestamps: false });

    view.unmount();
    render(<App />);
    await screen.findByText("Later message");
    expect(document.querySelector('[data-message-meta="m-aurora"] time')).toHaveTextContent(formatDateTime("1788435100000")!);
  });

  it.each([
    { name: "outgoing deliveries with status times", sender: "self" as const, transport: "sms" as const, status: "delivery-confirmed" as const, label: "Delivery confirmed", emptyTimestamp: true },
    { name: "incoming RCS sent messages", sender: "other" as const, transport: "rcs" as const, status: "sent" as const, label: "Sent", emptyTimestamp: false },
    { name: "phone history", sender: "self" as const, transport: "sms" as const, status: undefined, label: "From phone history", emptyTimestamp: false },
  ])("consolidates time and status for $name", async ({ sender, transport, status, label, emptyTimestamp }) => {
    const template = host.conversations[0].messages[0];
    const times = ["1788435100000", "1788435110000", "1788435120000"];
    host.conversations[0].messages = times.map((time, index) => ({
      ...template, id: `burst-${index}`, body: `Burst ${index}`, sender, transport, status,
      timestamp: emptyTimestamp ? "" : time, statusAt: emptyTimestamp ? time : undefined, attachments: [],
    }));
    render(<App />);
    await screen.findByText("Burst 2");
    for (const index of [0, 1]) {
      expect(document.querySelector(`[data-message-meta="burst-${index}"]`)).not.toBeInTheDocument();
      expect(document.querySelector(`[data-message-id="burst-${index}"]`)).toHaveAttribute("title", `${formatDateTime(times[index])}, ${label}`);
    }
    const last = document.querySelector<HTMLElement>('[data-message-meta="burst-2"]')!;
    expect(last.querySelector("time")).toHaveTextContent(formatDateTime(times[2])!);
    expect(within(last).getByRole("img", { name: label })).toBeInTheDocument();
  });

  it("keeps separate incoming and outgoing burst keepers", async () => {
    const template = host.conversations[0].messages[0];
    host.conversations[0].messages = ["other", "other", "self", "self"].map((sender, index) => ({
      ...template, id: `switch-${index}`, body: `Switch ${index}`, sender: sender as "other" | "self",
      transport: "rcs", status: "sent", timestamp: String(1788435100000 + index * 60000), statusAt: String(1788435100000 + index * 60000), attachments: [],
    }));
    render(<App />);
    await screen.findByText("Switch 3");
    for (const index of [0, 2]) expect(document.querySelector(`[data-message-meta="switch-${index}"]`)).not.toBeInTheDocument();
    for (const index of [1, 3]) {
      const meta = document.querySelector<HTMLElement>(`[data-message-meta="switch-${index}"]`)!;
      expect(meta.querySelector("time")).toBeInTheDocument();
      expect(within(meta).getByRole("img", { name: "Sent" })).toBeInTheDocument();
    }
  });

  it("retains differing statuses until live delivery progression makes them match", async () => {
    const template = host.conversations[0].messages[0];
    const first = { ...template, id: "mixed-first", body: "Mixed first", sender: "self" as const, status: "delivery-confirmed" as const, timestamp: "1788435100000", statusAt: "1788435100000", attachments: [] };
    const last = { ...first, id: "mixed-last", body: "Mixed last", status: "sent" as const, timestamp: "1788435110000", statusAt: "1788435110000" };
    host.conversations[0].messages = [first, last];
    render(<App />);
    await screen.findByText("Mixed last");
    expect(document.querySelector('[data-message-id="mixed-first"]')).toHaveAttribute("title", formatDateTime(first.statusAt)!);
    expect(within(document.querySelector<HTMLElement>('[data-message-meta="mixed-first"]')!).getByRole("img", { name: "Delivery confirmed" })).toBeInTheDocument();
    expect(within(document.querySelector<HTMLElement>('[data-message-meta="mixed-last"]')!).getByRole("img", { name: "Sent" })).toBeInTheDocument();
    Object.assign(last, { status: "delivery-confirmed" });
    await act(async () => hint?.());
    await waitFor(() => expect(document.querySelector('[data-message-meta="mixed-first"]')).not.toBeInTheDocument());
  });

  it("retains delivery confirmation before a failed message", async () => {
    const template = host.conversations[0].messages[0];
    host.conversations[0].messages = [
      { ...template, id: "delivered-before-failure", body: "Delivered before failure", sender: "self", status: "delivery-confirmed", timestamp: "1788435100000", statusAt: "1788435100000", attachments: [] },
      { ...template, id: "failure-after-delivery", body: "Failure after delivery", sender: "self", status: "failed-confirmed", timestamp: "1788435110000", statusAt: "1788435110000", attachments: [] },
    ];
    render(<App />);
    await screen.findByText("Failure after delivery");
    expect(within(document.querySelector<HTMLElement>('[data-message-meta="delivered-before-failure"]')!).getByRole("img", { name: "Delivery confirmed" })).toBeInTheDocument();
    expect(document.querySelector('[data-message-meta="failure-after-delivery"]')).toHaveTextContent("Failed");
  });

  it("keeps resend history interactive and preserves the preceding delivery status", async () => {
    const template = host.conversations[0].messages[0];
    const delivered = { ...template, sender: "self" as const, status: "delivery-confirmed" as const, statusAt: "1788435100000", timestamp: "1788435100000", attachments: [] };
    host.conversations[0].messages = [
      { ...delivered, id: "before-resend", body: "Before resend" },
      { ...delivered, id: "failed-attempt", body: "Failed attempt", status: "failed-confirmed", timestamp: "1788435110000", sentAgain: { messageId: "resend-history" } },
      { ...delivered, id: "resend-history", body: "Resend history", timestamp: "1788435120000" },
    ];
    render(<App />);
    await screen.findByText("Resend history");
    expect(within(document.querySelector<HTMLElement>('[data-message-meta="before-resend"]')!).getByRole("img", { name: "Delivery confirmed" })).toBeInTheDocument();
    const history = document.querySelector<HTMLButtonElement>("#message-send-history-resend-history")!;
    expect(history).toBeVisible();
    fireEvent.click(history);
    expect(await screen.findByRole("dialog")).toBeVisible();
  });

  it("keeps the preceding delivery status before a standalone sent-again message", async () => {
    const template = host.conversations[0].messages[0];
    const delivered = { ...template, sender: "self" as const, status: "delivery-confirmed" as const, statusAt: "1788435100000", timestamp: "1788435100000", attachments: [] };
    host.conversations[0].messages = [
      { ...delivered, id: "before-standalone", body: "Before standalone" },
      { ...delivered, id: "standalone-resend", body: "Standalone resend", timestamp: "1788435110000", sentAgain: { messageId: "unloaded-copy" } },
    ];
    render(<App />);
    await screen.findByText("Standalone resend");
    expect(within(document.querySelector<HTMLElement>('[data-message-meta="before-standalone"]')!).getByRole("img", { name: "Delivery confirmed" })).toBeInTheDocument();
    expect(document.querySelector("#message-send-again-show-standalone-resend")).toBeInTheDocument();
  });

  it("keeps delivery statuses on both sides of a group hint", async () => {
    const template = host.conversations[0].messages[0];
    const delivered = { ...template, sender: "self" as const, status: "delivery-confirmed" as const, statusAt: "1788435100000", timestamp: "1788435100000", attachments: [] };
    host.conversations[0].messages = [
      { ...delivered, id: "before-group-hint", body: "Before group hint" },
      { ...delivered, id: "group-hint", body: "Group hint", timestamp: "1788435110000", groupHint: "members_changed" },
      { ...delivered, id: "after-group-hint", body: "After group hint", timestamp: "1788435120000" },
    ];
    render(<App />);
    await screen.findByText("After group hint");
    for (const id of ["before-group-hint", "after-group-hint"]) {
      expect(within(document.querySelector<HTMLElement>(`[data-message-meta="${id}"]`)!).getByRole("img", { name: "Delivery confirmed" })).toBeInTheDocument();
    }
  });

  it("aligns group sender runs and status keepers and breaks them at group notices", async () => {
    const template = host.conversations[0].messages[0];
    host.conversations[0] = {
      ...host.conversations[0],
      participants: ["+18015551234", "+18015551235"],
      group: { members: ["+18015551234", "+18015551235"], state: "unlinked", memberRevision: "3", canCreate: false, createNeedsConfirmation: false, canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false, notices: [{ kind: "added", member: "+18015551235", atMs: "1788435125000" }] },
      messages: [
        { ...template, id: "group-first", body: "Group first", sender: "other", senderAddress: "+18015551234", transport: "rcs", status: "sent", timestamp: "1788435100000", attachments: [] },
        { ...template, id: "group-last", body: "Group last", sender: "other", senderAddress: "+18015551234", transport: "rcs", status: "sent", timestamp: "1788435110000", attachments: [] },
        { ...template, id: "group-other", body: "Group other", sender: "other", senderAddress: "+18015551235", transport: "rcs", status: "sent", timestamp: "1788435120000", attachments: [] },
        { ...template, id: "group-after", body: "Group after", sender: "other", senderAddress: "+18015551235", transport: "rcs", status: "sent", timestamp: "1788435130000", attachments: [] },
      ],
    };
    render(<App />);
    await screen.findByText("Group after");
    expect(document.querySelector('[data-message-meta="group-first"]')).not.toBeInTheDocument();
    for (const id of ["group-last", "group-other", "group-after"]) {
      const row = document.querySelector<HTMLElement>(`[data-message-row="${id}"]`)!;
      expect(row).toHaveAttribute("data-sender-run-end");
      expect(row.querySelector("[data-sender-avatar]")).toBeInTheDocument();
      const meta = document.querySelector<HTMLElement>(`[data-message-meta="${id}"]`)!;
      expect(meta.querySelector("time")).toBeInTheDocument();
      expect(within(meta).getByRole("img", { name: "Sent" })).toBeInTheDocument();
    }
    expect(document.querySelector('[data-message-row="group-after"]')).toHaveAttribute("data-sender-run-start");
  });

  it("retains an eligible keeper behind a trailing queued message", async () => {
    const eligible = host.conversations[0].messages[0];
    Object.assign(eligible, { sender: "self", status: "sent", statusAt: "1788435100000", timestamp: "1788435100000", attachments: [] });
    host.conversations[0].messages.push({
      ...eligible,
      id: "m-queued-trailing",
      sender: "self",
      body: "Queued trailing",
      timestamp: "1788435110000",
      status: "queued-local",
    });

    render(<App />);

    await screen.findByText("Queued trailing");
    expect(document.querySelector('[data-message-meta="m-aurora"] time')).toHaveTextContent(formatDateTime("1788435100000")!);
    expect(document.querySelector('[data-message-meta="m-queued-trailing"] time')).not.toBeInTheDocument();
  });

  it("uses timestamps for bursts while live status and arrival changes replace the keeper", async () => {
    const eligible = host.conversations[0].messages[0];
    Object.assign(eligible, { sender: "self", status: "sent", statusAt: "1788435100000", timestamp: "1788435100000", attachments: [] });
    const transitioning = {
      ...eligible,
      id: "m-transitioning",
      sender: "self" as const,
      body: "Transitioning",
      timestamp: "1788435110000",
      status: "queued-local" as const,
    };
    host.conversations[0].messages.push(transitioning);

    render(<App />);
    await screen.findByText("Transitioning");
    expect(document.querySelector('[data-message-meta="m-aurora"] time')).toHaveTextContent(formatDateTime("1788435100000")!);

    Object.assign(transitioning, { status: "sent" as const, statusAt: "1788445100000" });
    await act(async () => hint?.());
    await waitFor(() => {
      expect(document.querySelector('[data-message-meta="m-aurora"] time')).not.toBeInTheDocument();
      expect(document.querySelector('[data-message-meta="m-transitioning"] time')).toHaveTextContent(formatDateTime("1788445100000")!);
    });

    host.conversations[0].messages.push({
      ...eligible,
      id: "m-new-arrival",
      body: "New arrival",
      timestamp: "1788435120000",
      statusAt: "1788435120000",
    });
    await act(async () => hint?.());
    await waitFor(() => {
      expect(document.querySelector('[data-message-meta="m-transitioning"] time')).not.toBeInTheDocument();
      expect(document.querySelector('[data-message-meta="m-new-arrival"] time')).toHaveTextContent(formatDateTime("1788435120000")!);
    });

    host.conversations[0].messages.push({
      ...eligible,
      id: "m-failed-hidden",
      sender: "self",
      body: "Failed",
      timestamp: "1788435130000",
      status: "failed-confirmed",
      statusAt: "1788435130000",
    }, {
      ...eligible,
      id: "m-final-keeper",
      body: "Final keeper",
      timestamp: "1788435140000",
      statusAt: "1788435140000",
    });
    await act(async () => hint?.());
    await waitFor(() => {
      const failed = document.querySelector<HTMLElement>('[data-message-meta="m-failed-hidden"]')!;
      expect(failed).toHaveTextContent("Failed");
      expect(failed.querySelector("time")).not.toBeInTheDocument();
      expect(failed.querySelector(".message-meta-separator")).not.toBeInTheDocument();
      expect(document.querySelector('[data-message-meta="m-final-keeper"] time')).toHaveTextContent(formatDateTime("1788435140000")!);
    });
  });

  it("retains only valid loaded image previews across an anchored state refresh", async () => {
    const conversation = host.conversations[0];
    conversation.messages[0].attachments = [
      { ...conversation.messages[0].attachments[0], id: "kept-preview", name: "kept.png", previewUrl: "blob:kept" },
      { ...conversation.messages[0].attachments[0], id: "not-ready-preview", name: "not-ready.png", previewUrl: "blob:not-ready" },
      { ...conversation.messages[0].attachments[0], id: "removed-preview", name: "removed.png", previewUrl: "blob:removed" },
    ];
    render(<App />);
    expect(await screen.findByRole("img", { name: "kept.png" })).toHaveAttribute("src", "blob:kept");

    const refreshed = structuredClone(host.load(conversation.id));
    refreshed.conversations[0].messages[0].attachments = [
      { ...conversation.messages[0].attachments[0], previewUrl: undefined },
      { ...conversation.messages[0].attachments[1], state: "failed", previewUrl: undefined },
    ];
    vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);
    await act(async () => hint?.());

    expect(bridge.load_state).toHaveBeenLastCalledWith(conversation.id, conversation.messages[0].id);
    expect(screen.getByRole("img", { name: "kept.png" })).toHaveAttribute("src", "blob:kept");
    expect(screen.queryByRole("img", { name: "not-ready.png" })).not.toBeInTheDocument();
    expect(document.querySelector('[data-attachment-id="removed-preview"]')).not.toBeInTheDocument();
  });

  it("requests subscription refreshes from the first loaded message anchor", async () => {
    const conversation = host.conversations[0];
    conversation.messages.unshift({
      ...conversation.messages[0],
      id: "m-first-loaded",
      body: "First loaded message",
      attachments: [],
    });
    render(<App />);
    await screen.findByText("First loaded message");

    await act(async () => hint?.());

    expect(bridge.load_state).toHaveBeenLastCalledWith(conversation.id, "m-first-loaded");
  });

  it("preserves the visible message position when a subscription refresh prepends history", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100 });
    try {
      const conversation = host.conversations[0];
      render(<App />);
      await screen.findByText("Hello from Aurora");
      const messageRow = document.querySelector<HTMLElement>('[data-message-id="m-aurora"]')!;
      const list = document.getElementById("message-list") as HTMLDivElement;
      vi.spyOn(list, "getBoundingClientRect").mockReturnValue({ top: 0, bottom: 100 } as DOMRect);
      vi.spyOn(messageRow, "getBoundingClientRect").mockImplementation(() => ({
        top: document.querySelector('[data-message-id="m-prepended"]') ? 70 : 20,
        bottom: document.querySelector('[data-message-id="m-prepended"]') ? 90 : 40,
      } as DOMRect));
      list.scrollTop = 200;
      fireEvent.scroll(list);

      const refreshed = host.load(conversation.id);
      refreshed.conversations[0].messages = [
        { ...conversation.messages[0], id: "m-prepended", body: "Prepended history", attachments: [] },
        ...refreshed.conversations[0].messages,
      ];
      vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);

      await act(async () => hint?.());

      expect(list.scrollTop).toBe(250);
    } finally {
      restoreGeometry();
    }
  });

  it("preserves the visible message position when a refresh inserts above it with a stable first row", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100 });
    try {
      const conversation = host.conversations[0];
      conversation.messages = [
        { ...conversation.messages[0], id: "m-first", body: "First message", attachments: [] },
        { ...conversation.messages[0], id: "m-visible", body: "Visible message", attachments: [] },
        { ...conversation.messages[0], id: "m-last", body: "Last message", attachments: [] },
      ];
      render(<App />);
      await screen.findByText("Visible message");
      const visibleRow = document.querySelector<HTMLElement>('[data-message-id="m-visible"]')!;
      const list = document.getElementById("message-list") as HTMLDivElement;
      vi.spyOn(list, "getBoundingClientRect").mockReturnValue({ top: 0, bottom: 100 } as DOMRect);
      vi.spyOn(visibleRow, "getBoundingClientRect").mockImplementation(() => ({
        top: document.querySelector('[data-message-id="m-middle"]') ? 60 : 20,
        bottom: document.querySelector('[data-message-id="m-middle"]') ? 80 : 40,
      } as DOMRect));
      vi.spyOn(document.querySelector<HTMLElement>('[data-message-id="m-first"]')!, "getBoundingClientRect")
        .mockReturnValue({ top: -20, bottom: 0 } as DOMRect);
      list.scrollTop = 200;
      fireEvent.scroll(list);

      const refreshed = host.load(conversation.id);
      refreshed.conversations[0].messages = [
        conversation.messages[0],
        { ...conversation.messages[0], id: "m-middle", body: "Middle message", attachments: [] },
        ...conversation.messages.slice(1),
      ];
      vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);

      await act(async () => hint?.());

      expect(list.scrollTop).toBe(240);
    } finally {
      restoreGeometry();
    }
  });

  it("keeps the reader pinned to the bottom when a subscription refresh prepends history", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    try {
      const conversation = host.conversations[0];
      render(<App />);
      await screen.findByText("Hello from Aurora");
      const list = document.getElementById("message-list") as HTMLDivElement;
      const refreshed = host.load(conversation.id);
      refreshed.conversations[0].messages = [
        { ...conversation.messages[0], id: "m-prepended", body: "Prepended history", attachments: [] },
        ...refreshed.conversations[0].messages,
      ];
      vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);

      await act(async () => hint?.());

      expect(list.scrollTop).toBe(list.scrollHeight);
    } finally {
      restoreGeometry();
    }
  });

  it("retains a prepended prefix and exhaustion when its deferred refresh resolves later", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const refresh = deferred<DesktopSnapshot>();
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    vi.mocked(bridge.load_state).mockImplementationOnce(async (id) => host.load(id)).mockReturnValueOnce(refresh.promise);
    vi.spyOn(bridge, "load_history").mockReturnValueOnce(page.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");

    await act(async () => hint?.());
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    await act(async () => page.resolve({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-older-prefix", body: "Older prefix", attachments: [] }],
      hasMore: false,
    }));
    expect(await screen.findByText("Older prefix")).toBeInTheDocument();
    expect(document.getElementById("history-beginning-marker")).toBeInTheDocument();

    const refreshed = host.load(conversation.id);
    refreshed.conversations[0].hasOlderMessages = true;
    refreshed.conversations[0].messages.push({
      ...conversation.messages[0],
      id: "m-arrived-during-refresh",
      body: "Arrived during refresh",
      attachments: [],
    });
    await act(async () => refresh.resolve(refreshed));

    expect(screen.getByText("Older prefix")).toBeInTheDocument();
    expect(screen.getByText("Arrived during refresh")).toBeInTheDocument();
    expect(document.getElementById("history-beginning-marker")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Load older messages" })).not.toBeInTheDocument();
  });

  it("restores history loading when a refresh reports older messages", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-older-prefix", body: "Older prefix", attachments: [] }],
      hasMore: false,
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    expect(await screen.findByText("Older prefix")).toBeInTheDocument();
    expect(document.getElementById("history-beginning-marker")).toBeInTheDocument();

    const refreshed = host.load(conversation.id);
    refreshed.conversations[0].hasOlderMessages = true;
    vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);
    await act(async () => hint?.());

    expect(document.getElementById("history-beginning-marker")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Load older messages" })).toBeInTheDocument();
    expect(document.querySelector('#history-load-band[data-history-state="idle"]')).toBeInTheDocument();
  });

  it("uses replacement history exhaustion when the host omits the requested anchor", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const refreshed = host.load(conversation.id);
    refreshed.conversations[0].messages = [{ ...conversation.messages[0], id: "newest", body: "Replacement page" }];
    refreshed.conversations[0].hasOlderMessages = false;
    vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);
    await act(async () => hint?.());
    expect(await screen.findByText("Replacement page")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Load older messages" })).not.toBeInTheDocument();
    expect(document.getElementById("history-beginning-marker")).toBeInTheDocument();
  });

  it("keeps the beginning marker when a subscription refresh confirms history is exhausted", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-older-prefix", body: "Older prefix", attachments: [] }],
      hasMore: false,
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    expect(await screen.findByText("Older prefix")).toBeInTheDocument();

    const refreshed = host.load(conversation.id);
    refreshed.conversations[0].hasOlderMessages = false;
    vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);
    await act(async () => hint?.());

    expect(document.getElementById("history-beginning-marker")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Load older messages" })).not.toBeInTheDocument();
  });

  it("does not apply a subscription anchor while an older page is loading", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100 });
    try {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    vi.spyOn(bridge, "load_history").mockReturnValueOnce(page.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const messageRow = document.querySelector<HTMLElement>('[data-message-id="m-aurora"]')!;
    const rowBounds = vi.spyOn(messageRow, "getBoundingClientRect");
    const list = document.getElementById("message-list") as HTMLDivElement;
    list.scrollTop = 200;
    fireEvent.scroll(list);
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    rowBounds.mockClear();

    const refreshed = host.load(conversation.id);
    refreshed.conversations[0].messages = [
      { ...conversation.messages[0], id: "m-prepended", body: "Prepended history", attachments: [] },
      ...refreshed.conversations[0].messages,
    ];
    vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);
    await act(async () => hint?.());

    expect(rowBounds).not.toHaveBeenCalled();
    await act(async () => page.resolve({ conversationId: conversation.id, messages: [], hasMore: true }));
    } finally {
      restoreGeometry();
    }
  });

  it("renders every arrival in an anchored refresh larger than fifty messages", async () => {
    const conversation = host.conversations[0];
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const refreshed = host.load(conversation.id);
    refreshed.conversations[0].messages = Array.from({ length: 61 }, (_, index) => ({
      ...conversation.messages[0],
      id: index === 0 ? conversation.messages[0].id : `m-arrival-${index}`,
      body: index === 0 ? conversation.messages[0].body : `Arrival ${index}`,
      attachments: [],
    }));
    vi.mocked(bridge.load_state).mockResolvedValueOnce(refreshed);

    await act(async () => hint?.());

    expect(await screen.findByText("Arrival 60")).toBeInTheDocument();
    expect(document.querySelectorAll("[data-message-id]")).toHaveLength(61);
    expect(screen.getByText("Arrival 1")).toBeInTheDocument();
  });

  it("clears previews and discards an older page that resolves after lock", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    conversation.messages[0].attachments[0].previewUrl = "blob:sensitive";
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    vi.spyOn(bridge, "load_history").mockReturnValueOnce(page.promise);
    render(<App />);
    expect(await screen.findByRole("img", { name: "photo.png" })).toHaveAttribute("src", "blob:sensitive");
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));

    const locked = host.load(conversation.id);
    locked.connection = { state: "offline", origin: "https://example.test", errorCode: "app-locked" };
    locked.conversations = [];
    locked.activeConversationId = undefined;
    vi.mocked(bridge.load_state).mockResolvedValueOnce(locked);
    await act(async () => hint?.());
    expect(await screen.findByRole("heading", { name: "Peppy is locked" })).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: "photo.png" })).not.toBeInTheDocument();

    await act(async () => page.resolve({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-stale-after-lock", body: "Stale after lock", attachments: [] }],
      hasMore: false,
    }));
    expect(screen.queryByText("Stale after lock")).not.toBeInTheDocument();
  });

  it("shows a visible error when a history page belongs to another conversation", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: "river",
      messages: [{ ...conversation.messages[0], id: "m-wrong-conversation", body: "Wrong conversation", attachments: [] }],
      hasMore: false,
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));

    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry loading older messages" })).toBeInTheDocument();
    expect(screen.getByText("Hello from Aurora")).toBeInTheDocument();
    expect(screen.queryByText("Wrong conversation")).not.toBeInTheDocument();
  });

  it("keeps historical prepends out of the live region until the next frame", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", vi.fn((callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    }));
    vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-quiet-history", body: "Quiet history", attachments: [] }],
      hasMore: false,
    });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    frames.length = 0;
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));

    expect(await screen.findByText("Quiet history")).toBeInTheDocument();
    const content = document.getElementById("message-list-content")!;
    expect(content).toHaveAttribute("aria-live", "off");
    await act(async () => frames.splice(0).forEach((callback) => callback(performance.now())));
    expect(content).not.toHaveAttribute("aria-live");
  });

  it("loads the initial snapshot and an older page under StrictMode", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-strict-before", body: "Strict history" }],
      hasMore: false,
    });
    render(<StrictMode><App /></StrictMode>);
    expect(await screen.findByText("Hello from Aurora")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    expect(await screen.findByText("Strict history")).toBeInTheDocument();
  });

  it("loads an older page once from the manual fallback and retains chronological rows", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-before", body: "Older message" }],
      hasMore: false,
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    expect(await screen.findByText("Older message")).toBeInTheDocument();
    expect(bridge.load_history).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Load older messages" })).not.toBeInTheDocument();
  });

  it("keeps rendered history when an older-page retry fails", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    vi.spyOn(bridge, "load_history").mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce({
      conversationId: conversation.id,
      messages: [{ ...conversation.messages[0], id: "m-before", body: "Recovered history" }],
      hasMore: false,
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    expect(await screen.findByRole("button", { name: "Retry loading older messages" })).toBeInTheDocument();
    expect(screen.getByText("Hello from Aurora")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Retry loading older messages" }));
    expect(await screen.findByText("Recovered history")).toBeInTheDocument();
  });

  it("discards an older-page response after switching conversations", async () => {
    const conversation = host.conversations[0];
    conversation.hasOlderMessages = true;
    const page = deferred<{ conversationId: string; messages: ConversationView["messages"]; hasMore: boolean }>();
    vi.spyOn(bridge, "load_history").mockReturnValueOnce(page.promise);
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    page.resolve({ conversationId: conversation.id, messages: [{ ...conversation.messages[0], id: "m-stale", body: "Stale history" }], hasMore: false });
    await screen.findByText("Hello from River");
    expect(screen.queryByText("Stale history")).not.toBeInTheDocument();
  });
});

describe("conversation pinning", () => {
  const rowOrder = () => [...document.querySelectorAll("[data-conversation-row]")].map((row) => row.getAttribute("data-conversation-row"));

  it("does not pause controls when the snapshot omits writesPaused", async () => {
    vi.mocked(bridge.load_state).mockImplementation(async id => {
      const { writesPaused: _writesPaused, ...state } = host.load(id);
      return state;
    });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(await rowMenuItem("aurora", "Pin")).not.toHaveAttribute("aria-disabled");
    expect(document.querySelector("[data-send-block='update']")).not.toBeInTheDocument();
  });

  it("refreshes and warns if pinning races an update", async () => {
    vi.spyOn(bridge, "set_conversation_pinned").mockRejectedValueOnce({ code: "update-in-progress" });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const before = vi.mocked(bridge.load_state).mock.calls.length;
    fireEvent.click(await rowMenuItem("aurora", "Pin"));
    expect(await screen.findByText(/Peppy is updating your messages. Try again/)).toBeInTheDocument();
    await waitFor(() => expect(vi.mocked(bridge.load_state).mock.calls.length).toBeGreaterThan(before));
    expect(document.querySelector("[data-app-notice-severity='warning']")).toBeInTheDocument();
  });

  it("disables sending and pinning while keeping the draft editable during updates", async () => {
    vi.mocked(bridge.load_state).mockImplementation(async id => ({ ...host.load(id), writesPaused: true }));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(message()).not.toHaveAttribute("readonly");
    await waitFor(() => expect(document.querySelector("[data-send-block='update']")).toBeInTheDocument());
    expect(await rowMenuItem("aurora", "Pin")).toHaveAttribute("aria-disabled", "true");
    expect(document.getElementById("conversation-row-menu-note")).toHaveTextContent("Paused while Peppy updates your messages.");
  });

  it.each([
    { view: "Settings", region: "Settings" },
    { view: "Contacts", region: "Contacts browser" },
  ])("keeps the update-pause description in the DOM on $view while paused", async ({ view, region }) => {
    vi.mocked(bridge.load_state).mockImplementation(async id => ({ ...host.load(id), writesPaused: true }));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: view }));
    await screen.findByRole("region", { name: region });
    expect(document.getElementById("update-paused-description")).toHaveTextContent("Paused while Peppy updates your messages.");
  });

  it("keeps focus in an open row menu when an update pauses its actions", async () => {
    let paused = false;
    vi.mocked(bridge.load_state).mockImplementation(async id => ({ ...host.load(id), writesPaused: paused }));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(await rowMenuItem("aurora", "Pin")).toHaveFocus();
    paused = true;
    act(() => broadcastHint());
    await waitFor(() => expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveAttribute("aria-disabled", "true"));
    expect(screen.getByRole("menuitem", { name: "Pin" })).toHaveFocus();
  });

  it("renders remotely pinned conversations first without changing the recency-selected conversation", async () => {
    host.conversations[1] = { ...host.conversations[1], pinned: true } as ConversationView;

    render(<App />);

    await screen.findByText("Hello from Aurora");
    expect([...document.querySelectorAll("[data-conversation-row]")].map((row) => row.getAttribute("data-conversation-row"))).toEqual(["river", "aurora"]);
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("Aurora");
  });

  it("unpins a remotely pinned conversation from its menu without changing the selection", async () => {
    host.conversations[1] = { ...host.conversations[1], pinned: true } as ConversationView;
    const setPinned = vi.spyOn(bridge, "set_conversation_pinned").mockResolvedValue();
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const riverRow = document.querySelector<HTMLElement>("[data-conversation-row='river']")!;
    expect(within(riverRow).getByRole("img", { name: "Pinned" })).toBeInTheDocument();
    expect(within(riverRow).queryByRole("button", { name: /^(Pin|Unpin) conversation$/ })).not.toBeInTheDocument();
    fireEvent.click(await rowMenuItem("river", "Unpin"));
    await waitFor(() => expect(setPinned).toHaveBeenCalledWith("river", false));
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("Aurora");
  });

  it("prevents a second pin request while the first is saving", async () => {
    const pending = deferred<void>();
    const setPinned = vi.spyOn(bridge, "set_conversation_pinned").mockReturnValue(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(await rowMenuItem("aurora", "Pin"));
    const again = await rowMenuItem("aurora", "Pin");
    expect(again).toHaveAttribute("aria-disabled", "true");
    expect(document.getElementById("conversation-row-menu-note")).toHaveTextContent("Waiting for the last change to save.");
    fireEvent.click(again);
    expect(setPinned).toHaveBeenCalledExactlyOnceWith("aurora", true);
    await act(async () => pending.resolve());
  });

  it("keeps focus on the pinned row's ⋯ after the list re-sorts", async () => {
    const pending = deferred<void>();
    vi.spyOn(bridge, "set_conversation_pinned").mockReturnValue(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const more = rowMoreButton("aurora")!;
    more.focus();
    fireEvent.click(more);
    fireEvent.click(screen.getByRole("menuitem", { name: "Pin" }));
    expect(more).toHaveFocus();
    onTestFinished(() => document.body.removeAttribute("tabindex"));
    document.body.tabIndex = -1;
    document.body.focus();
    host.conversations[0] = { ...host.conversations[0], pinned: true } as ConversationView;
    await act(async () => pending.resolve());
    await waitFor(() => expect(rowMoreButton("aurora")).toHaveFocus());
    expect(within(document.querySelector<HTMLElement>("[data-conversation-row='aurora']")!).getByRole("img", { name: "Pinned" })).toBeInTheDocument();
  });

  it("restores focus to the ⋯ after an unpin moves the row down", async () => {
    host.conversations[1] = { ...host.conversations[1], pinned: true } as ConversationView;
    const pending = deferred<void>();
    const setPinned = vi.spyOn(bridge, "set_conversation_pinned").mockReturnValue(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const more = rowMoreButton("river")!;
    more.focus();
    fireEvent.click(more);
    fireEvent.click(screen.getByRole("menuitem", { name: "Unpin" }));
    expect(setPinned).toHaveBeenCalledExactlyOnceWith("river", false);
    expect(rowOrder()).toEqual(["river", "aurora"]);
    host.conversations[1] = { ...host.conversations[1], pinned: false } as ConversationView;
    await act(async () => pending.resolve());
    await waitFor(() => expect(rowOrder()).toEqual(["aurora", "river"]));
    await waitFor(() => expect(rowMoreButton("river")).toHaveFocus());
  });

  it("reports a rejected pin without reordering and offers Pin again", async () => {
    vi.spyOn(bridge, "set_conversation_pinned").mockRejectedValue(new Error("denied"));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(await rowMenuItem("aurora", "Pin"));
    expect(await screen.findByRole("alert")).toHaveTextContent("Conversation pin not changed: denied");
    expect(rowOrder()).toEqual(["aurora", "river"]);
    await waitFor(() => expect(document.querySelector("[data-conversation-pending]")).toBeNull());
    expect(await rowMenuItem("aurora", "Pin")).not.toHaveAttribute("aria-disabled");
  });

  it("keeps a conversation pinned after a rejected unpin and offers Unpin again", async () => {
    host.conversations[1] = { ...host.conversations[1], pinned: true } as ConversationView;
    vi.spyOn(bridge, "set_conversation_pinned").mockRejectedValue(new Error("denied"));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(await rowMenuItem("river", "Unpin"));
    expect(await screen.findByRole("alert")).toHaveTextContent("denied");
    expect(within(document.querySelector<HTMLElement>("[data-conversation-row='river']")!).getByRole("img", { name: "Pinned" })).toBeInTheDocument();
    expect(rowOrder()).toEqual(["river", "aurora"]);
    await waitFor(() => expect(document.querySelector("[data-conversation-pending]")).toBeNull());
    expect(await rowMenuItem("river", "Unpin")).not.toHaveAttribute("aria-disabled");
  });

  it("reports a saved pin when the post-save refresh fails", async () => {
    vi.spyOn(bridge, "set_conversation_pinned").mockResolvedValue();
    render(<App />);
    await screen.findByText("Hello from Aurora");
    vi.mocked(bridge.load_state).mockRejectedValueOnce(new Error("offline"));
    fireEvent.click(await rowMenuItem("aurora", "Pin"));
    expect(await screen.findByRole("alert")).toHaveTextContent("Pinned, but the list could not refresh: offline");
  });

  it("offers no row menu while encryption is locked", async () => {
    host.encryption = { state: "locked" } as DesktopSnapshot["encryption"];
    render(<App />);
    await waitFor(() => expect(document.getElementById("thread-list")).toBeInTheDocument());
    expect(document.querySelector("[data-more-conversation-id]")).not.toBeInTheDocument();
    expect(screen.queryByRole("menu", { name: /^Actions for / })).not.toBeInTheDocument();
  });

  it("keeps local drafts ordered below pinned established conversations", async () => {
    host.conversations[1] = { ...host.conversations[1], pinned: true } as ConversationView;
    host.drafts.set("draft-one", { id: "draft-one", conversationId: "draft-one", text: "", recipientIds: ["one"], attachmentIds: [], revision: "1" });
    host.drafts.set("draft-two", { id: "draft-two", conversationId: "draft-two", text: "", recipientIds: ["two"], attachmentIds: [], revision: "1" });
    const saving = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockReturnValue(saving.promise);
    render(<App />);

    fireEvent.click(await findNewConversationAction());
    await screen.findByLabelText("Recipients");

    const rows = [...document.querySelectorAll("[data-conversation-row]")].map((row) => row.getAttribute("data-conversation-row")!);
    const localDraft = rows.find((id) => id.startsWith("new:"))!;
    expect(rows[0]).toBe("river");
    expect(rows.indexOf("river")).toBeLessThan(rows.indexOf(localDraft));
    expect(rows.indexOf(localDraft)).toBeLessThan(rows.indexOf("aurora"));
    expect(rows.indexOf("draft-one")).toBeLessThan(rows.indexOf("draft-two"));
  });

  it("keeps the selected conversation and its local draft when a remote pin refreshes another row", async () => {
    render(<App />);

    await screen.findByText("Hello from Aurora");
    fireEvent.change(message(), { target: { value: "Keep this draft" } });
    host.conversations[1] = { ...host.conversations[1], pinned: true } as ConversationView;
    await act(async () => hint?.());

    await waitFor(() => expect(document.querySelector("[data-conversation-row]")?.getAttribute("data-conversation-row")).toBe("river"));
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("Aurora");
    expect(message()).toHaveValue("Keep this draft");
  });
});

describe("new-recipient drafts", () => {
  it("hides the composer and exposes a draft CTA when no conversation is selected", async () => {
    host.conversations = [];
    render(<App />);

    const cta = await findEmptyConversationAction();
    expect(cta).toHaveAttribute("id", "new-conversation-cta");
    expect(screen.queryByLabelText("Composer")).not.toBeInTheDocument();
    expect(document.getElementById("conversation-stage")).toHaveStyle({
      "--composer-overlay-height": "0px",
    });

    fireEvent.click(cta);

    expect(await screen.findByLabelText("Recipients")).toBeInTheDocument();
    expect(screen.getByLabelText("Composer")).toBeInTheDocument();
    expect(document.getElementById("new-conversation-cta")).not.toBeInTheDocument();
  });

  it("starts an in-place draft from the main navbar", async () => {
    host.conversations = [];
    render(<App />);

    fireEvent.click(await findNewConversationAction());

    expect(await screen.findByLabelText("Recipients")).toBeInTheDocument();
    expect(document.getElementById("new-conversation-cta")).not.toBeInTheDocument();
  });

  it("does not show the CTA for a selected conversation", async () => {
    render(<App />);

    await screen.findByText("Hello from Aurora");

    expect(document.getElementById("new-conversation-cta")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Composer")).toBeInTheDocument();
  });

  it("does not show the CTA while a new draft save is pending", async () => {
    host.conversations = [];
    const save = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockReturnValueOnce(save.promise);
    render(<App />);

    fireEvent.click(await findNewConversationAction());
    const recipients = await screen.findByLabelText("Recipients");
    fireEvent.change(recipients, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(recipients, { key: "Enter" });

    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledOnce());
    expect(document.getElementById("new-conversation-cta")).not.toBeInTheDocument();

    await act(async () => save.resolve({
      id: "draft-conv-new-1",
      conversationId: "conv-new-1",
      text: "",
      recipientIds: ["+12025550100"],
      attachmentIds: [],
      revision: "1",
    }));
  });

  it("restores the empty CTA after deleting the last blank draft", async () => {
    host.conversations = [];
    render(<App />);

    fireEvent.click(await findNewConversationAction());
    expect(await screen.findByLabelText("Recipients")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Delete draft" }));

    expect(await findEmptyConversationAction()).toBeInTheDocument();
    expect(screen.queryByLabelText("Composer")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Recipients")).not.toBeInTheDocument();
    expect(document.getElementById("conversation-stage")).toHaveStyle({
      "--composer-overlay-height": "0px",
    });
    expect(screen.queryByRole("button", { name: "Delete draft" })).not.toBeInTheDocument();

    fireEvent.click(await findEmptyConversationAction());
    expect(await screen.findByLabelText("Recipients")).toBeInTheDocument();
  });

  it("shows an initial load error without mounting the composer", async () => {
    vi.mocked(bridge.load_state).mockRejectedValue(new Error("Initial state unavailable"));
    render(<App />);

    expect(await screen.findByText("Initial state unavailable")).toHaveAttribute("role", "alert");
    expect(document.getElementById("new-conversation-cta")).toBeVisible();
    expect(screen.queryByLabelText("Composer")).not.toBeInTheDocument();
  });

  it("clears an applied refresh failure without dismissing action feedback", async () => {
    vi.mocked(bridge.load_state).mockRejectedValueOnce(new Error("Initial state unavailable"));
    render(<App />);
    await screen.findByRole("alert");

    // An early frame can run before React removes the focused notice button.
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      queueMicrotask(() => callback(performance.now()));
      return 0;
    });
    vi.mocked(bridge.load_state).mockImplementation(async id => host.load(id));
    const retryRefresh = screen.getByRole("button", { name: "Retry refresh" });
    retryRefresh.focus();
    fireEvent.click(retryRefresh);
    const composer = await screen.findByLabelText("Message");
    await waitFor(() => expect(document.querySelector('[data-app-notice-source="refresh"]')).toBeNull());
    await waitFor(() => expect(composer).toHaveFocus());

    vi.mocked(bridge.pick_attachments).mockRejectedValueOnce(new Error("Picker unavailable"));
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    const action = await screen.findByTestId("app-notice-action");
    expect(action).toHaveTextContent("Picker unavailable");
    expect(action).toHaveAttribute("data-app-notice-severity", "error");
    expect(within(action).getByRole("alert")).toBeInTheDocument();

    await act(async () => hint?.());
    expect(screen.getByTestId("app-notice-action")).toHaveTextContent("Picker unavailable");

    const dismiss = within(action).getByRole("button", { name: "Dismiss action notice" });
    dismiss.focus();
    fireEvent.click(dismiss);
    await waitFor(() => expect(composer).toHaveFocus());
  });

  it("keeps a persistent refresh error when a superseded navigation response succeeds", async () => {
    const superseded = deferred<DesktopSnapshot>();
    const queued = deferred<DesktopSnapshot>();
    render(<App />);
    await screen.findByText("Hello from Aurora");

    vi.mocked(bridge.load_state).mockRejectedValueOnce(new Error("Refresh unavailable"));
    await act(async () => hint?.());
    const refreshNotice = () => document.querySelector<HTMLElement>('[data-app-notice-source="refresh"]');
    await waitFor(() => expect(refreshNotice()).not.toBeNull());

    vi.mocked(bridge.load_state).mockReturnValueOnce(superseded.promise).mockReturnValueOnce(queued.promise);
    const callsBeforeNavigation = vi.mocked(bridge.load_state).mock.calls.length;
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(callsBeforeNavigation + 1));
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    await act(async () => superseded.resolve(host.load("river")));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(callsBeforeNavigation + 2));

    const notice = refreshNotice()!;
    expect(notice).toBeInTheDocument();
    expect(within(notice).getByRole("button", { name: /^Retry(ing)? refresh$/ })).toBeInTheDocument();
    expect(within(notice).queryByRole("button", { name: /dismiss/i })).not.toBeInTheDocument();
    await act(async () => queued.resolve(host.load("aurora")));
  });

  it("keeps the application banner outside composer windows", async () => {
    render(<App />);
    await screen.findByLabelText("Message");
    vi.mocked(bridge.pick_attachments).mockRejectedValueOnce(new Error("Picker unavailable"));
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    const mainBanner = await screen.findByTestId("app-notice-action");
    expect(document.getElementById("composer-area")).not.toContainElement(mainBanner);

    cleanup();
    openComposerWindow("aurora");
    render(<App />);
    await screen.findByLabelText("Message");
    vi.mocked(bridge.pick_attachments).mockRejectedValueOnce(new Error("Picker unavailable"));
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    const detachedBanner = await screen.findByTestId("app-notice-action");
    expect(document.getElementById("composer-area")).not.toContainElement(detachedBanner);
  });

  it("keeps a new draft's recipient title when the inbox is empty", async () => {
    host.conversations = [];
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    await waitFor(() => expect(document.querySelector("[data-header-title]")?.textContent).toBe("Peppy"));
    const omni = await screen.findByRole("combobox", { name: "Search Peppy" });
    fireEvent.change(omni, { target: { value: "+1 202 555 0100" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0100"));
    await waitFor(() => expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual(["+12025550100"]));
    await waitFor(() => expect(document.querySelector("[data-header-title]")?.textContent).toBe("(202) 555-0100"));
  });

  it("continues a guarded Omni start after a real outside pointer closes search", async () => {
    vi.spyOn(bridge, "list_contact_books").mockResolvedValue([{
      id: "book", deviceName: "Phone", state: "active", contactCount: 0,
      capabilities: { canWrite: true, canDelete: true, supportsNotes: true, supportsPhoto: true, supportsBirthday: true },
      lastSyncAt: "now", pendingEditCount: 0,
    }]);
    vi.spyOn(bridge, "list_contacts_page").mockResolvedValue({ contacts: [], total: 0 });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Contacts" }));
    await screen.findByRole("region", { name: "Contacts browser" });
    fireEvent.click(screen.getByRole("button", { name: "Search everything, not just Contacts" }));
    const newContact = await screen.findByLabelText("New contact");
    await waitFor(() => expect(newContact).toBeEnabled());
    fireEvent.click(newContact);
    fireEvent.change(await screen.findByLabelText("Given name"), { target: { value: "Unsaved" } });

    const omni = screen.getByRole("combobox", { name: "Search Peppy" });
    const startGuardedConversation = async () => {
      fireEvent.change(omni, { target: { value: "+1 202 555 0100" } });
      fireEvent.click(await screen.findByText("Start conversation with (202) 555-0100"));
    };
    await startGuardedConversation();
    const keepEditing = await screen.findByRole("button", { name: "Keep editing" });
    await waitFor(() => expect(omni).toHaveValue(""));
    expect(document.querySelector("[data-omni-search-results]")).not.toBeInTheDocument();
    fireEvent.pointerDown(keepEditing);
    fireEvent.click(keepEditing);
    expect(screen.getByLabelText("Given name")).toHaveValue("Unsaved");
    expect(host.drafts.has("conv-new-1")).toBe(false);

    await startGuardedConversation();
    const discard = await screen.findByRole("button", { name: "Discard" });
    await waitFor(() => expect(omni).toHaveValue(""));
    fireEvent.pointerDown(discard);
    fireEvent.click(discard);

    await waitFor(() => expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual(["+12025550100"]));
  });

  it("resolves an exact later-page contact identity and preserves its stored short address", async () => {
    const firstPage = Array.from({ length: 200 }, (_, index) => ({
      id: `other-${index}`, bookId: "book", revision: "1", displayName: "Other", phones: [], emails: [], addresses: [],
    }));
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "Ada", items: [{ kind: "contact", bookId: "book", contactId: "ada", title: "Ada", subtitle: "Contact", phones: [], phoneCount: 0 }], indexState: "ready",
      hasMore: { conversation: false, message: false, contact: false },
    });
    const listContacts = vi.spyOn(bridge, "list_contacts_page").mockResolvedValue({
      contacts: [...firstPage, { id: "ada", bookId: "book", revision: "1", displayName: "Ada", phones: [{ label: "Work", number: "short code / 1" }], emails: [], addresses: [] }],
      total: 201, throughFound: true,
    });
    render(<App />);
    const omni = await screen.findByRole("combobox", { name: "Search Peppy" });
    fireEvent.click(await screen.findByRole("button", { name: "Search everything, not just Conversations" }));
    fireEvent.change(omni, { target: { value: "Ada" } });
    fireEvent.click(await screen.findByRole("option", { name: "Start conversation with Ada" }));

    await waitFor(() => expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual(["short code / 1"]));
    expect(listContacts).toHaveBeenCalledWith("book", { through: "ada", sort: { key: "family", direction: "asc" } });
  });

  it("keeps a missing contact lookup inline and does not create a draft", async () => {
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "Missing", items: [{ kind: "contact", bookId: "book", contactId: "missing", title: "Missing", subtitle: "Contact", phones: [], phoneCount: 0 }], indexState: "ready",
      hasMore: { conversation: false, message: false, contact: false },
    });
    vi.spyOn(bridge, "list_contacts_page").mockResolvedValue({ contacts: [], total: 0, throughFound: false });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Search everything, not just Conversations" }));
    fireEvent.change(await screen.findByRole("combobox", { name: "Search Peppy" }), { target: { value: "Missing" } });
    fireEvent.click(await screen.findByRole("option", { name: "Start conversation with Missing" }));

    expect(await screen.findByText("This contact is no longer available.")).toBeInTheDocument();
    expect(host.drafts.size).toBe(0);
  });

  it("reuses a singleton or local draft but never a group conversation", async () => {
    host.conversations.push({ ...conversationWireDefaults, id: "single", name: "Single", preview: "", unread: 0, messages: [], participants: ["+12025550100"] });
    host.conversations.push({ ...conversationWireDefaults, id: "group", name: "Group", preview: "", unread: 0, messages: [], participants: ["+12025550101", "+12025550102"] });
    render(<App />);
    const omni = await screen.findByRole("combobox", { name: "Search Peppy" });

    fireEvent.change(omni, { target: { value: "+1 202 555 0100" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0100"));
    await waitFor(() => expect(bridge.load_state).toHaveBeenLastCalledWith("single", undefined, { conversationOnly: true }));
    await waitFor(() => expect(document.activeElement).toBe(document.getElementById("composer-textarea")));

    host.failSaves = { code: "offline", message: "offline" };
    fireEvent.change(omni, { target: { value: "+1 202 555 0103" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0103"));
    await screen.findByRole("alert");
    host.failSaves = undefined;
    fireEvent.change(omni, { target: { value: "+1 202 555 0103" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0103"));
    await waitFor(() => expect(screen.getByRole("button", { name: "Remove (202) 555-0103" })).toBeInTheDocument());
    expect(host.drafts.size).toBe(0);

    fireEvent.change(omni, { target: { value: "+1 202 555 0101" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0101"));
    await waitFor(() => expect([...host.drafts.values()].some((draft) => draft.recipientIds[0] === "+12025550101")).toBe(true));
  });

  it("cancels an immediate clean-Contacts start when search closes during a pending flush", async () => {
    vi.spyOn(bridge, "list_contact_books").mockResolvedValue([{
      id: "book", deviceName: "Phone", state: "active", contactCount: 0,
      capabilities: { canWrite: true, canDelete: true, supportsNotes: true, supportsPhoto: true, supportsBirthday: true }, lastSyncAt: "now", pendingEditCount: 0,
    }]);
    vi.spyOn(bridge, "list_contacts_page").mockResolvedValue({ contacts: [], total: 0 });
    const pendingSave = deferred<Draft>();
    vi.spyOn(bridge, "save_draft").mockReturnValueOnce(pendingSave.promise);
    render(<App />);
    await screen.findByLabelText("Message");
    type("pending flush");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledOnce());
    fireEvent.click(await screen.findByRole("button", { name: "Contacts" }));
    fireEvent.click(screen.getByRole("button", { name: "Search everything, not just Contacts" }));
    const omni = screen.getByRole("combobox", { name: "Search Peppy" });
    fireEvent.change(omni, { target: { value: "+1 202 555 0100" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0100"));
    fireEvent.keyDown(omni, { key: "Escape" });
    pendingSave.resolve({ id: "draft-aurora", conversationId: "aurora", text: "pending flush", recipientIds: [], attachmentIds: [], revision: "1" });
    await act(async () => { await pendingSave.promise; });

    expect(vi.mocked(bridge.save_draft).mock.calls.some(
      ([input]) => input.recipientIds.includes("+12025550100"),
    )).toBe(false);
    expect(screen.getByRole("region", { name: "Contacts browser" })).toBeInTheDocument();
  });

  it("keeps an immediate clean-Contacts flush failure inline in Omni", async () => {
    vi.spyOn(bridge, "list_contact_books").mockResolvedValue([{
      id: "book", deviceName: "Phone", state: "active", contactCount: 0,
      capabilities: { canWrite: true, canDelete: true, supportsNotes: true, supportsPhoto: true, supportsBirthday: true }, lastSyncAt: "now", pendingEditCount: 0,
    }]);
    vi.spyOn(bridge, "list_contacts_page").mockResolvedValue({ contacts: [], total: 0 });
    render(<App />);
    await screen.findByLabelText("Message");
    host.failSaves = { code: "offline", message: "offline" };
    type("will fail");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledOnce());
    fireEvent.click(await screen.findByRole("button", { name: "Contacts" }));
    fireEvent.click(screen.getByRole("button", { name: "Search everything, not just Contacts" }));
    const omni = screen.getByRole("combobox", { name: "Search Peppy" });
    fireEvent.change(omni, { target: { value: "+1 202 555 0100" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0100"));

    expect(await screen.findByText("Could not start the conversation.")).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Retry starting conversation" })).toBeInTheDocument();
    expect(host.drafts.has("conv-new-1")).toBe(false);
  });

  it("deletes an empty recipientless draft directly and confirms before deleting content", async () => {
    host.drafts.set("empty-draft", { id: "draft-empty", conversationId: "empty-draft", text: "keep until confirmed", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(document.querySelector('[data-conversation-id="empty-draft"]')).toBeInTheDocument());
    fireEvent.click(document.querySelector('[data-conversation-id="empty-draft"]')!);
    await waitFor(() => expect(document.getElementById("conversation-delete-draft")).toBeInTheDocument());
    const remove = document.getElementById("conversation-delete-draft")!;
    fireEvent.click(remove);
    expect(document.getElementById("conversation-delete-draft")).toHaveAccessibleName("Confirm delete draft");
    expect(host.drafts.has("empty-draft")).toBe(true);
    await act(async () => hint?.());
    expect(document.getElementById("conversation-delete-draft")).toHaveAccessibleName("Confirm delete draft");
    fireEvent.click(document.getElementById("conversation-delete-draft")!);
    await waitFor(() => expect(host.drafts.has("empty-draft")).toBe(false));
  });

  it("abandons an offscreen draft deletion when its lookup crosses a session reset", async () => {
    host.drafts.set("empty-draft", { id: "draft-empty", conversationId: "empty-draft", text: "", recipientIds: [], attachmentIds: [], revision: "1" });
    const adopt = vi.spyOn(DraftStore.prototype, "adopt");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const remove = await waitFor(() => {
      const button = document.querySelector('[data-delete-conversation-id="empty-draft"]');
      expect(button).toBeInTheDocument();
      return button!;
    });
    const oldSnapshot = host.load("empty-draft");
    const held = deferred<DesktopSnapshot>();
    const started = deferred<void>();
    vi.mocked(bridge.load_state).mockImplementationOnce(() => { started.resolve(); return held.promise; });
    fireEvent.click(remove);
    await started.promise;
    host.connection = { state: "connected", origin: "https://new-session.test" };
    host.drafts.delete("empty-draft");
    act(() => broadcastHint());
    await waitFor(() => expect(document.querySelector('[data-delete-conversation-id="empty-draft"]')).not.toBeInTheDocument());
    adopt.mockClear();
    await act(async () => { held.resolve(oldSnapshot); await held.promise; });
    expect(adopt.mock.calls.some(([id, draft]) => id === "empty-draft" && draft?.id === "draft-empty")).toBe(false);
    expect(bridge.discard_draft).not.toHaveBeenCalled();
  });

  it("creates the draft with empty IDs, then saves and sends with the host-assigned IDs", async () => {
    const save = vi.mocked(bridge.save_draft);
    render(<App />);
    const omni = await screen.findByRole("combobox", { name: "Search Peppy" });
    fireEvent.change(omni, { target: { value: "+1 202 555 0100" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0100"));

    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    expect(save.mock.calls[0][0]).toMatchObject({
      id: "",
      conversationId: "",
      recipientIds: ["+12025550100"],
      expectedRevision: "0",
    });
    await waitFor(() =>
      expect(bridge.load_state).toHaveBeenLastCalledWith("conv-new-1"),
    );
    expect(document.querySelector('[data-recipient-id="+12025550100"]')).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove (202) 555-0100" })).toBeInTheDocument();
    expect(screen.getByLabelText("Recipients")).toHaveValue("");

    type("first message");
    await waitFor(() => expect(save).toHaveBeenCalledTimes(2));
    expect(save.mock.calls[1][0]).toMatchObject({
      id: "draft-conv-new-1",
      conversationId: "conv-new-1",
      text: "first message",
      expectedRevision: "1",
    });

    await chooseGateway(SMS_ONLY);
    await waitFor(() =>
      expect(host.drafts.get("conv-new-1")?.simId).toBe("sim-1"),
    );
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(host.sent).toHaveLength(1));
    expect(host.sent[0]).toMatchObject({
      conversationId: "conv-new-1",
      text: "first message",
      recipientIds: ["+12025550100"],
      gatewayId: "gw-phone",
      simId: "sim-1",
    });
    expect(host.drafts.get("conv-new-1")).toMatchObject({
      id: "draft-conv-new-1",
      conversationId: "conv-new-1",
      text: "",
      recipientIds: ["+12025550100"],
      attachmentIds: [],
      gatewayId: "gw-phone",
      simId: "sim-1",
      revision: "4",
    });
    expect(
      save.mock.calls.every(
        ([input]) => input.id === "" || input.id === "draft-conv-new-1",
      ),
    ).toBe(true);
  });

  it("keeps a rejected new recipient as an unsaved local draft that can be corrected", async () => {
    render(<App />);
    host.failSaves = {
      code: "invalid-recipient",
      message: "Recipients must be phone numbers.",
    };
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Error saving draft.",
    );
    expect(document.querySelector('[data-recipient-id="+12025550100"]')).toBeInTheDocument();

    host.failSaves = undefined;
    fireEvent.click(screen.getByRole("button", { name: "Remove (202) 555-0100" }));
    fireEvent.change(screen.getByLabelText("Recipients"), {
      target: { value: "+1 202 555 0101" },
    });
    fireEvent.blur(screen.getByLabelText("Recipients"));
    await waitFor(() =>
      expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual([
        "+12025550101",
      ]),
    );
    await waitFor(() =>
      expect(screen.queryByRole("alert")).not.toBeInTheDocument(),
    );
  });

  it("does not save an invalid new recipient", async () => {
    const save = vi.mocked(bridge.save_draft);
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    await waitFor(() => expect(save).toHaveBeenCalledOnce());
    save.mockClear();
    fireEvent.change(picker, { target: { value: "alice@example" } });
    fireEvent.keyDown(picker, { key: "Enter" });

    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(save).not.toHaveBeenCalled();
    expect(picker).toHaveValue("alice@example");
  });

  it("blocks Send while a recipient is pending, then saves the canonical number on commit", async () => {
    host.gateways = [MMS_SIM];
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() => expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual(["+12025550100"]));
    type("ready to send");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());

    const recipients = screen.getByLabelText("Recipients");
    fireEvent.change(recipients, { target: { value: "+1 202" } });
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(document.getElementById("unavailable-hint")).toHaveTextContent(
      "Finish adding the recipient before sending.",
    );

    fireEvent.change(recipients, { target: { value: "+1 202 555 0101" } });
    await waitFor(() => expect(recipients).toHaveValue("+1 202 555 0101"));
    fireEvent.keyDown(recipients, { key: "Enter" });
    await waitFor(() =>
      expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual([
        "+12025550100",
        "+12025550101",
      ]),
    );
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  });

  it("keeps new-compose recipient editing after an incoming history match", async () => {
    host.gateways = [MMS_SIM];
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() => expect(host.drafts.get("conv-new-1")).toBeDefined());

    type("reply after incoming message");
    const recipients = screen.getByLabelText("Recipients");
    fireEvent.change(recipients, { target: { value: "+1 202" } });
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();

    host.conversations.push({
      ...conversationWireDefaults,
      id: "conv-new-1",
      name: "+12025550100",
      preview: "Incoming while composing",
      unread: 1,
      messages: [{
        id: "m-conv-new-1",
        revision: "1",
        sender: "other",
        body: "Incoming while composing",
        timestamp: "now",
        attachments: [],
      }],
    });
    await act(async () => hint?.());

    expect(await screen.findByRole("region", { name: "Message recipients" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
  });

  it("keeps the second group recipient input focused while the first chip rekeys", async () => {
    host.gateways = [MMS_SIM];
    const firstSave = deferred<Draft>();
    const save = vi.mocked(bridge.save_draft).mockImplementationOnce(() => firstSave.promise);
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() => expect(save).toHaveBeenCalledOnce());
    const recipients = screen.getByLabelText("Recipients");
    fireEvent.change(recipients, { target: { value: "+1 202 555 0101" } });
    recipients.focus();
    host.drafts.set("history", { id: "draft-history", conversationId: "history", text: "", recipientIds: ["+12025550100"], attachmentIds: [], revision: "1" });
    firstSave.resolve({ id: "draft-history", conversationId: "history", text: "", recipientIds: ["+12025550100"], attachmentIds: [], revision: "1" });
    await waitFor(() => expect(screen.getByLabelText("Recipients")).toBe(recipients));
    expect(recipients).toHaveFocus();
    expect(recipients).toHaveValue("+1 202 555 0101");
    fireEvent.keyDown(recipients, { key: "Enter" });
    await waitFor(() => expect(host.drafts.get("history")?.recipientIds).toEqual(["+12025550100", "+12025550101"]));
  });

  it("persists an empty recipient list after removing the last chip without restoring it on blur", async () => {
    host.gateways = [MMS_SIM];
    const save = vi.mocked(bridge.save_draft);
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() => expect(host.drafts.get("conv-new-1")).toBeDefined());

    type("ready to send");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    const recipients = screen.getByLabelText("Recipients");
    fireEvent.change(recipients, { target: { value: "+1 202" } });
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Remove (202) 555-0100" }));
    await waitFor(() =>
      expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual([]),
    );
    fireEvent.blur(recipients);
    expect(document.querySelector('[data-recipient-id="+12025550100"]')).not.toBeInTheDocument();
    expect(recipients).toHaveValue("+1 202");
    expect(save.mock.calls.some(([input]) => input.recipientIds.length === 0)).toBe(true);
  });

  it("removes the exact stored ID from a multi-recipient draft", async () => {
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() =>
      expect(document.querySelector('[data-conversation-id="conv-new-1"]')).toBeInTheDocument(),
    );
    const recipients = screen.getByLabelText("Recipients");
    fireEvent.change(recipients, { target: { value: "+1 202 555 0101" } });
    await waitFor(() => expect(recipients).toHaveValue("+1 202 555 0101"));
    fireEvent.keyDown(recipients, { key: "Enter" });
    await waitFor(() =>
      expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual([
        "+12025550100",
        "+12025550101",
      ]),
    );

    fireEvent.click(screen.getByRole("button", { name: "Remove (202) 555-0100" }));
    await waitFor(() =>
      expect(host.drafts.get("conv-new-1")?.recipientIds).toEqual([
        "+12025550101",
      ]),
    );
    expect(document.querySelector('[data-recipient-id="+12025550100"]')).not.toBeInTheDocument();
    expect(document.querySelector('[data-recipient-id="+12025550101"]')).toBeInTheDocument();
  });
});

describe("floating conversation actions", () => {
  it("opens the row target without changing selection", async () => {
    render(<App />);
    await waitFor(() => expect(document.querySelector('[data-header-title]')).toHaveTextContent("Aurora"));
    expect(document.getElementById("header-popout-conversation")).toHaveAccessibleName("Open as chat bubble");
    fireEvent.click(document.querySelector('[data-popout-conversation-id="river"]')!);
    await waitFor(() => expect(bridge.popout_conversation).toHaveBeenCalledWith("river"));
    expect(document.querySelector('[data-header-title]')).toHaveTextContent("Aurora");
  });

  it("blocks popout when saving the target draft fails", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "io", message: "Disk full." };
    type("unsaved target");
    await screen.findByRole("alert");
    fireEvent.click(document.getElementById("header-popout-conversation")!);
    await screen.findByText(/Not opened/);
    expect(bridge.popout_conversation).not.toHaveBeenCalled();
  });

  it("uses the persisted conversation ID after a local draft is rekeyed", async () => {
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() => expect(bridge.load_state).toHaveBeenLastCalledWith("conv-new-1"));
    fireEvent.click(document.getElementById("header-popout-conversation")!);
    await waitFor(() => expect(bridge.popout_conversation).toHaveBeenCalledWith("conv-new-1"));
  });

  it("keeps Send available while a rekeyed new conversation refreshes", async () => {
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    await chooseGateway(SMS_ONLY);
    const refresh = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockImplementation(async (id) => {
      if (id === "conv-new-1") return refresh.promise;
      const state = host.load(id);
      return { ...state, conversations: state.conversations.filter((row) => row.id !== "conv-new-1") };
    });
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() => expect(bridge.load_state).toHaveBeenLastCalledWith("conv-new-1"));
    type("first message");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    await act(async () => refresh.resolve(host.load("conv-new-1")));
  });
});

describe("conversation selection", () => {
  it("loads the selected conversation's messages and stored draft from the host", async () => {
    host.drafts.set("river", {
      id: "draft-river",
      conversationId: "river",
      text: "river draft",
      recipientIds: ["+12025550100"],
      attachmentIds: [],
      revision: "4",
    });
    render(<App />);
    expect(await screen.findByText("Hello from Aurora")).toBeInTheDocument();
    type("aurora text");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() =>
      expect(bridge.load_state).toHaveBeenLastCalledWith("river", undefined, { conversationOnly: true }),
    );
    expect(await screen.findByText("Hello from River")).toBeInTheDocument();
    expect(screen.queryByText("Hello from Aurora")).not.toBeInTheDocument();
    await waitFor(() => expect(message()).toHaveValue("river draft"));
    await waitFor(() =>
      expect(host.drafts.get("aurora")?.text).toBe("aurora text"),
    );

    type("river edit");
    await waitFor(() =>
      expect(host.drafts.get("river")).toMatchObject({
        text: "river edit",
        revision: "5",
      }),
    );
  });

  it("ignores a slower response for a conversation that is no longer selected", async () => {
    const slow = deferred<DesktopSnapshot>();
    render(<App />);
    await screen.findByText("Hello from Aurora");
    vi.mocked(bridge.load_state).mockImplementationOnce(() => slow.promise);
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    expect(await screen.findByText("Hello from Aurora")).toBeInTheDocument();
    await act(async () => slow.resolve(host.load("river")));
    expect(screen.getByText("Hello from Aurora")).toBeInTheDocument();
  });
});

describe("draft durability", () => {
  it("restores the draft when an update races a send", async () => {
    vi.mocked(bridge.send_draft).mockRejectedValueOnce({ code: "update-in-progress" });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("Keep this message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("Keep this message"));
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await waitFor(() => expect(message()).toHaveValue("Keep this message"));
    expect(await screen.findByText(UPDATE_SEND_FAILURE)).toBeInTheDocument();
  });

  it("clears to a fresh message buffer before an accepted send finishes", async () => {
    const response = delayAcceptedSend();
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("sent message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("sent message"));

    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    try {
      await waitFor(() => expect(message()).toHaveValue(""));
      type("next message");
      expect(message()).toHaveValue("next message");
    } finally {
      response.resolve();
    }
  });

  it("keeps a new local composer writable without waiting for a stored draft", async () => {
    render(<App />);
    fireEvent.click(await findNewConversationAction());

    type("new local message");

    expect(message()).toHaveValue("new local message");
  });

  it("shows a quiet retry notice when saving the active draft fails", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    host.failSaves = { code: "io", message: "Disk full." };

    type("kept locally");

    const notice = await screen.findByRole("alert");
    expect(notice).toHaveAttribute("data-draft-notice");
    expect(notice).toHaveTextContent("Error saving draft.");
    expect(notice.closest("#composer-inline-status")).not.toBeNull();
    expect(within(document.getElementById("composer-inline-status")!).getAllByText("Error saving draft.")).toHaveLength(1);
    expect(within(notice).getByRole("button", { name: "Retry" })).toBeEnabled();
  });

  it("keeps a distinct draft sync failure alongside a save-failed notice", async () => {
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "stored",
      recipientIds: [],
      attachmentIds: [],
      revision: "1",
      sync: { state: "failed", expiresAt: null, conflicts: [], notice: null, sendRequiresConnection: false },
    });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "io", message: "Disk full." };

    type("kept locally");

    const inlineStatus = document.getElementById("composer-inline-status")!;
    expect(await within(inlineStatus).findByText("Error saving draft.")).toBeInTheDocument();
    expect(within(inlineStatus).getAllByText("Error saving draft.")).toHaveLength(1);
    expect(within(inlineStatus).getByText("Draft sync failed.")).toBeInTheDocument();
  });

  it("keeps ordinary autosaves quiet with no saved notice", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("composer-inline-status")).toHaveTextContent("Choose a phone and SIM.");

    type("first quiet edit");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("first quiet edit"));
    type("second quiet edit");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("second quiet edit"));
    const latestSave = vi.mocked(bridge.save_draft).mock.results.at(-1)?.value;
    await act(async () => { await latestSave; });

    expect(document.querySelector("[data-draft-notice]")).toBeNull();
    expect(screen.queryByText("Draft saved.")).not.toBeInTheDocument();
  });

  it("shows Draft saved. only after a retry recovers a failed save, then clears it after about 2s", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "io", message: "Disk full." };
    type("recover me");
    const failure = await screen.findByRole("alert");
    const retry = within(failure).getByRole("button", { name: "Retry" });
    retry.focus();

    host.failSaves = undefined;
    await useFakeTimersAfterJsdomFrame({ shouldAdvanceTime: true, toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      fireEvent.click(retry);

      const saved = await screen.findByText("Draft saved.");
      expect(saved.closest("[data-draft-notice]")).toHaveAttribute("data-draft-notice", "saved");
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      // The action vanished, so focus returns to the composer and is not moved later.
      expect(message()).toHaveFocus();
      await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("recover me"));

      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
      expect(screen.getByText("Draft saved.")).toBeInTheDocument();

      await act(async () => { await vi.advanceTimersByTimeAsync(1_000); });
      expect(screen.queryByText("Draft saved.")).not.toBeInTheDocument();
      expect(message()).toHaveFocus();
    } finally {
      cleanupAndRestoreRealTimers();
    }
  }, 10_000);

  it("keeps the next message buffer when an accepted send resolves after typing", async () => {
    const response = delayAcceptedSend();
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("sent message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("sent message"));

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    try {
      await waitFor(() => expect(message()).toHaveValue(""));
      type("next message");
    } finally {
      response.resolve();
    }

    await waitFor(() => expect(message()).toHaveValue("next message"));
    expect(host.sent[0]?.text).toBe("sent message");
  });

  it("shows a queued local bubble while a send is pending", async () => {
    const response = delayAcceptedSend();
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("queued message");

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => {
      const pending = document.querySelector("[data-pending-send-id]");
      expect(pending).toHaveTextContent("queued message");
      expect(pending).toHaveTextContent("Queued locally");
    });

    response.resolve();
    await waitFor(() => expect(document.querySelector("[data-pending-send-id]")).toBeNull());
  });

  it("keeps a pending send visible after switching during draft flush", async () => {
    host.conversations[0].messages.push({
      id: "old-self", revision: "1", sender: "self", body: "old self message",
      timestamp: "unparseable", attachments: [],
    });
    const response = delayAcceptedSend();
    const saved = deferred<Draft>();
    let saveInput: Parameters<typeof bridge.save_draft>[0] | undefined;
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    vi.mocked(bridge.save_draft).mockImplementationOnce((input) => {
      saveInput = input;
      return saved.promise;
    });
    type("queued after switch");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(saveInput).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await screen.findByText("Hello from River");
    await act(async () => saved.resolve(host.save(saveInput!)));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    await screen.findByText("old self message");
    await waitFor(() => expect(document.querySelector("[data-pending-send-id]")).toHaveTextContent("queued after switch"));
    response.resolve();
  });

  it.each([
    ["main window", () => undefined],
    ["composer window", () => openComposerWindow("aurora")],
    ["head-panel window", () => openComposerWindow("aurora", true)],
  ])("scrolls the queued local bubble into view in the %s", async (_windowName, openWindow) => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    const response = delayAcceptedSend();
    if (_windowName === "head-panel window") {
      host.drafts.set("aurora", {
        id: "draft-aurora",
        conversationId: "aurora",
        text: "",
        recipientIds: [],
        attachmentIds: [],
        gatewayId: SMS_ONLY.id,
        simId: SMS_ONLY.simId,
        revision: "1",
      });
    }
    openWindow();
    try {
      render(<App />);
      await screen.findByText("Hello from Aurora");
      const list = screen.getByRole("log", { name: "Messages" });
      list.scrollTop = 930;
      fireEvent.scroll(list);
      if (_windowName !== "head-panel window") await chooseGateway(SMS_ONLY);
      type("scroll queued message");

      fireEvent.click(screen.getByRole("button", { name: "Send" }));

      await waitFor(() => expect(document.querySelector("[data-pending-send-id]")).toBeInTheDocument());
      expect(list.scrollTop).toBe(list.scrollHeight);

      response.resolve();
      await waitFor(() => expect(document.querySelector("[data-pending-send-id]")).toBeNull());
    } finally {
      restoreGeometry();
    }
  });

  it("does not scroll or show a queued local bubble in detached history", async () => {
    const restoreGeometry = mockMessageListGeometry({ overlay: 0, viewport: 100, scrollHeight: 1_000 });
    const response = delayAcceptedSend();
    const conversation = host.conversations[0];
    const target = conversation.messages[0];
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "target",
      items: [{ kind: "message", conversationId: conversation.id, messageId: target.id, title: "Aurora", snippet: target.body, timestamp: target.timestamp }],
      indexState: "ready",
      hasMore: { conversation: false, message: false, contact: false },
    });
    vi.spyOn(bridge, "load_message_window").mockResolvedValue({ conversationId: conversation.id, messages: [target], hasOlder: true, hasNewer: true });
    try {
      render(<App />);
      await screen.findByText(target.body);
      fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "target" } });
      const hit = await waitFor(() => {
        const result = document.querySelector<HTMLElement>("[data-search-hit]");
        expect(result).not.toBeNull();
        return result!;
      });
      fireEvent.click(hit);
      await screen.findByRole("button", { name: "Load newer messages" });
      const list = screen.getByRole("log", { name: "Messages" });
      list.scrollTop = 400;
      fireEvent.scroll(list);
      await chooseGateway(SMS_ONLY);
      type("detached queued message");

      fireEvent.click(screen.getByRole("button", { name: "Send" }));
      await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());

      expect(list.scrollTop).toBe(400);
      expect(document.querySelector("[data-pending-send-id]")).toBeNull();
      response.resolve();
    } finally {
      restoreGeometry();
    }
  });

  it("removes a pending bubble when the send is rejected, after the draft is restored", async () => {
    const rejection = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(rejection.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("rejected message");

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(document.querySelector("[data-pending-send-id]")).toHaveTextContent("rejected message"));

    rejection.resolve({ accepted: false, status: "failed-before-submit", reason: "Carrier refused the message." });

    await waitFor(() => expect(message()).toHaveValue("rejected message"));
    await waitFor(() => expect(document.querySelector("[data-pending-send-id]")).toBeNull());
  });

  it("shows the real queued row once and drops the pending bubble when refresh lands before send_draft settles", async () => {
    const response = deferred<void>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async (input) => {
      const accepted = host.send(input);
      await response.promise;
      return accepted;
    });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("early refresh message");

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(document.querySelector("[data-pending-send-id]")).toHaveTextContent("early refresh message"));

    host.conversations[0] = {
      ...host.conversations[0],
      messages: [...host.conversations[0].messages, {
        id: "queued-early-row",
        revision: "1",
        sender: "self",
        body: "early refresh message",
        timestamp: new Date().toISOString(),
        status: "queued-local",
        attachments: [],
      }],
    };
    await act(async () => hint?.());

    await waitFor(() => expect(document.querySelector('[data-message-id="queued-early-row"]')).toBeInTheDocument());
    expect(document.querySelector("[data-pending-send-id]")).toBeNull();
    expect(screen.getAllByText("early refresh message")).toHaveLength(1);

    response.resolve();
    await waitFor(() => expect(screen.getAllByText("early refresh message")).toHaveLength(1));
    expect(document.querySelector("[data-pending-send-id]")).toBeNull();
  });

  it("replaces a pending bubble with the real queued row after refresh", async () => {
    vi.mocked(bridge.send_draft).mockImplementationOnce(async (input) => {
      const result = host.send(input);
      host.conversations[0] = {
        ...host.conversations[0],
        messages: [...host.conversations[0].messages, {
          id: "queued-real-row",
          revision: "1",
          sender: "self",
          body: input.text,
          timestamp: new Date().toISOString(),
          status: "queued-local",
          attachments: [],
        }],
      };
      return result;
    });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("real queued message");

    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    await waitFor(() => expect(document.querySelector('[data-message-id="queued-real-row"]')).toBeInTheDocument());
    expect(document.querySelector("[data-pending-send-id]")).toBeNull();
    expect(screen.getAllByText("real queued message")).toHaveLength(1);
  });

  it("keeps a pending bubble when an older self message outside its baseline predates the send window", () => {
    const createdAt = Date.parse("2026-01-01T12:00:00Z");
    const pending: PendingSend = {
      id: "pending:draft-aurora:1",
      conversationId: "aurora",
      content: { text: "queued", recipientIds: [], attachmentIds: [] },
      createdAt,
      baselineSelfIds: new Set(),
    };
    const conversation = {
      id: "aurora",
      messages: [{ id: "old-self", revision: "1", sender: "self", body: "earlier", timestamp: new Date(createdAt - 6 * 60_000).toISOString(), attachments: [] }],
    } as unknown as Parameters<typeof visiblePendingSends>[1];

    expect(visiblePendingSends([pending], conversation, false)).toEqual([pending]);
    expect(visiblePendingSends([pending], conversation, true)).toEqual([]);
  });

  it("hides a pending bubble once a fresh self message outside its baseline arrives", () => {
    const createdAt = Date.parse("2026-01-01T12:00:00Z");
    const pending: PendingSend = {
      id: "pending:draft-aurora:1",
      conversationId: "aurora",
      content: { text: "queued", recipientIds: [], attachmentIds: [] },
      createdAt,
      baselineSelfIds: new Set(["baseline-self"]),
    };
    const conversation = {
      id: "aurora",
      messages: [
        { id: "baseline-self", revision: "1", sender: "self", body: "before", timestamp: new Date(createdAt - 60_000).toISOString(), attachments: [] },
        { id: "fresh-self", revision: "1", sender: "self", body: "queued", timestamp: new Date(createdAt + 1_000).toISOString(), attachments: [] },
      ],
    } as unknown as Parameters<typeof visiblePendingSends>[1];

    expect(visiblePendingSends([pending], conversation, false)).toEqual([]);
  });

  it("restores a failed send without overwriting the next message buffer", async () => {
    const rejection = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(rejection.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("sent message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("sent message"));

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    try {
      await waitFor(() => expect(message()).toHaveValue(""));
      type("next message");
    } finally {
      rejection.reject({ code: "offline", message: "offline" });
    }

    await waitFor(() => expect(message()).toHaveValue("sent message\nnext message"));
  });

  it("requires review instead of silently retrying a stale send", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("sent message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("sent message"));
    host.drafts.set("aurora", {
      ...host.drafts.get("aurora")!,
      text: "changed in another window",
      revision: "99",
    });

    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    const notice = await screen.findByRole("alert");
    expect(notice).toHaveAttribute("data-draft-notice", "stale-send");
    expect(notice).toHaveAttribute("data-kind", "stale-send");
    expect(notice).toHaveTextContent("Not sent. This draft changed in another window. Review it, then send again.");
    expect(message()).toHaveValue("changed in another window");
    expect(bridge.send_draft).toHaveBeenCalledOnce();
    expect(host.sent).toHaveLength(0);

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(host.sent).toHaveLength(1));
    expect(host.sent[0].text).toBe("changed in another window");
    expect(bridge.send_draft).toHaveBeenCalledTimes(2);
  });

  it("shows retry when draft subscription setup rejects", async () => {
    const ready = Promise.reject(new Error("draft listener unavailable"));
    void ready.catch(() => {});
    const unsubscribe = Object.assign(vi.fn(), { ready });
    const draftBridge = bridge as typeof bridge & {
      subscribe_drafts(listener: (draft: Draft) => void): (() => void) & { ready?: Promise<void> };
    };
    const pending = deferred<void>();
    vi.mocked(draftBridge.subscribe_drafts)
      .mockImplementationOnce(() => unsubscribe)
      .mockImplementation(() => Object.assign(vi.fn(), { ready: pending.promise }));

    render(<App />);

    const notice = await screen.findByRole("alert");
    expect(notice).toHaveAttribute("id", "startup-error");
    expect(notice).toHaveTextContent("Draft updates aren't available");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(document.getElementById("startup-screen")).toHaveFocus();
    expect(document.getElementById("startup-error")).not.toBeInTheDocument();
    await waitFor(() => expect(draftBridge.subscribe_drafts).toHaveBeenCalledTimes(2));
  });

  it("serializes delayed saves against the acknowledged revision without replacing newer text", async () => {
    const first = deferred<Draft>();
    const save = vi
      .mocked(bridge.save_draft)
      .mockImplementationOnce(() => first.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    type("first");
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    type("newer");
    first.resolve(host.save(save.mock.calls[0][0]));
    await waitFor(() => expect(save).toHaveBeenCalledTimes(2));
    expect(save.mock.calls[1][0]).toMatchObject({
      id: "draft-aurora",
      text: "newer",
      expectedRevision: "1",
    });
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("newer"));
    expect(message()).toHaveValue("newer");
  });

  it("blocks send after a rejected save, keeps the edits, and sends the latest text once a retry succeeds", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    await waitFor(() => expect(host.drafts.get("aurora")?.simId).toBe("sim-1"));
    type("saved text");
    await waitFor(() =>
      expect(host.drafts.get("aurora")?.text).toBe("saved text"),
    );

    host.failSaves = { code: "io", message: "Disk full." };
    type("latest text");
    const saveFailure = await screen.findByRole("alert");
    expect(saveFailure).toHaveAttribute("data-draft-notice", "save-failed");
    expect(saveFailure).toHaveTextContent("Error saving draft.");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(bridge.send_draft).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveAttribute("data-draft-notice", "save-failed");
    expect(message()).toHaveValue("latest text");

    host.failSaves = undefined;
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() =>
      expect(screen.queryByRole("alert")).not.toBeInTheDocument(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(host.sent).toHaveLength(1));
    expect(host.sent[0].text).toBe("latest text");
    await waitFor(() => expect(message()).toHaveValue(""));
  });

  it("verifies the moved destination before any retained-text write and never overwrites it", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("send only after review");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("send only after review"));
    rejectSendAsMovedToRiver();
    const navigationLoad = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(navigationLoad.promise);

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river"));
    expect(host.drafts.get("river")?.text).toBe("destination hello");

    await act(async () => navigationLoad.resolve(host.load("river")));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("River"));
    const moved = await screen.findByText("Draft added to your existing conversation with River.");
    expect(moved.closest("[data-draft-notice]")).toHaveAttribute("data-draft-notice", "moved");
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
    expect(host.sent).toHaveLength(0);
    expect(host.drafts.get("river")?.text).toBe("destination hello");
  });

  it("copies the exact moved text on demand and keeps it when the clipboard write fails", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("send only after review");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("send only after review"));
    rejectSendAsMovedToRiver();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const moved = (await screen.findByText("Draft added to your existing conversation with River.")).closest("[data-draft-notice]") as HTMLElement;
    const writeText = stubClipboard();
    const firstCopy = deferred<void>();
    writeText.mockImplementationOnce(() => firstCopy.promise);

    const copyButton = within(moved).getByRole("button", { name: "Copy text of retained draft" });
    fireEvent.click(copyButton);
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("send only after review"));
    expect(copyButton).toHaveAttribute("aria-disabled", "true");
    await act(async () => firstCopy.reject(new Error("clipboard denied")));
    await waitFor(() => expect(copyButton).not.toHaveAttribute("aria-disabled"));
    expect(moved).toBeInTheDocument();

    fireEvent.click(copyButton);
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(2));
    expect(writeText).toHaveBeenLastCalledWith("send only after review");
    expect(host.drafts.get("river")?.text).toBe("destination hello");
  });

  it("keeps the moved copy action through an ordinary background refresh", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("restore from source");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("restore from source"));
    rejectSendAsMovedToRiver();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const moved = (await screen.findByText("Draft added to your existing conversation with River.")).closest("[data-draft-notice]") as HTMLElement;

    await act(async () => hint?.());

    expect(moved).toBeInTheDocument();
    const writeText = stubClipboard();
    fireEvent.click(within(moved).getByRole("button", { name: "Copy text of retained draft" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("restore from source"));
    expect(host.drafts.get("river")?.text).toBe("destination hello");
  });

  it("does not write the moved draft from a deferred lookup that resolves after a background refresh", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("restore after refresh");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("restore after refresh"));
    rejectSendAsMovedToRiver();
    const lookup = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(lookup.promise);
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river"));

    await act(async () => hint?.());
    await act(async () => lookup.resolve(host.load("river")));

    expect(host.drafts.get("river")?.text).toBe("destination hello");
    expect(host.drafts.get("aurora")?.text).toBe("restore after refresh");
  });

  it("keeps the source text and offers Retry when the destination lookup fails", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("source feedback");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("source feedback"));
    rejectSendAsMovedToRiver();
    vi.mocked(bridge.load_state).mockRejectedValueOnce(new Error("load failed"));

    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    const failure = await screen.findByRole("alert");
    expect(failure).toHaveAttribute("data-draft-notice");
    expect(within(failure).getByRole("button", { name: "Retry" })).toBeEnabled();
    expect(host.drafts.get("aurora")?.text).toBe("source feedback");
    expect(host.drafts.get("river")?.text).toBe("destination hello");

    fireEvent.click(within(failure).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(host.drafts.get("aurora")?.text).toBe("source feedback");
  });

  it("keeps retained content recoverable and lifecycle unblocked when destination hydration fails", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("recover after failed load");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("recover after failed load"));
    vi.mocked(bridge.load_state).mockRejectedValue(new Error("load failed"));
    rejectSendAsMovedToRiver();

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const failure = await screen.findByRole("alert");
    expect(within(failure).getByRole("button", { name: "Retry" })).toBeEnabled();
    expect(host.drafts.get("aurora")?.text).toBe("recover after failed load");

    await act(async () => lifecycle?.({ id: "request-close-after-recovery", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("request-close-after-recovery", true));
  });

  it("does not apply retained content when destination hydration redirects", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("recover after redirect");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("recover after redirect"));
    const redirected = host.load("aurora");
    vi.mocked(bridge.load_state).mockResolvedValue(redirected);
    rejectSendAsMovedToRiver();

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river"));
    expect(screen.queryByText("Draft added to your existing conversation with River.")).not.toBeInTheDocument();
    expect(host.drafts.get("river")?.text).toBe("destination hello");
    expect(host.drafts.get("aurora")?.text).toBe("recover after redirect");

    await act(async () => lifecycle?.({ id: "request-close-after-redirect", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("request-close-after-redirect", true));
  });

  it("drops a destination recovery load after the active session changes", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("recover in original session");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("recover in original session"));
    rejectSendAsMovedToRiver();
    const moveLookup = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(moveLookup.promise);
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river"));

    host.connection = { ...host.connection, origin: "https://other-session.test" };
    await act(async () => hint?.());
    await waitFor(() => expect(document.getElementById("connection-status")).toHaveTextContent("Connected"));
    await act(async () => moveLookup.resolve({ ...host.load("river"), connection: { state: "connected", origin: "https://example.test" } }));
    expect(host.drafts.get("river")?.text).toBe("destination hello");
    expect(screen.queryByText("Draft added to your existing conversation with River.")).not.toBeInTheDocument();
    expect(host.drafts.get("aurora")?.text).toBe("recover in original session");

    await act(async () => lifecycle?.({ id: "request-close-after-session-change", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("request-close-after-session-change", true));
  });

  it("keeps late-save text visible and explicitly saves a deleted draft as new", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "not-found", message: "deleted" };
    type("late local text");

    const failure = await screen.findByRole("alert");
    expect(failure).toHaveAttribute("data-draft-notice", "save-failed");
    const recover = within(failure).getByRole("button", { name: "Save as new draft" });
    expect(recover).toHaveAttribute("data-draft-action", "save-new");
    expect(message()).toHaveValue("late local text");

    host.failSaves = undefined;
    fireEvent.click(recover);
    await waitFor(() => expect(message()).toHaveValue("late local text"));

    await act(async () => hint?.());
    expect(document.querySelector("[data-draft-notice='save-failed']")).toBeNull();
    expect(message()).toHaveValue("late local text");
  });

  it("keeps local text when a stale save only diverges in text, with a quiet Undo for the replaced host text", async () => {
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "stored",
      recipientIds: [],
      attachmentIds: [],
      revision: "1",
    });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    host.drafts.set("aurora", {
      ...host.drafts.get("aurora")!,
      text: "other window",
      revision: "2",
    });
    type("mine");

    const replaced = (await screen.findByText("Replaced text from another window.")).closest("[data-draft-notice]") as HTMLElement;
    expect(replaced).toHaveAttribute("data-draft-notice", "replaced");
    expect(replaced).toHaveAttribute("role", "status");
    expect(message()).toHaveValue("mine");
    await waitFor(() =>
      expect(host.drafts.get("aurora")).toMatchObject({ text: "mine", revision: "3" }),
    );

    fireEvent.click(within(replaced).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(message()).toHaveValue("other window"));
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("other window"));
  });

  it("silently adopts a clean same-recipient remote text mirror", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, text: "from window two", revision: "2" });

    await act(async () => hint?.());

    expect(message()).toHaveValue("from window two");
    expect(screen.queryByText("Updated from another window.")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Undo|Copy/ })).not.toBeInTheDocument();
  });

  it("silences pure remote mirror updates regardless of window focus", async () => {
    const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    expect(screen.queryByText("Updated from another window.")).not.toBeInTheDocument();
    type("local edit");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("local edit"));
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, text: "from an unfocused mirror", revision: "3" });

    await act(async () => hint?.());

    expect(message()).toHaveValue("from an unfocused mirror");
    expect(screen.queryByRole("button", { name: /Undo|Copy/ })).not.toBeInTheDocument();

    hasFocus.mockReturnValue(true);
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, text: "from a focused update", revision: "4" });
    await act(async () => hint?.());

    expect(message()).toHaveValue("from a focused update");
    expect(screen.queryByText("Updated from another window.")).not.toBeInTheDocument();
  });

  it("offers copy, not Undo, when a remote update changed the recipients of the local text", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    type("mine");
    await waitFor(() => expect(host.drafts.get("aurora")).toMatchObject({ text: "mine", revision: "2" }));
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "other window", recipientIds: ["+15550100"], attachmentIds: [], revision: "3" });

    await act(async () => hint?.());

    const updated = (await screen.findByText("Updated from another window.")).closest("[data-draft-notice]") as HTMLElement;
    expect(within(updated).queryByRole("button", { name: "Undo" })).not.toBeInTheDocument();
    const writeText = stubClipboard();
    fireEvent.click(within(updated).getByRole("button", { name: "Copy text of retained draft" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("mine"));
    expect(message()).toHaveValue("other window");
  });

  it("follows the authoritative conversation and clears a clean remotely sent draft", async () => {
    host.conversations = [];
    host.drafts.set("terminal-source", {
      id: "draft-terminal-source",
      conversationId: "terminal-source",
      text: "sent from another device",
      recipientIds: ["+15550001"],
      attachmentIds: ["remote-image-1", "remote-image-2"],
      revision: "3",
      attachments: [
        { id: "remote-image-1", name: "one.png", mediaType: "image/png", byteSize: 10, state: "ready" },
        { id: "remote-image-2", name: "two.png", mediaType: "image/png", byteSize: 12, state: "ready" },
      ],
      sync: { state: "synced", expiresAt: "2028-11-07T00:00:00Z", conflicts: [], notice: null, sendRequiresConnection: false },
    });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("sent from another device"));
    expect(document.querySelector("#draft-sync-status")).toBeNull();
    expect(document.querySelector('[data-attachment-id="remote-image-1"]')).toBeInTheDocument();

    host.drafts.delete("terminal-source");
    host.conversations = [{
      ...conversationWireDefaults,
      id: "canonical-conversation",
      name: "Canonical recipient",
      preview: "sent from another device",
      unread: 0,
      messages: [{ id: "sent-message", revision: "1", sender: "self", body: "sent from another device", timestamp: "now", attachments: [] }],
    }];
    await act(async () => hint?.());

    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Canonical recipient"));
    expect(message()).toHaveValue("");
    expect(document.querySelector('[data-attachment-id="remote-image-1"]')).not.toBeInTheDocument();
    expect(document.querySelector('[data-attachment-id="remote-image-2"]')).not.toBeInTheDocument();
    expect(document.querySelector("#draft-sync-status")).toBeNull();
  });

  it("keeps edits made while a remote terminal refresh is pending", async () => {
    host.conversations = [];
    host.drafts.set("terminal-source", {
      id: "draft-terminal-source",
      conversationId: "terminal-source",
      text: "old caption",
      recipientIds: ["+15550001"],
      attachmentIds: [],
      revision: "3",
    });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("old caption"));

    const pendingSave = deferred<Draft>();
    vi.mocked(bridge.save_draft).mockReturnValueOnce(pendingSave.promise);
    type("new local caption");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());

    host.drafts.delete("terminal-source");
    host.conversations = [{
      ...conversationWireDefaults,
      id: "canonical-conversation",
      name: "Canonical recipient",
      preview: "old caption",
      unread: 0,
      messages: [{ id: "sent-message", revision: "1", sender: "self", body: "old caption", timestamp: "now", attachments: [] }],
    }];
    await act(async () => hint?.());

    expect(message()).toHaveValue("new local caption");
    expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument();
    expect(document.querySelector("[data-header-title]")).not.toHaveTextContent("Canonical recipient");

    await act(async () => pendingSave.reject({ code: "not-found", message: "Draft no longer exists." }));
    await screen.findByRole("alert");
    expect(message()).toHaveValue("new local caption");
    expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument();
  });

  it("keeps local text until explicit recovery recreates a draft deleted elsewhere", async () => {
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    const originalSave = host.save;
    const replacementId = "replacement-aurora";
    host.save = (input) => {
      if (input.id !== "") return originalSave(input);
      const replacement = { id: replacementId, conversationId: "aurora", text: input.text, recipientIds: input.recipientIds, attachmentIds: input.attachmentIds, revision: "1" };
      host.drafts.set("aurora", replacement);
      return replacement;
    };
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    host.drafts.delete("aurora");
    type("local version");

    const failure = await screen.findByRole("alert");
    expect(failure).toHaveAttribute("data-draft-notice", "save-failed");
    const recover = within(failure).getByRole("button", { name: "Save as new draft" });
    expect(message()).toHaveValue("local version");
    expect(host.drafts.has("aurora")).toBe(false);
    fireEvent.click(recover);
    await waitFor(() => expect(message()).toHaveValue("local version"));
    await waitFor(() => expect(host.drafts.get("aurora")).toMatchObject({ id: replacementId, text: "local version", attachmentIds: [] }));
    expect(vi.mocked(bridge.save_draft)).toHaveBeenCalledWith(expect.objectContaining({ id: "", conversationId: "aurora", text: "local version" }));
  });

  it("requires explicit confirmation before discarding a deleted draft's local changes", async () => {
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    host.drafts.delete("aurora");
    type("local version");

    fireEvent.click(await screen.findByRole("button", { name: "Discard local changes" }));
    const confirmation = screen.getByRole("alertdialog", { name: "Discard local changes?" });
    expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
    fireEvent.keyDown(confirmation, { key: "Escape" });
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(message()).toHaveValue("local version");

    fireEvent.click(screen.getByRole("button", { name: "Discard local changes" }));
    fireEvent.click(screen.getByRole("button", { name: "Discard local changes" }));
    await waitFor(() => expect(document.querySelector("[data-draft-notice='save-failed']")).toBeNull());
    expect(bridge.discard_draft).not.toHaveBeenCalled();
    expect(host.drafts.has("aurora")).toBe(false);
  });

  it("reloads the conversation after a confirmed local discard so the composer leaves loading without an external event", async () => {
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    host.drafts.delete("aurora");
    type("local version");
    await waitFor(() => expect(document.querySelector("[data-draft-notice='save-failed']")).not.toBeNull());
    vi.mocked(bridge.save_draft).mockClear();
    vi.mocked(bridge.discard_draft).mockClear();
    vi.mocked(bridge.load_state).mockClear();

    fireEvent.click(await screen.findByRole("button", { name: "Discard local changes" }));
    fireEvent.click(screen.getByRole("button", { name: "Discard local changes" }));

    await waitFor(() => expect(vi.mocked(bridge.load_state).mock.calls.some(([id]) => id === "aurora")).toBe(true));
    await waitFor(() => expect(message().readOnly).toBe(false));
    expect(message().placeholder).not.toBe("Loading draft…");
    expect(bridge.save_draft).not.toHaveBeenCalled();
    expect(bridge.discard_draft).not.toHaveBeenCalled();
  });

  it("keeps local text and retries when the catch-up lookup returns a mismatched identity", async () => {
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, text: "other writer", revision: "2" });
    const mismatched = { ...host.load("aurora"), draft: { id: "draft-river", conversationId: "river", text: "wrong conversation", recipientIds: [], attachmentIds: [], revision: "2" } };
    vi.mocked(bridge.load_state).mockResolvedValueOnce(mismatched);
    type("local version");

    const failure = await screen.findByRole("alert");
    expect(failure).toHaveAttribute("data-draft-notice");
    expect(within(failure).getByRole("button", { name: "Retry" })).toBeEnabled();
    expect(message()).toHaveValue("local version");
    expect(host.drafts.get("aurora")).toMatchObject({ id: "draft-aurora", text: "other writer", revision: "2" });
    expect(host.drafts.has("river")).toBe(false);
  });

  it("keeps newer typing when a catch-up lookup resolves after the user types again", async () => {
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, text: "other writer", revision: "2" });
    const catchUpLookup = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(catchUpLookup.promise);
    type("local version");
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("aurora"));

    type("newer local version");
    await act(async () => catchUpLookup.resolve(host.load("aurora")));

    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("newer local version"));
    expect(message()).toHaveValue("newer local version");
  });

  it("surfaces a real save failure during a stale catch-up without losing local text or sending", async () => {
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "stored", recipientIds: [], attachmentIds: [], revision: "1" });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("stored"));
    await chooseGateway(SMS_ONLY);
    await waitFor(() => expect(host.drafts.get("aurora")?.simId).toBe("sim-1"));
    const routed = host.drafts.get("aurora")!;
    host.drafts.set("aurora", { ...routed, text: "other window", revision: String(Number(routed.revision) + 1) });
    vi.mocked(bridge.save_draft)
      .mockImplementationOnce(async (input) => host.save(input))
      .mockRejectedValueOnce({ code: "io", message: "Disk full." } satisfies HostError);
    type("mine");

    const failure = await screen.findByRole("alert");
    expect(failure).toHaveAttribute("data-draft-notice", "save-failed");
    expect(failure).toHaveTextContent("Error saving draft.");
    expect(within(failure).getByRole("button", { name: "Retry" })).toBeEnabled();
    expect(message()).toHaveValue("mine");
    expect(host.drafts.get("aurora")).toMatchObject({ text: "other window", simId: "sim-1" });

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(bridge.send_draft).not.toHaveBeenCalled();
    expect(message()).toHaveValue("mine");
  });

  it("retains dirty drafts across live state hints and adopts host changes once clean", async () => {
    const pending = deferred<Draft>();
    const save = vi
      .mocked(bridge.save_draft)
      .mockImplementationOnce(() => pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    type("keep local");
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "host text",
      recipientIds: [],
      attachmentIds: [],
      revision: "7",
    });
    await act(async () => hint?.());
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(2));
    expect(message()).toHaveValue("keep local");

    pending.resolve({
      id: "draft-aurora",
      conversationId: "aurora",
      text: "keep local",
      recipientIds: [],
      attachmentIds: [],
      revision: "8",
    });
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "keep local",
      recipientIds: [],
      attachmentIds: [],
      revision: "8",
    });
    await waitFor(() =>
      expect(screen.queryByRole("alert")).not.toBeInTheDocument(),
    );
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "edited in composer window",
      recipientIds: [],
      attachmentIds: [],
      revision: "9",
    });
    await act(async () => hint?.());
    await waitFor(() =>
      expect(message()).toHaveValue("edited in composer window"),
    );
  });

  it("keeps a draft whose save failed when a live hint arrives", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "io", message: "Disk full." };
    type("unsaved");
    await screen.findByRole("alert");
    await act(async () => hint?.());
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(2));
    expect(message()).toHaveValue("unsaved");
    expect(screen.getByRole("alert")).toBeInTheDocument();
  });

  it("acknowledges lifecycle collapse while a submitted send is pending", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("pending collapse");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("pending collapse"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await act(async () => lifecycle?.({ id: "collapse-pending", action: "collapse" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("collapse-pending", true));
    expect(screen.queryByText(/window stayed open|still sending/i)).not.toBeInTheDocument();
    expect(document.querySelector("[data-draft-notice='save-failed']")).toBeNull();
    await act(async () => pending.resolve());
    await waitFor(() => expect(host.sent).toHaveLength(1));
  });

  it("saves edits made during a pending send after lifecycle collapse", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("first message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("first message"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    type("next message");
    await act(async () => lifecycle?.({ id: "collapse-edits", action: "collapse" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("collapse-edits", true));
    await act(async () => pending.resolve());
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("next message"));
  });

  it("blocks collapse for an offscreen save failure while a send is pending", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("first message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("first message"));
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await screen.findByText("Hello from River");
    host.failSaves = { code: "io", message: "River disk full." };
    type("river unsaved");
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await act(async () => lifecycle?.({ id: "collapse-river-failure", action: "collapse" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("collapse-river-failure", false));
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("River");
    const failure = document.querySelector<HTMLElement>("[data-draft-notice='save-failed']")!;
    expect(within(failure).getByRole("button", { name: "Retry" })).toBeEnabled();
    await act(async () => pending.resolve());
  });

  it("waits for an accepted send before acknowledging lifecycle close", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("pending collapse");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("pending collapse"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await act(async () => lifecycle?.({ id: "collapse-during-send", action: "close" }));
    expect(bridge.acknowledge_lifecycle).not.toHaveBeenCalled();
    await act(async () => pending.resolve());
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("collapse-during-send", true));
    expect(screen.queryByText(/window stayed open/)).not.toBeInTheDocument();
    expect(document.querySelector("[data-draft-notice='save-failed']")).toBeNull();
  });

  it("acknowledges lifecycle close before the post-send refresh finishes", async () => {
    const pending = deferred<void>();
    const refresh = deferred<DesktopSnapshot>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("refresh after collapse");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("refresh after collapse"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await act(async () => lifecycle?.({ id: "collapse-before-refresh", action: "close" }));
    vi.mocked(bridge.load_state).mockReturnValueOnce(refresh.promise);
    await act(async () => pending.resolve());
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("collapse-before-refresh", true));
    await act(async () => refresh.resolve(host.load("aurora")));
  });

  it.each(["draft-send-unconfirmed", "draft-earlier-send-unconfirmed"])("keeps Lock blocked with uncertain feedback for %s", async (code) => {
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    const lock = vi.fn().mockResolvedValue(undefined);
    onTestFinished(() => { delete bridge.lock_sync; });
    bridge.lock_sync = function() { return lock(); };
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    const snapshot = host.load();
    vi.mocked(bridge.load_state).mockResolvedValue({ ...snapshot, mode: "browser", desktop: undefined });
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("lock during uncertain send");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("lock during uncertain send"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Lock now" }));
    await act(async () => pending.reject({ code }));
    await waitFor(() => expect(document.getElementById("app-notice-banner")).toHaveTextContent(/may have been submitted/i));
    expect(document.getElementById("app-notice-banner")).not.toHaveTextContent(/not sent|send again|retry/i);
    expect(lock).not.toHaveBeenCalled();
  });

  it("shows the lock copy when lock waits on a send that is still running", async () => {
    const pending = deferred<void>();
    const lock = vi.fn().mockResolvedValue(undefined);
    onTestFinished(() => { delete bridge.lock_sync; });
    bridge.lock_sync = function() { return lock(); };
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    const snapshot = host.load();
    vi.mocked(bridge.load_state).mockResolvedValue({ ...snapshot, mode: "browser", desktop: undefined });
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("lock during send");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("lock during send"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await useFakeTimersAfterJsdomFrame({ shouldAdvanceTime: true, toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      fireEvent.click(screen.getByRole("button", { name: "Lock now" }));
      await act(async () => vi.advanceTimersByTimeAsync(6000));
      await waitFor(() => expect(screen.getByText("Not locked: your message is still sending. Try again once it finishes.")).toBeInTheDocument());
      expect(lock).not.toHaveBeenCalled();
      await act(async () => pending.resolve());
    } finally {
      cleanupAndRestoreRealTimers();
    }
  });

  it("keeps the composer open without a save error when a send is refused during close", async () => {
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("refused collapse");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("refused collapse"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await act(async () => lifecycle?.({ id: "refused-collapse", action: "close" }));
    await act(async () => pending.resolve({ accepted: false, status: "failed-before-submit", reason: "Carrier refused the message." }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("refused-collapse", false, "send"));
    expect(await screen.findByText("Not sent: Carrier refused the message.")).toBeInTheDocument();
    expect(message()).toHaveValue("refused collapse");
    expect(screen.queryByText(/window stayed open/)).not.toBeInTheDocument();
    expect(document.querySelector("[data-draft-notice='save-failed']")).toBeNull();
  });

  it("keeps the window open when close reaches the send wait bound", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("slow collapse");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("slow collapse"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    await useFakeTimersAfterJsdomFrame({ shouldAdvanceTime: true, toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      await act(async () => lifecycle?.({ id: "slow-collapse", action: "close" }));
      await act(async () => vi.advanceTimersByTimeAsync(6000));
      await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("slow-collapse", false, "send"));
      expect(screen.getByText(/Your message is still sending/)).toBeInTheDocument();
      expect(document.querySelector("[data-draft-notice='save-failed']")).toBeNull();
      await act(async () => pending.resolve());
    } finally {
      cleanupAndRestoreRealTimers();
    }
  });

  it("collapses a head panel while the submitted send is pending", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.send_draft).mockImplementationOnce(async input => { await pending.promise; return host.send(input); });
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [], gatewayId: SMS_ONLY.id, simId: SMS_ONLY.simId, revision: "1" });
    openComposerWindow("aurora", true);
    render(<App />);
    await screen.findByRole("banner", { name: "Floating conversation with Aurora" });
    type("head collapse");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("head collapse"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: "Collapse to bubble" }));
    await waitFor(() => expect(bridge.close_composer).toHaveBeenCalledOnce());
    await act(async () => pending.resolve());
  });

  it("shows composer send feedback only in the conversation that produced it", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    await waitFor(() => expect(host.drafts.get("aurora")?.simId).toBe("sim-1"));
    type("reply to Aurora");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("reply to Aurora"));

    vi.mocked(bridge.send_draft).mockResolvedValueOnce({ accepted: false, status: "failed-before-submit", reason: "Carrier refused the message." });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const feedback = await screen.findByText("Not sent: Carrier refused the message.");
    const notice = feedback.closest("[data-draft-notice]") as HTMLElement;
    expect(notice).toHaveAttribute("data-draft-notice", "send-failed");
    expect(notice).toHaveAttribute("role", "alert");
    expect(document.getElementById("composer-area")).toContainElement(notice);
    expect(document.getElementById("app-notice-banner")?.textContent ?? "").not.toContain("Carrier refused the message.");

    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await screen.findByText("Hello from River");
    expect(screen.queryByText(/Carrier refused the message\./)).not.toBeInTheDocument();
    expect(document.querySelector("[data-draft-notice='send-failed']")).toBeNull();
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
  });

  it.each(["draft-send-unconfirmed", "draft-review-required", "draft-revision-not-head"])("keeps the selected conversation after a late %s refusal", async (code) => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("late refusal");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("late refusal"));
    const sendResult = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(sendResult.promise);
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    const riverLoad = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(riverLoad.promise);
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river", undefined, { conversationOnly: true }));
    await act(async () => sendResult.reject({ code }));
    await act(async () => riverLoad.resolve(host.load("river")));
    expect(await screen.findByText("Hello from River")).toBeInTheDocument();
  });

  it("keeps an unconfirmed send without claiming it was not sent or prompting resend", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("uncertain message");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("uncertain message"));
    const originalRevision = host.drafts.get("aurora")?.revision;
    const loadsBefore = vi.mocked(bridge.load_state).mock.calls.length;
    const routeState = document.getElementById("gateway-selector")?.getAttribute("data-route-state");
    expect(routeState).toBeTruthy();
    vi.mocked(bridge.send_draft).mockRejectedValueOnce({ code: "draft-send-unconfirmed", message: "unknown" });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(message()).toHaveValue("uncertain message"));
    const notice = await screen.findByText(/may have been submitted/i);
    expect(notice.closest("[data-draft-notice]")).toHaveAttribute("data-draft-notice", "send-unconfirmed");
    expect(notice.closest("[data-draft-notice]")).toHaveAttribute("role", "alert");
    expect(notice.closest("[data-draft-notice]")).not.toHaveTextContent(/not sent|send again|retry/i);
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(vi.mocked(bridge.load_state).mock.calls.length).toBeGreaterThan(loadsBefore));
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("uncertain message"));
    expect(host.drafts.get("aurora")?.revision).toBe(originalRevision);
    expect(document.getElementById("gateway-selector")?.getAttribute("data-route-state")).toBe(routeState);
    host.conversations[0].messages.push({ id: "unrelated-send", revision: "1", sender: "self", body: "unrelated outgoing", timestamp: "now", attachments: [] });
    await act(async () => hint?.());
    await screen.findByText("unrelated outgoing");
    expect(screen.getByText(/may have been submitted/i)).toBeInTheDocument();
  });

  it("retries an unchanged unconfirmed draft at its original revision", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("retry unchanged");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("retry unchanged"));
    vi.mocked(bridge.send_draft).mockRejectedValueOnce({ code: "draft-send-unconfirmed" });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await screen.findByText(/may have been submitted/i);
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    const first = vi.mocked(bridge.send_draft).mock.calls[0][0];
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(2));
    expect(vi.mocked(bridge.send_draft).mock.calls[1][0].expectedRevision).toBe(first.expectedRevision);
    await waitFor(() => expect(host.sent).toHaveLength(1));
  });

  it.each(["before", "after"])("preserves only post-click text and media when terminal recovery occurs %s the unconfirmed response", async (ordering) => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", {
      id: "draft-aurora", conversationId: "aurora", text: "original", recipientIds: [],
      attachmentIds: ["old-image"], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1",
      attachments: [{ id: "old-image", name: "old.png", mediaType: "image/png", byteSize: 10, state: "ready" }],
    });
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("original"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    type("new text");
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
    const input = vi.mocked(bridge.send_draft).mock.calls[0][0];
    const saveGate = deferred<void>();
    let clearRevision: string | undefined;
    vi.mocked(bridge.save_draft).mockImplementation(async (draft) => {
      if (ordering === "after" && host.drafts.get("aurora")?.revision === "1") await saveGate.promise;
      if (draft.expectedRevision === input.expectedRevision && clearRevision)
        throw { code: "draft-cleared-by-send", details: { currentRevision: clearRevision } };
      return host.save(draft);
    });
    if (ordering === "before") {
      clearRevision = host.send(input).revision;
      await act(async () => hint?.());
    }
    await act(async () => pending.reject({ code: "draft-send-unconfirmed" }));
    await screen.findByText(/may have been submitted/i);
    if (ordering === "after") {
      clearRevision = host.send(input).revision;
      await act(async () => hint?.());
      await act(async () => saveGate.resolve());
    }
    await waitFor(() => {
      expect(host.drafts.get("aurora")?.text).toBe("new text");
      expect(host.drafts.get("aurora")?.attachmentIds).toEqual(["file-1"]);
    });
    expect(message()).toHaveValue("new text");
    expect(host.sent).toHaveLength(1);
  });

  it("uses the host's prepared submission revision for the post-click successor", async () => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", {
      id: "draft-aurora", conversationId: "aurora", text: "original", recipientIds: [],
      attachmentIds: [], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1",
    });
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("original"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    type("successor");
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, revision: "2" });
    await act(async () => pending.reject({ code: "draft-send-unconfirmed", details: { submittedRevision: "2" } }));
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("successor"));
    expect(vi.mocked(bridge.save_draft).mock.calls.map(([draft]) => draft.expectedRevision)).toEqual(["2"]);
  });

  it("does not reuse old-scope messages in a redirected conflict recovery row", async () => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "original", recipientIds: [], attachmentIds: [], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1" });
    host.drafts.set("river", { id: "draft-river", conversationId: "river", text: "destination draft", recipientIds: [], attachmentIds: [], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1" });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(message()).toHaveValue("destination draft"));
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    await waitFor(() => expect(message()).toHaveValue("original"));
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    const saveGate = deferred<void>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
    vi.mocked(bridge.save_draft).mockImplementationOnce(async () => {
      await saveGate.promise;
      throw { code: "draft-moved", details: { conversationId: "river" } };
    });
    vi.mocked(bridge.load_state).mockImplementation(async (id) => {
      const state = host.load(id === "aurora" ? "river" : id);
      return { ...state, conversations: state.conversations.filter(item => item.id !== "aurora"), ...(id === "aurora" ? { requestedRedirect: { from: "aurora", to: "river" } } : {}) };
    });
    await act(async () => pending.reject({ code: "draft-send-unconfirmed" }));
    await act(async () => saveGate.resolve());
    await waitFor(() => expect(document.querySelector("[data-draft-error='send-clear-conflict']")).toBeInTheDocument());
    expect(screen.getByText("Hello from Aurora")).toBeInTheDocument();
    const incoming = host.load("river");
    incoming.sessionScopeId = "replacement-scope";
    incoming.conversations = incoming.conversations.filter(item => item.id !== "aurora");
    incoming.requestedRedirect = { from: "aurora", to: "river" };
    vi.mocked(bridge.load_state).mockResolvedValueOnce(incoming);
    await act(async () => hint?.());
    await waitFor(() => expect(screen.queryByText("Hello from Aurora")).not.toBeInTheDocument());
    expect(document.querySelector("[data-draft-error='send-clear-conflict']")).toBeInTheDocument();
  });

  it("keeps an attachment-only uncertain successor accessible across a redirected refresh until discarded", async () => {
    host.gateways = [MMS_SIM];
    host.conversations.push({ ...host.conversations[1], id: "third", name: "Third", messages: [{ ...host.conversations[1].messages[0], id: "m-third", body: "Hello from Third" }] });
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "original", recipientIds: [], attachmentIds: [], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1" });
    host.drafts.set("river", { id: "draft-river", conversationId: "river", text: "destination draft", recipientIds: [], attachmentIds: [], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1" });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(message()).toHaveValue("destination draft"));
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    await waitFor(() => expect(message()).toHaveValue("original"));
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    const saveGate = deferred<void>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
    vi.mocked(bridge.save_draft).mockImplementationOnce(async () => {
      await saveGate.promise;
      throw { code: "draft-moved", details: { conversationId: "river" } };
    });
    vi.mocked(bridge.load_state).mockImplementation(async (id) => {
      const state = host.load(id === "aurora" ? "river" : id);
      return { ...state, conversations: state.conversations.filter(item => item.id !== "aurora"), ...(id === "aurora" ? { requestedRedirect: { from: "aurora", to: "river" } } : {}) };
    });
    await act(async () => pending.reject({ code: "draft-send-unconfirmed" }));
    await act(async () => saveGate.resolve());
    await waitFor(() => expect(document.querySelector("[data-draft-error='send-clear-conflict']")).toBeInTheDocument());
    expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument();
    expect(document.querySelectorAll('[data-conversation-id="aurora"]')).toHaveLength(1);
    expect(host.drafts.get("river")?.text).toBe("destination draft");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    expect(vi.mocked(bridge.save_draft).mock.calls.every(([draft]) => draft.conversationId !== "river")).toBe(true);
    await act(async () => lifecycle?.({ id: "redirect-conflict", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("redirect-conflict", false));
    await act(async () => lifecycleFinished?.({ id: "redirect-conflict", ok: false }));
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: /^Third/ }));
    await screen.findByText("Hello from Third");
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("third", undefined, { conversationOnly: true }));
    await act(async () => lifecycle?.({ id: "redirect-offscreen", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("redirect-offscreen", false));
    await act(async () => lifecycleFinished?.({ id: "redirect-offscreen", ok: false }));
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: /^Third/ }));
    await screen.findByText("Hello from Third");
    const recoveryRow = document.querySelector<HTMLElement>('[data-conversation-id="aurora"]');
    expect(recoveryRow).toBeInTheDocument();
    fireEvent.click(recoveryRow!);
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
    expect(document.querySelector("[data-draft-error='send-clear-conflict']")).toBeInTheDocument();
    await act(async () => lifecycle?.({ id: "redirect-conflict-again", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("redirect-conflict-again", false));
    await act(async () => lifecycleFinished?.({ id: "redirect-conflict-again", ok: false }));
    fireEvent.click(screen.getByRole("button", { name: "Discard local changes" }));
    const confirmation = screen.getByRole("alertdialog", { name: "Discard local changes?" });
    fireEvent.click(within(confirmation).getByRole("button", { name: "Discard local changes" }));
    await waitFor(() => expect(message()).toHaveValue("destination draft"));
    expect(host.drafts.get("river")?.text).toBe("destination draft");
    expect(document.querySelector('[data-conversation-id="aurora"]')).not.toBeInTheDocument();
  });

  it("keeps a never-submitted draft and new edits together when an earlier send is unresolved", async () => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", {
      id: "draft-aurora", conversationId: "aurora", text: "current draft", recipientIds: [],
      attachmentIds: ["old-image"], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1",
      attachments: [{ id: "old-image", name: "old.png", mediaType: "image/png", byteSize: 10, state: "ready" }],
    });
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("current draft"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    type("new text");
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
    await act(async () => pending.reject({ code: "draft-earlier-send-unconfirmed" }));
    const notice = await screen.findByText(/earlier.*may have been submitted/i);
    expect(notice.closest("[data-draft-notice]")).not.toHaveTextContent(/not sent/i);
    await waitFor(() => {
      expect(host.drafts.get("aurora")?.text).toBe("current draft\nnew text");
      expect(host.drafts.get("aurora")?.attachmentIds).toEqual(["old-image", "file-1"]);
    });
    expect(host.sent).toHaveLength(0);
  });

  it("keeps an attachment-only successor visible when a proven clear loses a subsequent CAS", async () => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", {
      id: "draft-aurora", conversationId: "aurora", text: "original", recipientIds: [],
      attachmentIds: ["old-image"], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1",
      attachments: [{ id: "old-image", name: "old.png", mediaType: "image/png", byteSize: 10, state: "ready" }],
    });
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("original"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
    const input = vi.mocked(bridge.send_draft).mock.calls[0][0];
    const cleared = host.send(input);
    const remote = { ...host.drafts.get("aurora")!, text: "remote", attachmentIds: ["old-image"], revision: "3" };
    vi.mocked(bridge.save_draft).mockImplementation(async (draft) => {
      if (draft.expectedRevision === "1") {
        host.drafts.set("aurora", remote);
        throw { code: "draft-cleared-by-send", details: { currentRevision: cleared.revision } };
      }
      return host.save(draft);
    });
    await act(async () => pending.reject({ code: "draft-send-unconfirmed" }));
    await waitFor(() => expect(document.querySelector("[data-draft-notice='save-failed']")).toBeInTheDocument());
    expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument();
    expect(message()).toHaveValue("");
    expect(host.drafts.get("aurora")).toMatchObject({ text: "remote", attachmentIds: ["old-image"], revision: "3" });
    await act(async () => lifecycle?.({ id: "conflict-close", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("conflict-close", false));
    await act(async () => lifecycleFinished?.({ id: "conflict-close", ok: false }));
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
    const saves = vi.mocked(bridge.save_draft).mock.calls.length;
    fireEvent.click(screen.getByRole("button", { name: "Discard local changes" }));
    expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument();
    const confirmation = screen.getByRole("alertdialog", { name: "Discard local changes?" });
    fireEvent.click(within(confirmation).getByRole("button", { name: "Discard local changes" }));
    await waitFor(() => expect(message()).toHaveValue("remote"));
    expect(document.querySelector('[data-attachment-id="file-1"]')).not.toBeInTheDocument();
    expect(host.drafts.get("aurora")).toMatchObject({ text: "remote", attachmentIds: ["old-image"], revision: "3" });
    expect(bridge.save_draft).toHaveBeenCalledTimes(saves);
    expect(bridge.discard_draft).not.toHaveBeenCalled();
  });

  it("does not treat an ordinary concurrent structural edit as a send clear", async () => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", {
      id: "draft-aurora", conversationId: "aurora", text: "original", recipientIds: [],
      attachmentIds: ["old-image"], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1",
      attachments: [{ id: "old-image", name: "old.png", mediaType: "image/png", byteSize: 10, state: "ready" }],
    });
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("original"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    type("successor");
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, text: "remote", attachmentIds: [], revision: "2" });
    await act(async () => pending.reject({ code: "draft-send-unconfirmed" }));
    await waitFor(() => expect(document.querySelector("[data-draft-error='send-clear-conflict']")).toBeInTheDocument());
    expect(message()).toHaveValue("successor");
    expect(host.drafts.get("aurora")?.text).toBe("remote");
    expect(host.drafts.get("aurora")?.revision).toBe("2");
  });

  it.each(["text", "attachment"])("retries the original revision after post-click %s is reverted", async (kind) => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", {
      id: "draft-aurora", conversationId: "aurora", text: "original", recipientIds: [],
      attachmentIds: [], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1",
    });
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("original"));
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    if (kind === "text") {
      type("temporary");
      type("");
    } else {
      fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
      await waitFor(() => expect(document.querySelector('[data-attachment-id="file-1"]')).toBeInTheDocument());
      fireEvent.click(screen.getByRole("button", { name: "Remove file.png" }));
    }
    await act(async () => pending.reject({ code: "draft-send-unconfirmed" }));
    await screen.findByText(/may have been submitted/i);
    expect(message()).toHaveValue("original");
    expect(host.drafts.get("aurora")?.revision).toBe("1");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(2));
    expect(vi.mocked(bridge.send_draft).mock.calls[1][0].expectedRevision).toBe("1");
  });

  it.each(["before", "after"])("clears an untouched draft when terminal recovery arrives %s the unconfirmed response", async (ordering) => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("recover terminal");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("recover terminal"));
    const pending = deferred<Awaited<ReturnType<typeof bridge.send_draft>>>();
    vi.mocked(bridge.send_draft).mockReturnValueOnce(pending.promise);
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    const input = vi.mocked(bridge.send_draft).mock.calls[0][0];
    if (ordering === "before") {
      host.send(input);
      await act(async () => hint?.());
    }
    await act(async () => pending.reject({ code: "draft-send-unconfirmed" }));
    await screen.findByText(/may have been submitted/i);
    if (ordering === "after") {
      expect(message()).toHaveValue("recover terminal");
      host.send(input);
      await act(async () => hint?.());
    }
    await waitFor(() => expect(message()).toHaveValue(""));
    expect(host.sent).toHaveLength(1);
    expect(host.drafts.get("aurora")?.text).toBe("");
  });

  it.each([
    ["draft-syncing", /still syncing/i],
    ["draft-not-synced", /still syncing/i],
    ["draft-sync-media-pending", /attachments are still syncing/i],
    ["draft-sync-offline", /reconnect to check/i],
    ["draft-review-required", /check the latest draft/i],
    ["draft-revision-not-head", /check the latest draft/i],
    ["draft-sync-rejected", /server rejected/i],
  ])("preserves the draft on %s", async (code, expected) => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("keep this draft");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("keep this draft"));
    const loadsBefore = vi.mocked(bridge.load_state).mock.calls.length;
    const routeState = document.getElementById("gateway-selector")?.getAttribute("data-route-state");
    expect(routeState).toBeTruthy();
    vi.mocked(bridge.send_draft).mockRejectedValueOnce({ code, message: "host detail" });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const notice = await screen.findByText(expected);
    expect(notice.closest("[data-draft-notice]")).toHaveTextContent(/not sent/i);
    expect(message()).toHaveValue("keep this draft");
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("keep this draft"));
    if (code === "draft-review-required" || code === "draft-revision-not-head")
      await waitFor(() => expect(vi.mocked(bridge.load_state).mock.calls.length).toBeGreaterThan(loadsBefore));
    expect(document.getElementById("gateway-selector")?.getAttribute("data-route-state")).toBe(routeState);
  });

  it("offers the existing conflict review when a conflict arrives after a review-required send", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("local draft");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("local draft"));
    const loadsBefore = vi.mocked(bridge.load_state).mock.calls.length;
    const refreshResult = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(refreshResult.promise);
    vi.mocked(bridge.send_draft).mockRejectedValueOnce({ code: "draft-review-required" });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await screen.findByText(/check the latest draft/i);
    await waitFor(() => expect(vi.mocked(bridge.load_state).mock.calls.length).toBeGreaterThan(loadsBefore));
    expect(screen.queryByRole("button", { name: "Review" })).not.toBeInTheDocument();
    const draft = host.drafts.get("aurora")!;
    const conflicted = { ...draft, sync: { state: "synced" as const, expiresAt: null, conflicts: [{ branchId: "other", text: "remote draft", recipientIds: [], attachmentIds: [] }], notice: null, sendRequiresConnection: false } };
    host.drafts.set("aurora", conflicted);
    await act(async () => refreshResult.resolve(host.load("aurora")));
    fireEvent.click(await screen.findByRole("button", { name: "Review" }));
    expect(await screen.findByRole("dialog")).toBeInTheDocument();
    vi.spyOn(bridge, "resolve_draft_conflict").mockResolvedValueOnce({ ...conflicted, sync: { ...conflicted.sync, conflicts: [] } });
    fireEvent.click(screen.getByRole("radio", { name: /This device/ }));
    fireEvent.click(screen.getByRole("button", { name: "Use selected version" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.queryByText(/check the latest draft/i)).not.toBeInTheDocument();
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
  });

  it("retains the selected attachment after an unconfirmed send", async () => {
    host.gateways = [MMS_SIM];
    host.drafts.set("aurora", {
      id: "draft-aurora", conversationId: "aurora", text: "with attachment", recipientIds: [],
      attachmentIds: ["image-one"], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1",
      attachments: [{ id: "image-one", name: "one.png", mediaType: "image/png", byteSize: 10, state: "ready" }],
    });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(message()).toHaveValue("with attachment"));
    expect(document.querySelector('[data-attachment-id="image-one"]')).toBeInTheDocument();
    vi.mocked(bridge.send_draft).mockRejectedValueOnce({ code: "draft-send-unconfirmed" });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await screen.findByText(/may have been submitted/i);
    expect(message()).toHaveValue("with attachment");
    expect(document.querySelector('[data-attachment-id="image-one"]')).toBeInTheDocument();
    await waitFor(() => expect(host.drafts.get("aurora")?.attachmentIds).toContain("image-one"));
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);
  });

  it("restores a send superseded by a refresh so typing persists and close is not held", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("restore after refresh");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("restore after refresh"));
    rejectSendAsMovedToRiver();
    const lookup = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValueOnce(lookup.promise);

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river"));
    await act(async () => hint?.());
    await act(async () => lookup.resolve(host.load("river")));

    await waitFor(() => expect(message()).toHaveValue("restore after refresh"));
    type("restore after refresh\ntyped after refresh");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("restore after refresh\ntyped after refresh"));
    await act(async () => lifecycle?.({ id: "close-after-superseded-send", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("close-after-superseded-send", true));
  });

  it("finishes bootstrap and applies remote events after a state hint during listener readiness", async () => {
    const ready = deferred<void>();
    const draftBridge = bridge as typeof bridge & { subscribe_drafts(listener: (draft: Draft) => void): (() => void) & { ready?: Promise<void> } };
    vi.mocked(draftBridge.subscribe_drafts).mockImplementation(listener => {
      draftHint = listener;
      return Object.assign(vi.fn(), { ready: ready.promise });
    });
    render(<App />);

    await act(async () => hint?.());
    await act(async () => ready.resolve());
    await screen.findByText("Hello from Aurora");
    const remote = { id: "draft-aurora", conversationId: "aurora", text: "ready remote", recipientIds: [], attachmentIds: [], revision: "5" };
    host.drafts.set("aurora", remote);
    await act(async () => draftHint?.(remote));

    await waitFor(() => expect(message()).toHaveValue("ready remote"));
    expect(document.getElementById("desktop-loading-state")).not.toBeInTheDocument();
  });

  it("does not reuse a consumed startup hint when a later draft subscription fails", async () => {
    const startup = deferred<void>();
    const reinstall = deferred<void>();
    const draftBridge = bridge as typeof bridge & { subscribe_drafts(listener: (draft: Draft) => void): (() => void) & { ready?: Promise<void> } };
    vi.mocked(draftBridge.subscribe_drafts)
      .mockImplementationOnce(() => Object.assign(vi.fn(), { ready: startup.promise }))
      .mockImplementationOnce(() => Object.assign(vi.fn(), { ready: reinstall.promise }));
    render(<App />);
    await act(async () => hint?.());
    await act(async () => startup.resolve());
    await screen.findByText("Hello from Aurora");
    const next = host.load("aurora");
    next.connection = { ...next.connection, origin: "https://another.example" };
    vi.mocked(bridge.load_state).mockResolvedValueOnce(next);
    await act(async () => hint?.());
    await waitFor(() => expect(draftBridge.subscribe_drafts).toHaveBeenCalledTimes(2));
    const reads = vi.mocked(bridge.load_state).mock.calls.length;
    await act(async () => reinstall.reject(new Error("listener unavailable")));
    expect(bridge.load_state).toHaveBeenCalledTimes(reads);
  });

  it("P3 binds remote draft events after retrying an initial refresh failure", async () => {
    vi.mocked(bridge.load_state).mockRejectedValueOnce(new Error("Initial state unavailable"));
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Retry refresh" }));
    await screen.findByText("Hello from Aurora");
    const remote = { id: "draft-aurora", conversationId: "aurora", text: "retried remote", recipientIds: [], attachmentIds: [], revision: "5" };
    host.drafts.set("aurora", remote);
    await act(async () => draftHint?.(remote));

    await waitFor(() => expect(message()).toHaveValue("retried remote"));
  });

  it("P4 clears stale-send feedback on edit and successful send while retaining the unsent text copy", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("local before stale send");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("local before stale send"));
    host.drafts.set("aurora", { ...host.drafts.get("aurora")!, text: "remote changed", revision: "99" });

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const stale = await screen.findByRole("alert");
    expect(stale).toHaveAttribute("data-draft-notice", "stale-send");
    expect(within(stale).getByRole("button", { name: "Copy text of retained draft" })).toBeEnabled();
    type("remote changed and edited");
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(host.sent).toHaveLength(1));
    expect(document.querySelector("[data-draft-notice='stale-send']")).toBeNull();
  });

  it("P5 applies the explicit latest Undo to D, never obsolete A", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    type("A");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("A"));
    const a = host.drafts.get("aurora")!;
    const b = { ...a, text: "B", revision: String(Number(a.revision) + 1) };
    host.drafts.set("aurora", b);
    await act(async () => draftHint?.(b));
    await waitFor(() => expect(message()).toHaveValue("B"));
    type("C");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("C"));
    const c = host.drafts.get("aurora")!;
    host.drafts.set("aurora", { ...c, text: "D", revision: String(Number(c.revision) + 1) });
    type("E");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("E"));

    const undo = screen.queryByRole("button", { name: "Undo" });
    expect(message()).toHaveValue("E");
    if (undo) {
      fireEvent.click(undo);
      await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("D"));
      expect(message()).toHaveValue("D");
    } else {
      expect(host.drafts.get("aurora")?.text).toBe("E");
    }
    expect(message()).not.toHaveValue("A");
  });

  it("P14 surfaces Retry when draft listener readiness rejects after an early state hint", async () => {
    const ready = deferred<void>();
    const draftBridge = bridge as typeof bridge & { subscribe_drafts(listener: (draft: Draft) => void): (() => void) & { ready?: Promise<void> } };
    vi.mocked(draftBridge.subscribe_drafts).mockImplementation(() => Object.assign(vi.fn(), { ready: ready.promise }));
    render(<App />);

    await act(async () => hint?.());
    await act(async () => ready.reject(new Error("listener unavailable")));

    const retry = await screen.findByRole("button", { name: "Retry" });
    expect(document.getElementById("desktop-loading-state")).not.toBeInTheDocument();
    expect(screen.getByText(/Draft updates unavailable/)).toBeInTheDocument();
    fireEvent.click(retry);
  });

  it("P15 drains two clean review outcomes before acknowledging lifecycle close", async () => {
    let liveStore: DraftStore | undefined;
    const adopt = DraftStore.prototype.adopt;
    vi.spyOn(DraftStore.prototype, "adopt").mockImplementation(function captureStore(this: DraftStore, ...args: Parameters<typeof adopt>) {
      liveStore = this;
      return adopt.apply(this, args);
    });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    if (!liveStore) throw new Error("Draft store was not initialized.");

    for (const key of ["aurora", "river"]) {
      const base = { id: `draft-${key}`, conversationId: key, text: `base ${key}`, recipientIds: [], attachmentIds: [], revision: "1" };
      host.drafts.set(key, base);
      liveStore.adopt(key, base);
      host.drafts.set(key, { ...base, text: `host ${key}`, recipientIds: ["+18015550000"], revision: "2" });
      await liveStore.edit(key, { text: `local ${key}` });
    }

    await act(async () => lifecycle?.({ id: "two-clean-reviews", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("two-clean-reviews", true));
  });

  it("P16 selects the failed draft and Retry after lifecycle failure from Settings", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "io", message: "Disk full." };
    type("unsaved in settings");
    await screen.findByRole("button", { name: "Retry" });
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    await screen.findByRole("region", { name: "Settings" });

    await act(async () => lifecycle?.({ id: "settings-save-failure", action: "close" }));

    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("settings-save-failure", false));
    expect(screen.queryByRole("region", { name: "Settings" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeEnabled();
    expect(message()).toHaveValue("unsaved in settings");
  });

  it("acknowledges close after a clean structural remote review", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    type("A");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("A"));
    const stored = host.drafts.get("aurora")!;
    host.drafts.set("aurora", { ...stored, recipientIds: ["+18015550000"], revision: String(Number(stored.revision) + 1) });
    type("AB");
    await waitFor(() => expect(message()).toHaveValue("AB"));

    await act(async () => lifecycle?.({ id: "close-after-clean-review", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("close-after-clean-review", true));
  });

  it("keeps retained text actionable when clipboard support is unavailable", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("copy without clipboard");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("copy without clipboard"));
    rejectSendAsMovedToRiver();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const notice = (await screen.findByText("Draft added to your existing conversation with River.")).closest("[data-draft-notice]") as HTMLElement;
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
    onTestFinished(() => { delete (navigator as { clipboard?: unknown }).clipboard; });

    fireEvent.click(within(notice).getByRole("button", { name: "Copy text of retained draft" }));
    await waitFor(() => expect(within(notice).getByRole("button", { name: "Copy text of retained draft" })).toBeEnabled());
    expect(notice).toBeInTheDocument();
  });

  it("does not let an offscreen flush failure hide the failing draft or its retry", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await screen.findByText("Hello from River");
    host.failSaves = { code: "io", message: "River disk full." };
    type("river unsaved");
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    await screen.findByText("Hello from Aurora");

    await act(async () => lifecycle?.({ id: "close-with-river-failure", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("close-with-river-failure", false));
    expect(document.querySelector("[data-header-title]")).toHaveTextContent("River");
    const draftFailure = document.querySelector<HTMLElement>("[data-draft-notice='save-failed']")!;
    expect(draftFailure).toHaveTextContent("Error saving draft.");
    expect(within(draftFailure).getByRole("button", { name: "Retry" })).toBeEnabled();
  });

  it("keeps the active draft alert when another conversation emits a background notice", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "io", message: "Aurora disk full." };
    type("aurora unsaved");
    const activeAlert = await screen.findByRole("alert");
    expect(activeAlert).toHaveAttribute("data-draft-notice", "save-failed");
    const riverDraft = { id: "draft-river", conversationId: "river", text: "River updated elsewhere", recipientIds: [], attachmentIds: [], revision: "4" };
    host.drafts.set("river", riverDraft);

    await act(async () => draftHint?.(riverDraft));

    expect(screen.getByRole("alert")).toHaveAttribute("data-draft-notice", "save-failed");
    expect(message()).toHaveValue("aurora unsaved");
  });

  it("keeps same-device mirror updates quiet despite background River activity", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await screen.findByText("Hello from River");
    type("River local");
    await waitFor(() => expect(host.drafts.get("river")?.text).toBe("River local"));
    fireEvent.click(screen.getByRole("button", { name: /^Aurora/ }));
    await screen.findByText("Hello from Aurora");
    type("Aurora local");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("Aurora local"));
    const aurora = host.drafts.get("aurora")!;
    const firstRemote = { ...aurora, text: "Aurora remote", revision: String(Number(aurora.revision) + 1) };
    host.drafts.set("aurora", firstRemote);
    await act(async () => draftHint?.(firstRemote));
    expect(screen.queryByRole("button", { name: "Undo" })).not.toBeInTheDocument();

    const river = host.drafts.get("river")!;
    const riverRemote = { ...river, text: "River remote", revision: String(Number(river.revision) + 1) };
    host.drafts.set("river", riverRemote);
    await act(async () => draftHint?.(riverRemote));
    const secondRemote = { ...firstRemote, text: "Aurora remote again", revision: String(Number(firstRemote.revision) + 1) };
    host.drafts.set("aurora", secondRemote);
    await act(async () => draftHint?.(secondRemote));

    expect(screen.queryByRole("button", { name: "Undo" })).not.toBeInTheDocument();
  }, 10_000);

  it("P12 restores composer focus after fallback retained-text copy", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    type("local retained text");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("local retained text"));
    const local = host.drafts.get("aurora")!;
    const structuralRemote = { ...local, text: "remote structural", recipientIds: ["+18015550000"], revision: String(Number(local.revision) + 1) };
    host.drafts.set("aurora", structuralRemote);
    await useFakeTimersAfterJsdomFrame({ shouldAdvanceTime: true, toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      await act(async () => draftHint?.(structuralRemote));
      expect(screen.getByRole("button", { name: "Copy text of retained draft" })).toBeInTheDocument();
      await act(async () => { await vi.advanceTimersByTimeAsync(4_250); });
      await restoreRealTimers();

      const copy = await screen.findByRole("button", { name: "Copy text of retained draft" });
      const clipboard = stubClipboard();
      copy.focus();
      fireEvent.click(copy);

      await waitFor(() => expect(clipboard).toHaveBeenCalledWith("local retained text"));
      await waitFor(() => expect(message()).toHaveFocus());
    } finally {
      cleanupAndRestoreRealTimers();
    }
  }, 12_000);

  it("flushes typing that arrives during send preparation before native sends the stored row", async () => {
    const firstSave = deferred<Draft>();
    const save = vi.mocked(bridge.save_draft).mockImplementationOnce(() => firstSave.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await chooseGateway(SMS_ONLY);
    type("older text");
    await waitFor(() => expect(save).toHaveBeenCalledOnce());

    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    type("newer text");
    firstSave.resolve(host.save(save.mock.calls[0][0]));

    await waitFor(() => expect(host.sent).toHaveLength(1));
    expect(host.sent[0]?.text).toBe("newer text");
    expect(host.drafts.get("aurora")?.text).toBe("");
  });
});

describe("composer window", () => {
  it("places icon conversation tabs in the main conversation header", async () => {
    render(<App />);

    const tabs = await screen.findByRole("tablist", { name: "Conversation views" });
    expect(tabs.closest("#thread-pane-header")).toBeInTheDocument();
    expect(tabs.closest("#desktop-titlebar")).not.toBeInTheDocument();
    expect(document.querySelectorAll("#conversation-tabs")).toHaveLength(1);
    expect(screen.getByRole("tab", { name: "Messages" })).toHaveAttribute("aria-selected", "true");

    fireEvent.click(screen.getByRole("tab", { name: "Media" }));

    expect(screen.getByRole("tab", { name: "Media" })).toHaveAttribute("aria-selected", "true");
    expect(document.getElementById("tabpanel-media")).toBeInTheDocument();
  });

  it("hides the main header conversation tabs in settings", async () => {
    render(<App />);

    await screen.findByRole("tablist", { name: "Conversation views" });
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    expect(screen.queryByRole("tablist", { name: "Conversation views" })).not.toBeInTheDocument();
    expect(document.getElementById("thread-pane-header")).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Settings", level: 1 })).toBeInTheDocument();
  });

  it("toggles and persists contact books from the titlebar", async () => {
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Contacts" }));
    expect(document.getElementById("thread-pane-header")).not.toBeInTheDocument();
    const toggle = screen.getByRole("button", { name: "Toggle contact books" });
    expect(toggle).toHaveAttribute("aria-controls", "contacts-book-list");
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(document.getElementById("contacts-book-list")).toBeInTheDocument();
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(document.getElementById("contacts-book-list")).not.toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({ contactsBookCollapsed: true });
  });

  it("keeps the conversation toggle on compact contacts", async () => {
    vi.stubGlobal("matchMedia", vi.fn((query: string) => ({
      matches: query === "(max-width: 700px)",
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })));
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Contacts" }));
    expect(screen.getByRole("button", { name: "Toggle conversation list" })).toHaveAttribute("aria-controls", "thread-list");
  });

  it("omits conversation tabs when no conversation is open", async () => {
    vi.mocked(bridge.load_state).mockResolvedValue({
      ...await fixtureBridge.load_state(),
      activeConversationId: undefined,
    });
    render(<App />);

    await waitFor(() => expect(document.getElementById("thread-pane-header")).toBeInTheDocument());
    expect(screen.queryByRole("tablist", { name: "Conversation views" })).not.toBeInTheDocument();
    expect(document.getElementById("tabpanel-messages")).not.toHaveAttribute("role");
  });

  it("places icon conversation tabs in the head panel header and supports arrow navigation", async () => {
    openComposerWindow("aurora", true);
    render(<App />);

    const tabs = await screen.findByRole("tablist", { name: "Conversation views" });
    expect(tabs.closest("#head-panel-header")).toBeInTheDocument();

    const messagesTab = screen.getByRole("tab", { name: "Messages" });
    fireEvent.keyDown(messagesTab, { key: "ArrowRight" });
    expect(screen.getByRole("tab", { name: "Media" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tab", { name: "Media" })).toHaveFocus();
  });

  it("places icon conversation tabs in the composer titlebar", async () => {
    openComposerWindow("aurora");
    render(<App />);

    const tabs = await screen.findByRole("tablist", { name: "Conversation views" });
    expect(tabs.closest("#desktop-titlebar")).toBeInTheDocument();
    expect(document.querySelectorAll("#conversation-tabs")).toHaveLength(1);

    fireEvent.click(screen.getByRole("tab", { name: "Media" }));
    expect(screen.getByRole("tab", { name: "Media" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tab", { name: "Messages" })).toHaveAttribute("tabindex", "-1");
  });

  it("waits for the stored draft before mounting the composer editor", async () => {
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "stored before the composer mounted",
      recipientIds: [],
      attachmentIds: [],
      revision: "4",
    });
    const pending = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValue(pending.promise);
    openComposerWindow("aurora");
    render(<App />);
    expect(screen.queryByLabelText("Message")).not.toBeInTheDocument();
    expect(bridge.save_draft).not.toHaveBeenCalled();
    await act(async () => pending.resolve(host.load("aurora")));
    expect(await screen.findByLabelText("Message")).toHaveValue("stored before the composer mounted");
    expect(bridge.save_draft).not.toHaveBeenCalled();
  });

  it("bootstraps head chrome and converts in place without losing the draft", async () => {
    openComposerWindow("aurora", true);
    render(<App />);
    expect(await screen.findByRole("banner", { name: "Floating conversation with Aurora" })).toBeInTheDocument();
    type("preserve while converting");
    await waitFor(() => expect(host.drafts.get("aurora")?.text).toBe("preserve while converting"));
    host.head = { ...host.head, panel: false };
    await act(async () => hint?.());
    await waitFor(() => expect(document.getElementById("desktop-titlebar")).toBeInTheDocument());
    expect(message()).toHaveValue("preserve while converting");
  });
  it("shows the draft's selected route as a read-only head pill", async () => {
    host.gateways = [{ ...SMS_ONLY, availability: "delayed", lastSeenAgeSeconds: 120 }, { ...MMS_SIM, availability: "connected" }];
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "",
      recipientIds: [],
      attachmentIds: [],
      gatewayId: "gw-phone",
      simId: "sim-2",
      revision: "1",
    });
    openComposerWindow("aurora", true);
    render(<App />);

    const pill = await waitFor(() => {
      const element = document.getElementById("head-panel-route");
      if (!element) throw new Error("Missing head route pill");
      return element;
    });
    expect(pill).toHaveAttribute("title", "Phone: choose this phone and SIM in the main window.");
    expect(pill).toHaveAttribute("data-gateway-availability", "connected");
    expect(pill.querySelector("[data-head-route-sim]")).toHaveTextContent("SIM 2");
    expect(pill.querySelector("[data-head-route-sim]")).toHaveAttribute("data-route-badge", "sim");
    expect(pill.querySelector("[data-head-route-state]")).toHaveTextContent("Online");
    expect(pill.querySelector("[data-head-route-state]")).toHaveAttribute("data-route-badge", "status");
    expect(pill.querySelector("[data-head-route-state]")).toHaveAttribute("data-gateway-availability", "connected");
    expect(pill.querySelector("[aria-hidden]")).not.toBeInTheDocument();
    expect(document.getElementById("head-panel-route-description")).toHaveTextContent("Phone, SIM 2. Phone and SIM are selected in the main window.");
    expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
  });
  it("shows SIM badges only for phones with multiple SIM routes", async () => {
    const backupGateway = { ...SMS_ONLY, id: "gw-backup", name: "Backup phone" };
    host.gateways = [SMS_ONLY, backupGateway];
    render(<App />);

    const trigger = await screen.findByRole("combobox", { name: "Phone" });
    expect(trigger.querySelector('[data-route-badge="sim"]')).not.toBeInTheDocument();
    fireEvent.click(trigger);
    const options = await screen.findAllByRole("option");
    for (const gateway of host.gateways) {
      const option = options.find((candidate) => candidate.getAttribute("data-gateway-choice") === routeValue(gateway));
      expect(option).toBeDefined();
      expect(option?.querySelector('[data-route-badge="sim"]')).not.toBeInTheDocument();
    }

    cleanup();
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "",
      recipientIds: [],
      attachmentIds: [],
      gatewayId: backupGateway.id,
      simId: backupGateway.simId,
      revision: "1",
    });
    openComposerWindow("aurora", true);
    render(<App />);

    await waitFor(() => expect(document.getElementById("head-panel-route")).toHaveTextContent("Status unknown"));
    expect(document.querySelector("#head-panel-route [data-head-route-sim]")).not.toBeInTheDocument();
    expect(document.querySelector('#head-panel-route-section [role="status"]')).toHaveTextContent(`${backupGateway.name}, Status unknown`);

    cleanup();
    host.gateways = [SMS_ONLY, MMS_SIM];
    host.drafts.clear();
    openComposerWindow("aurora");
    render(<App />);
    fireEvent.click(await screen.findByRole("combobox", { name: "Phone" }));
    const multiOptions = await screen.findAllByRole("option");
    expect(multiOptions.find((option) => option.getAttribute("data-gateway-choice") === routeValue(SMS_ONLY))).toHaveTextContent("SIM 1");
    expect(multiOptions.find((option) => option.getAttribute("data-gateway-choice") === routeValue(MMS_SIM))).toHaveTextContent("SIM 2");

    cleanup();
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [], gatewayId: MMS_SIM.id, simId: MMS_SIM.simId, revision: "1" });
    openComposerWindow("aurora", true);
    render(<App />);
    await waitFor(() => expect(document.getElementById("head-panel-route")).toHaveTextContent("SIM 2"));
  });
  it("points no-route and stale head recovery to the main window", async () => {
    openComposerWindow("aurora", true);
    render(<App />);
    await waitFor(() => expect(document.getElementById("head-panel-route")).toHaveTextContent("No SIM chosen"));
    expect(document.getElementById("unavailable-hint")).toHaveTextContent("Choose a phone and SIM in the main window.");

    cleanup();
    host.gateways = [SMS_ONLY];
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "",
      recipientIds: [],
      attachmentIds: [],
      gatewayId: "gw-phone",
      simId: "sim-9",
      revision: "1",
    });
    render(<App />);
    await waitFor(() => expect(document.getElementById("head-panel-route")).toHaveTextContent("SIM unavailable"));
    expect(document.getElementById("unavailable-hint")).toHaveTextContent("The selected phone/SIM is no longer reported; choose another route in the main window.");

    cleanup();
    host.gateways = [];
    host.drafts.clear();
    render(<App />);
    await waitFor(() => expect(document.getElementById("head-panel-route")).toHaveTextContent("No phone"));
    expect(document.getElementById("unavailable-hint")).toHaveTextContent("No phone is configured.");
  });
  it("renders each supported head route state without a picker", async () => {
    const selectedDraft = (simId: string) => ({
      id: "draft-aurora",
      conversationId: "aurora",
      text: "",
      recipientIds: [],
      attachmentIds: [],
      gatewayId: "gw-phone",
      simId,
      revision: "1",
    });
    const cases: Array<{ gateways: GatewayView[]; draft?: Draft; label: string }> = [
      { gateways: [{ ...SMS_ONLY, availability: "connected" }], label: "Online" },
      { gateways: [{ ...SMS_ONLY, availability: "delayed", lastSeenAgeSeconds: 120 }], label: "Seen 2m ago" },
      { gateways: [{ ...SMS_ONLY, availability: "delayed" }], label: "Last seen" },
      { gateways: [{ ...SMS_ONLY, availability: "offline" }], label: "Not responding" },
      { gateways: [SMS_ONLY, MMS_SIM], label: "No SIM chosen" },
      { gateways: [], label: "No phone" },
      { gateways: [{ ...SMS_ONLY, availability: "no_sms_sim" }], label: "No SMS SIM" },
      { gateways: [{ ...SMS_ONLY, availability: "unknown" }], label: "Status unknown" },
      { gateways: [SMS_ONLY], draft: selectedDraft("sim-9"), label: "SIM unavailable" },
    ];

    for (const routeCase of cases) {
      cleanup();
      host.gateways = routeCase.gateways;
      host.drafts.clear();
      if (routeCase.draft) host.drafts.set("aurora", routeCase.draft);
      openComposerWindow("aurora", true);
      render(<App />);
      await waitFor(() => expect(document.getElementById("head-panel-route")).toHaveTextContent(routeCase.label));
      expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
    }
  });
  it("closes a head panel only after its draft flushes", async () => {
    openComposerWindow("aurora", true);
    render(<App />);
    await screen.findByRole("banner", { name: "Floating conversation with Aurora" });
    type("text to save");
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalled());
    const saveDraftCalls = vi.mocked(bridge.save_draft).mock.calls.length;
    const saveOrder = vi.mocked(bridge.save_draft).mock.invocationCallOrder[saveDraftCalls - 1];
    fireEvent.click(screen.getByRole("button", { name: "Close bubble" }));
    await waitFor(() => expect(bridge.close_head_panel).toHaveBeenCalledOnce());
    const closeOrder = vi.mocked(bridge.close_head_panel).mock.invocationCallOrder[0];
    expect(saveOrder).toBeLessThan(closeOrder);
    expect(bridge.close_composer).not.toHaveBeenCalled();
  });

  it("marks the close button busy until the native close finishes", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.close_head_panel).mockReturnValueOnce(pending.promise);
    openComposerWindow("aurora", true);
    render(<App />);
    const close = await screen.findByRole("button", { name: "Close bubble" });
    fireEvent.click(close);
    expect(await screen.findByRole("button", { name: "Closing…" })).toHaveAttribute("aria-busy", "true");
    pending.resolve();
    await waitFor(() => expect(screen.getByRole("button", { name: "Close bubble" })).toBeEnabled());
  });

  it("keeps a head panel open when its draft flush fails", async () => {
    openComposerWindow("aurora", true);
    render(<App />);
    await screen.findByRole("banner", { name: "Floating conversation with Aurora" });
    host.failSaves = { code: "io", message: "Disk full." };
    type("do not lose me");
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("button", { name: "Close bubble" }));
    expect(await screen.findByText(/window stayed open/)).toBeInTheDocument();
    expect(bridge.close_head_panel).not.toHaveBeenCalled();
    expect(screen.getByRole("banner", { name: "Floating conversation with Aurora" })).toBeInTheDocument();
  });

  it("collapses a head panel without closing its bubble, including on Escape", async () => {
    openComposerWindow("aurora", true);
    render(<App />);
    await screen.findByRole("banner", { name: "Floating conversation with Aurora" });
    fireEvent.click(screen.getByRole("button", { name: "Collapse to bubble" }));
    await waitFor(() => expect(bridge.close_composer).toHaveBeenCalledOnce());
    expect(bridge.close_head_panel).not.toHaveBeenCalled();
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(bridge.close_composer).toHaveBeenCalledTimes(2));
  });

  it("collapses a head panel on Escape without a route picker", async () => {
    openComposerWindow("aurora", true);
    render(<App />);
    await waitFor(() => expect(document.getElementById("head-panel-route")).toHaveTextContent("No SIM chosen"));
    expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
    fireEvent.keyDown(message(), { key: "Escape" });
    await waitFor(() => expect(bridge.close_composer).toHaveBeenCalledOnce());
  });

  it("uses and persists the separate head composer height", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ composerHeight: 128, headComposerHeight: 160 }));
    openComposerWindow("aurora", true);
    render(<App />);
    const grip = await screen.findByRole("separator", { name: "Resize composer" });
    expect(grip).toHaveAttribute("aria-valuenow", "160");
    fireEvent.keyDown(grip, { key: "ArrowDown" });
    await waitFor(() => {
      const layout = JSON.parse(localStorage.getItem("peppy.layout.v1")!);
      expect(layout.composerHeight).toBe(128);
      expect(layout.headComposerHeight).not.toBe(160);
    });
  });

  it("re-applies a saved head composer height when a standalone composer becomes a panel", async () => {
    // JSDOM reports zero layout heights, which would clamp every value to the minimum. Give only the
    // composer chrome realistic heights (a 96px area with a one-line textarea and a 36px toolbar,
    // inside an 800px pane); every other element stays zero so chrome measures 74px, not a sibling sum.
    const layoutHeights: Record<string, number> = {
      "conversation-pane": 800,
      "composer-area": 96,
      "composer-textarea": 22,
      "composer-toolbar": 36,
    };
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
      return layoutHeights[this.id] ?? 0;
    });
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ composerHeight: 128, headComposerHeight: 112 }));
    openComposerWindow("aurora");
    render(<App />);
    expect((await screen.findByRole("separator", { name: "Resize composer" }))).toHaveAttribute("aria-valuenow", "128");
    host.head = { ...host.head, panel: true };
    await act(async () => hint?.());
    await waitFor(() => expect(document.getElementById("head-panel-header")).toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("separator", { name: "Resize composer" })).toHaveAttribute("aria-valuenow", "112"));
    expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!).composerHeight).toBe(128);
  });
  it("loads the conversation named by the native URL and closes only after the draft is saved", async () => {
    openComposerWindow("aurora");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(bridge.load_state).toHaveBeenCalledWith("aurora");
    expect(screen.getByRole("banner")).toHaveAttribute(
      "data-tauri-drag-region",
    );
    expect(document.querySelector("#desktop-titlebar [data-connection-state=\"connected\"]")).toBeInTheDocument();
    expect(document.querySelector("#desktop-titlebar [data-disclosure]")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Server URL")).not.toBeInTheDocument();

    host.failSaves = { code: "io", message: "Disk full." };
    type("do not lose me");
    await screen.findByRole("alert");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(await screen.findByText(/window stayed open/)).toBeInTheDocument();
    fireEvent.click(screen.getAllByRole("button", { name: "Close composer" })[0]);
    await waitFor(() =>
      expect(
        vi.mocked(bridge.save_draft).mock.calls.length,
      ).toBeGreaterThanOrEqual(3),
    );
    expect(bridge.close_composer).not.toHaveBeenCalled();
    expect(message()).toHaveValue("do not lose me");

    host.failSaves = undefined;
    fireEvent.keyDown(window, { key: "Escape", isComposing: true });
    await Promise.resolve();
    expect(bridge.close_composer).not.toHaveBeenCalled();
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(bridge.close_composer).toHaveBeenCalledTimes(1));
    expect(host.drafts.get("aurora")?.text).toBe("do not lose me");
  });

  it("offers a recipient field for a host-created draft-only conversation", async () => {
    host.drafts.set("conv-tray", {
      id: "draft-tray",
      conversationId: "conv-tray",
      text: "",
      recipientIds: [],
      attachmentIds: [],
      revision: "0",
    });
    openComposerWindow("conv-tray");
    render(<App />);
    const recipients = await screen.findByLabelText("Recipients");
    fireEvent.change(recipients, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(recipients, { key: "Enter" });
    await waitFor(() =>
      expect(host.drafts.get("conv-tray")).toMatchObject({
        id: "draft-tray",
        recipientIds: ["+12025550100"],
        revision: "1",
      }),
    );
  });

  it("opens conversations in a window when that pop-out mode is selected", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ popoutMode: "window" }));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("header-popout-conversation")).toHaveAccessibleName("Open in new window");
    fireEvent.click(document.getElementById("header-popout-conversation")!);
    await waitFor(() => expect(bridge.open_composer).toHaveBeenCalledWith("aurora"));
    expect(bridge.popout_conversation).not.toHaveBeenCalled();
  });

  it("prefixes a window pop-out failure with Conversation window", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ popoutMode: "window" }));
    vi.mocked(bridge.open_composer).mockRejectedValue(new Error("Window blocked"));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(document.getElementById("header-popout-conversation")!);
    expect(await screen.findByText("Conversation window: Window blocked")).toBeInTheDocument();
  });
});

describe("native lifecycle requests", () => {
  it("acks clean actions and disposes its listener", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    for (const action of ["quit", "close", "collapse"] as const)
      await act(async () => lifecycle?.({ id: `request-${action}`, action }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledTimes(3));
    cleanup();
    expect(lifecycleDispose).toHaveBeenCalledOnce();
  });

  it("freezes edits after acknowledgement until the targeted lifecycle finishes", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await act(async () => lifecycle?.({ id: "request-switch", action: "close" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("request-switch", true));
    expect(document.getElementById("desktop-shell")).toHaveAttribute("inert");
    await act(async () => lifecycleFinished?.({ id: "other", ok: false }));
    expect(document.getElementById("desktop-shell")).toHaveAttribute("inert");
    await act(async () => lifecycleFinished?.({ id: "request-switch", ok: false }));
    expect(document.getElementById("desktop-shell")).not.toHaveAttribute("inert");
    cleanup();
    expect(lifecycleFinishedDispose).toHaveBeenCalledOnce();
  });

  it("attempts every dirty store and nacks when any save fails", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    host.failSaves = { code: "io", message: "Disk full." };
    type("unsaved aurora");
    await screen.findByRole("alert");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await screen.findByText("Hello from River");
    type("unsaved river");
    await waitFor(() => expect(message()).toHaveValue("unsaved river"));
    vi.mocked(bridge.save_draft).mockClear();
    await act(async () => lifecycle?.({ id: "request-quit", action: "quit" }));
    await waitFor(() => expect(bridge.acknowledge_lifecycle).toHaveBeenCalledWith("request-quit", false));
    expect(vi.mocked(bridge.save_draft).mock.calls.map(([input]) => input.conversationId)).toEqual(expect.arrayContaining(["aurora", "river"]));
  });
});

describe("gateway routes", () => {
  const storedDraft = (overrides: Partial<Draft> = {}): Draft => ({
    id: "draft-aurora",
    conversationId: "aurora",
    text: "MMS reply",
    recipientIds: [],
    attachmentIds: [],
    gatewayId: "gw-phone",
    simId: "sim-2",
    revision: "1",
    ...overrides,
  });

  it("queues Enter through an in-flight save without a save-blocker hint", async () => {
    const saving = deferred<Draft>();
    host.drafts.set("aurora", storedDraft({ text: "before save" }));
    vi.mocked(bridge.save_draft).mockReturnValueOnce(saving.promise);
    render(<App />);
    await screen.findByDisplayValue("before save");

    fireEvent.change(message(), { target: { value: "send after save" } });
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledOnce());

    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
    expect(document.getElementById("unavailable-hint")).toBeNull();
    fireEvent.keyDown(message(), { key: "Enter" });
    expect(bridge.send_draft).not.toHaveBeenCalled();

    saving.resolve(storedDraft({ text: "send after save", revision: "2" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledOnce());
  });

  it("requires a version-2-or-newer MMS route for text-only groups and keeps the draft", async () => {
    host.gateways = [{ ...MMS_SIM, mmsContentVersion: undefined }];
    host.drafts.set("aurora", storedDraft({ recipientIds: ["+15550001", "+15550002"] }));
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("MMS reply"));
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(screen.getByText(/needs MMS content version 2/)).toBeInTheDocument();
    expect(host.drafts.get("aurora")?.text).toBe("MMS reply");
  });

  it("accepts a newer MMS content version for a text-only group", async () => {
    host.gateways = [{ ...MMS_SIM, mmsContentVersion: 3 }];
    host.drafts.set("aurora", storedDraft({ recipientIds: ["+15550001", "+15550002"] }));
    render(<App />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
  });

  it("keeps text-only replies to an MMS conversation on an MMS route", async () => {
    host.gateways = [SMS_ONLY];
    host.conversations[0].messages[0].transport = "mms";
    host.drafts.set("aurora", storedDraft({ gatewayId: "gw-phone", simId: "sim-1" }));
    render(<App />);
    await waitFor(() => expect(screen.getByText(/does not support MMS attachments/)).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
  });

  it("does not promote a current SMS reply because of an older picture message", async () => {
    host.gateways = [SMS_ONLY];
    const conversation = host.conversations[0];
    conversation.messages[0].transport = "mms";
    conversation.messages.push({
      ...conversation.messages[0], id: "latest-sms", revision: "2",
      transport: "sms", body: "Back to text", attachments: [],
    });
    host.drafts.set("aurora", storedDraft({ gatewayId: "gw-phone", simId: "sim-1" }));
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("MMS reply"));
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  });

  it("sends group replies without an unavailable notice", async () => {
    host.gateways = [{ ...MMS_SIM }];
    host.conversations[0].participants = ["+15550001", "+15550002"];
    host.drafts.set("aurora", storedDraft());
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("MMS reply"));
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
    expect(screen.queryByText(/Replies unavailable/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalled());
  });

  it("removes a draft attachment through the CAS save path", async () => {
    host.drafts.set("aurora", storedDraft({ attachmentIds: ["file-1"] }));
    render(<App />);
    await screen.findByRole("button", { name: "Remove Attached file" });
    fireEvent.click(screen.getByRole("button", { name: "Remove Attached file" }));
    await waitFor(() => expect(host.drafts.get("aurora")?.attachmentIds).toEqual([]));
    expect(vi.mocked(bridge.save_draft).mock.calls.at(-1)?.[0]).toMatchObject({ attachmentIds: [] });
  });

  it("retries and saves the exact attachment ID without sending", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Retry download for photo.png" });
    fireEvent.click(screen.getByRole("button", { name: "Retry download for photo.png" }));
    fireEvent.click(screen.getByRole("button", { name: "Save photo.png" }));
    await waitFor(() => expect(bridge.retry_attachment).toHaveBeenCalledWith("photo-1"));
    expect(bridge.save_attachment).toHaveBeenCalledWith("photo-1");
    expect(bridge.send_draft).not.toHaveBeenCalled();
  });

  it("retries a pending PDF save without opening a media URL", async () => {
    host.conversations[0].messages[0].attachments[0] = { ...host.conversations[0].messages[0].attachments[0], id: "pending-pdf", name: "notes.pdf", mediaType: "application/pdf" };
    vi.mocked(bridge.save_attachment)
      .mockRejectedValueOnce({ code: "media-pending" })
      .mockResolvedValue(true);
    const mediaProbe = vi.spyOn(bridge, "open_media").mockRejectedValue({ code: "unsupported" });
    render(<App />);
    await screen.findByRole("button", { name: "Save notes.pdf" });

    fireEvent.click(screen.getByRole("button", { name: "Save notes.pdf" }));
    expect(await screen.findByTestId("app-notice-action")).toHaveTextContent("Downloading notes.pdf before saving.");
    await act(async () => hint?.());
    await waitFor(() => expect(bridge.save_attachment).toHaveBeenCalledTimes(2));

    expect(mediaProbe).not.toHaveBeenCalled();
    expect(bridge.save_attachment).toHaveBeenLastCalledWith("pending-pdf");
  });

  it("keeps PDI and RLO filename characters inside the pending-save notice", async () => {
    const name = "a\u2069\u202Etxt.exe";
    host.conversations[0].messages[0].attachments[0] = { ...host.conversations[0].messages[0].attachments[0], name };
    vi.mocked(bridge.save_attachment).mockRejectedValueOnce({ code: "media-pending" });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: `Save ${name}` }));

    const notice = await screen.findByTestId("app-notice-action");
    const isolatedName = notice.querySelector("bdi");
    expect(notice).toHaveTextContent(`Downloading ${name} before saving.`);
    expect(isolatedName?.textContent).toBe(name);
    expect(isolatedName).toHaveStyle({ display: "inline-block" });
    expect(notice.querySelector('[role="status"]')).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss action notice" }));
    expect(screen.queryByTestId("app-notice-action")).not.toBeInTheDocument();
  });

  it("processes overlapping pending-save hints once per attachment", async () => {
    const firstAttachment = host.conversations[0].messages[0].attachments[0];
    host.conversations[0].messages[0].attachments.push({ ...firstAttachment, id: "photo-2", name: "photo-two.png" });
    const resolveSave = deferred<boolean>();
    const rejectSecondSave = deferred<boolean>();
    vi.mocked(bridge.save_attachment)
      .mockRejectedValueOnce({ code: "media-pending" })
      .mockImplementationOnce(() => resolveSave.promise)
      .mockImplementationOnce(() => rejectSecondSave.promise)
      .mockResolvedValue(true);
    render(<App />);
    await screen.findByRole("button", { name: "Save photo.png" });

    fireEvent.click(screen.getByRole("button", { name: "Save photo.png" }));
    expect(await screen.findByTestId("app-notice-action")).toHaveTextContent("Downloading photo.png before saving.");
    await act(async () => hint?.());
    await waitFor(() => expect(bridge.save_attachment).toHaveBeenCalledTimes(2));
    await act(async () => {
      hint?.();
      hint?.();
    });
    fireEvent.click(screen.getByRole("button", { name: "Save photo-two.png" }));
    await act(async () => rejectSecondSave.reject({ code: "media-pending" }));
    await waitFor(() =>
      expect(screen.getByTestId("app-notice-action").querySelector("bdi")?.textContent).toBe("photo-two.png"),
    );
    expect(bridge.save_attachment).toHaveBeenCalledTimes(3);
    await act(async () => resolveSave.resolve(true));
    await waitFor(() => expect(bridge.save_attachment).toHaveBeenCalledTimes(4));
    expect(bridge.save_attachment).toHaveBeenLastCalledWith("photo-2");
  });

  it("stops pending attachment saves after unmount", async () => {
    vi.mocked(bridge.save_attachment).mockRejectedValueOnce({ code: "media-pending" });
    const rendered = render(<App />);
    await screen.findByRole("button", { name: "Save photo.png" });
    fireEvent.click(screen.getByRole("button", { name: "Save photo.png" }));
    expect(await screen.findByTestId("app-notice-action")).toHaveTextContent("Downloading photo.png before saving.");
    rendered.unmount();
    await act(async () => hint?.());
    expect(bridge.save_attachment).toHaveBeenCalledOnce();
  });

  it("blocks an MMS lower-bound estimate that already exceeds the reported limit", async () => {
    host.gateways = [{ ...MMS_SIM, mmsMaxBytes: 1, mmsLimitSource: "carrier" }];
    host.drafts.set("aurora", storedDraft({ attachmentIds: ["file-1"] }));
    render(<App />);
    await screen.findByText(/estimate exceeds/);
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
  });

  it("shows the 80% MMS warning and opens its help from the real tray header", async () => {
    const attachment = { id: "file-1", name: "file.png", mediaType: "image/png", byteSize: 245_760, state: "ready" as const };
    host.gateways = [{ ...MMS_SIM, mmsMaxBytes: 300 * 1024, mmsLimitSource: "carrier" }];
    host.drafts.set("aurora", storedDraft({ attachmentIds: [attachment.id], attachments: [attachment] }));
    render(<App />);

    const header = await screen.findByText(/KB of .*KB/);
    expect(header.parentElement).toHaveAttribute("data-mms-size-tone", "warning");
    fireEvent.click(screen.getByRole("button", { name: "About message size" }));
    expect(screen.getByRole("dialog", { name: "Message size" })).toHaveTextContent(/KB/);
  });

  it("keeps an oversized resizable image send enabled only on a version-4 route", async () => {
    const attachment = { id: "file-1", name: "file.png", mediaType: "image/png", byteSize: 2, state: "ready" as const };
    host.drafts.set("aurora", storedDraft({ attachmentIds: [attachment.id], attachments: [attachment] }));
    host.gateways = [{ ...MMS_SIM, mmsContentVersion: 3, mmsMaxBytes: 1 }];
    const rendered = render(<App />);

    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeDisabled());

    rendered.unmount();
    host.gateways = [{ ...MMS_SIM, mmsContentVersion: 4, mmsMaxBytes: 1 }];
    render(<App />);

    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
    expect(document.querySelector("[data-mms-size-tone]")).toHaveAttribute("data-mms-size-tone", "default");
  });

  it("keeps an oversized unresizable image as an error on a version-4 route", async () => {
    const attachment = { id: "file-1", name: "animated.gif", mediaType: "image/gif", byteSize: 3_000_000, state: "ready" as const };
    host.gateways = [{ ...MMS_SIM, mmsContentVersion: 4, mmsMaxBytes: 1 }];
    host.drafts.set("aurora", storedDraft({ attachmentIds: [attachment.id], attachments: [attachment] }));
    render(<App />);

    await screen.findByText("animated.gif");
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeDisabled());
    expect(document.querySelector("[data-mms-size-tone]")).toHaveAttribute("data-mms-size-tone", "error");
    fireEvent.click(screen.getByRole("button", { name: "About message size" }));
    expect(screen.getByRole("dialog", { name: "Message size" })).not.toHaveTextContent("Images are resized to fit");
  });

  it("shows the number of split MMS messages in the attachment header", async () => {
    const attachments = Array.from({ length: 4 }, (_, index) => ({
      id: `large-image-${index}`,
      name: `large-image-${index}.jpg`,
      mediaType: "image/jpeg",
      byteSize: 3_000_000,
      state: "ready" as const,
    }));
    host.gateways = [{ ...MMS_SIM, mmsContentVersion: 4, mmsMaxBytes: 300 * 1024 }];
    host.drafts.set("aurora", storedDraft({ attachmentIds: attachments.map(({ id }) => id), attachments }));
    render(<App />);

    await waitFor(() => expect(screen.getByText("Sends as 3 messages")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  });

  it("distinguishes two SIMs on one gateway device and blocks MMS on the SMS-only SIM", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("combobox", { name: "Phone" }));
    const choices = await screen.findAllByRole("option");
    const values = choices.map((option) => option.getAttribute("data-gateway-choice"));
    expect(new Set(values.filter(Boolean)).size).toBe(2);
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Phone" }), { key: "Escape" });

    fireEvent.click(screen.getByRole("button", { name: "Add attachment" }));
    await waitFor(() =>
      expect(host.drafts.get("aurora")?.attachmentIds).toEqual(["file-1"]),
    );
    await chooseGateway(SMS_ONLY);
    await waitFor(() =>
      expect(host.drafts.get("aurora")).toMatchObject({
        gatewayId: "gw-phone",
        simId: "sim-1",
      }),
    );
    expect(
      screen.getByText(/does not support MMS attachments/),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();

    await chooseGateway(MMS_SIM);
    await waitFor(() =>
      expect(host.drafts.get("aurora")).toMatchObject({
        gatewayId: "gw-phone",
        simId: "sim-2",
      }),
    );
    expect(document.getElementById("unavailable-hint")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() =>
      expect(bridge.send_draft).toHaveBeenCalledWith(
        expect.objectContaining({
          gatewayId: "gw-phone",
          simId: "sim-2",
          attachmentIds: ["file-1"],
        }),
      ),
    );
  });

  it("never reroutes a stored route that is no longer reported", async () => {
    host.gateways = [SMS_ONLY];
    host.drafts.set("aurora", {
      id: "draft-aurora",
      conversationId: "aurora",
      text: "hello",
      recipientIds: [],
      attachmentIds: [],
      gatewayId: "gw-phone",
      simId: "sim-9",
      revision: "2",
    });
    render(<App />);
    await waitFor(() => expect(message()).toHaveValue("hello"));
    const phone = screen.getByRole("combobox", { name: "Phone" });
    expect(phone.querySelector('[data-route-badge="device"]')).toHaveTextContent("Unavailable route");
    expect(phone.querySelector('[data-route-badge="sim"]')).toHaveTextContent("SIM sim-9");
    expect(
      screen.getByText(/no longer reported/),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.keyDown(message(), { key: "Enter" });
    await Promise.resolve();
    expect(bridge.send_draft).not.toHaveBeenCalled();
    expect(bridge.save_draft).not.toHaveBeenCalled();
  });

  it("blocks an offline route without discarding its draft", async () => {
    host.gateways = [{ ...SMS_ONLY, availability: "offline" }];
    host.drafts.set("aurora", storedDraft({ simId: "sim-1", text: "Keep this draft" }));
    render(<App />);

    await screen.findByDisplayValue("Keep this draft");
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(document.getElementById("gateway-presence-hint")).toHaveTextContent("isn't responding");
    expect(host.drafts.get("aurora")?.text).toBe("Keep this draft");
  });

  it("allows delayed and legacy SMS routes without verbose freshness warnings", async () => {
    host.gateways = [{ ...SMS_ONLY, availability: "delayed" }];
    host.drafts.set("aurora", storedDraft({ simId: "sim-1" }));
    render(<App />);
    expect(await screen.findByRole("button", { name: "Send" })).toBeEnabled();
    expect(document.getElementById("gateway-selector")).toHaveAttribute("data-route-state", "delayed");
    expect(document.getElementById("gateway-selector")).not.toHaveAttribute("aria-describedby");

    cleanup();
    host.gateways = [{ ...SMS_ONLY, availability: "unknown" }];
    render(<App />);
    expect(await screen.findByText(/Status unknown/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  });

  it("keeps an unsupported iPhone route visible but disabled", async () => {
    host.gateways = [{ ...SMS_ONLY, name: "My iPhone", availability: "unsupported_platform" }];
    host.drafts.set("aurora", storedDraft({ simId: SMS_ONLY.simId }));
    render(<App />);
    await screen.findByDisplayValue("MMS reply");
    const selector = document.getElementById("gateway-selector");
    expect(selector).toHaveAttribute("data-route-mode", "static");
    expect(selector?.querySelector('[data-route-badge="device"]')).toHaveTextContent("My iPhone");
    expect(selector?.querySelector('[data-route-badge="status"]')).toHaveTextContent("Can't send SMS");
    expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    expect(document.getElementById("composer-inline-status")).toHaveTextContent("Can't send SMS through Peppy on this iPhone");

    cleanup();
    host.gateways = [...host.gateways, { ...SMS_ONLY, id: "android", name: "Android" }];
    render(<App />);
    const trigger = await screen.findByRole("combobox", { name: "Phone" });
    expect(document.getElementById("gateway-selector")).toHaveAttribute("data-route-mode", "picker");
    fireEvent.click(trigger);
    const option = await screen.findByRole("option", { name: /My iPhone/, hidden: true });
    expect(option).toHaveAttribute("aria-disabled", "true");
    expect(option).toHaveAttribute("data-gateway-availability", "unsupported_platform");
    await act(async () => { fireEvent.click(option); });
    expect(bridge.save_draft).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
  });

  it("does not save or revise a draft when the selected route is chosen again", async () => {
    render(<App />);
    await screen.findByRole("combobox", { name: "Phone" });

    await chooseGateway(SMS_ONLY);
    await waitFor(() => expect(host.drafts.get("aurora")).toMatchObject({ simId: "sim-1" }));
    const revision = host.drafts.get("aurora")!.revision;
    const saves = vi.mocked(bridge.save_draft).mock.calls.length;

    await chooseGateway(SMS_ONLY);
    await act(async () => {});

    expect(host.drafts.get("aurora")?.revision).toBe(revision);
    expect(bridge.save_draft).toHaveBeenCalledTimes(saves);
  });

  it("does not create an empty draft when an implicit route is reselected", async () => {
    host.gateways = [SMS_ONLY];
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("gateway-selector")).toHaveAttribute("data-route-mode", "static");
    expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
    await act(async () => {});

    expect(bridge.save_draft).not.toHaveBeenCalled();
    expect(host.drafts.get("aurora")).toBeUndefined();
  });

  it("shows a single phone and status as static badges", async () => {
    host.gateways = [SMS_ONLY];
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const selector = document.getElementById("gateway-selector");
    expect(selector).toHaveAttribute("data-route-mode", "static");
    expect(selector?.querySelector('[data-route-badge="device"]')).toHaveTextContent(SMS_ONLY.name);
    expect(selector?.querySelector('[data-route-badge="status"]')).toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
  });

  it("hides the device in a single phone dual-SIM trigger but shows full options", async () => {
    host.gateways = [SMS_ONLY, MMS_SIM];
    host.drafts.set("aurora", storedDraft({ simId: SMS_ONLY.simId }));
    render(<App />);
    const trigger = await screen.findByRole("combobox", { name: "Phone" });
    expect(document.getElementById("gateway-selector")).toHaveAttribute("data-route-mode", "picker");
    expect(trigger.querySelector('[data-route-badge="device"]')).not.toBeInTheDocument();
    expect(trigger.querySelector('[data-route-hidden="device"].sr-only')).toHaveTextContent(SMS_ONLY.name);
    expect(trigger.querySelector('[data-route-badge="sim"]')).toHaveTextContent("SIM 1");
    expect(trigger.querySelector('[data-route-badge="status"]')).toBeInTheDocument();
    fireEvent.click(trigger);
    const options = await screen.findAllByRole("option");
    expect(options).toHaveLength(2);
    expect(options[0].querySelector('[data-route-badge="device"]')).toHaveTextContent(SMS_ONLY.name);
    expect(options[1]).toHaveTextContent("SIM 2");
  });

  it("shows two badges and switches between two phones", async () => {
    const backup = { ...SMS_ONLY, id: "backup", name: "Backup phone" };
    host.gateways = [SMS_ONLY, backup];
    host.drafts.set("aurora", storedDraft({ simId: SMS_ONLY.simId }));
    render(<App />);
    const trigger = await screen.findByRole("combobox", { name: "Phone" });
    expect(document.getElementById("gateway-selector")).toHaveAttribute("data-route-mode", "picker");
    expect(trigger.querySelectorAll("[data-route-badge]")).toHaveLength(2);
    expect(trigger.querySelector('[data-route-badge="device"]')).toHaveTextContent(SMS_ONLY.name);
    expect(trigger.querySelector('[data-route-badge="status"]')).toBeInTheDocument();
    await chooseGateway(backup);
    await waitFor(() => expect(host.drafts.get("aurora")?.gatewayId).toBe(backup.id));
  });

  it("hides simulated text in a multi-phone dual-SIM trigger but not its option", async () => {
    const simulated = { ...SMS_ONLY, simulated: true };
    host.gateways = [simulated, MMS_SIM, { ...SMS_ONLY, id: "backup", name: "Backup phone" }];
    host.drafts.set("aurora", storedDraft({ simId: SMS_ONLY.simId }));
    render(<App />);
    const trigger = await screen.findByRole("combobox", { name: "Phone" });
    expect(document.getElementById("gateway-selector")).toHaveAttribute("data-route-mode", "picker");
    expect(trigger.querySelectorAll("[data-route-badge]")).toHaveLength(3);
    for (const badge of ["device", "sim", "status"]) expect(trigger.querySelector(`[data-route-badge="${badge}"]`)).toBeInTheDocument();
    expect(trigger.querySelector('[data-route-hidden="simulated"].sr-only')).toHaveTextContent("Simulated");
    fireEvent.click(trigger);
    const option = (await screen.findAllByRole("option")).find((item) => item.getAttribute("data-gateway-choice") === routeValue(simulated));
    expect(option?.querySelector('[data-route-badge="simulated"]')).toHaveTextContent("Simulated");
  });

  it("shows no phone and its inline status without a picker", async () => {
    host.gateways = [];
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const selector = document.getElementById("gateway-selector");
    expect(selector).toHaveAttribute("data-route-mode", "static");
    expect(selector).toHaveAttribute("data-route-empty", "true");
    expect(selector).toHaveTextContent("No phone");
    expect(document.getElementById("composer-inline-status")).not.toBeEmptyDOMElement();
    expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
  });

  it("surfaces a single setting-up phone's refusal without a picker", async () => {
    host.gateways = [{ ...SMS_ONLY, availability: "setting_up", settingUp: true }];
    host.drafts.set("aurora", storedDraft({ simId: SMS_ONLY.simId }));
    render(<App />);
    await screen.findByDisplayValue("MMS reply");
    expect(document.getElementById("gateway-selector")).toHaveAttribute("data-route-mode", "static");
    expect(screen.queryByRole("combobox", { name: "Phone" })).not.toBeInTheDocument();
    expect(document.getElementById("composer-inline-status")).toHaveTextContent(/setting up/i);
    expect(document.getElementById("gateway-presence-hint")).toHaveTextContent(/setting up/i);
  });

});

describe("native update settings", () => {
  beforeEach(() => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    vi.spyOn(updateApi, "status").mockResolvedValue(UPDATE_STATUS_SERDE_FIXTURE);
    vi.spyOn(updateApi, "subscribe").mockReturnValue(() => undefined);
  });
  afterEach(() => {
    delete (window as Window & { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    vi.mocked(useUpdateDistribution).mockReset();
  });

  it("lists the Updates section for direct installs", async () => {
    vi.mocked(useUpdateDistribution).mockReturnValue("direct");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    await screen.findByRole("region", { name: "Settings" });

    expect(within(screen.getByRole("navigation", { name: "Settings categories" })).getByRole("link", { name: "Updates" })).toBeInTheDocument();
    expect(document.querySelector('[data-settings-section="updates"]')).toBeInTheDocument();
  });

  it("hides the Updates section and nav entry for App Store builds", async () => {
    vi.mocked(useUpdateDistribution).mockReturnValue("app_store");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    await screen.findByRole("region", { name: "Settings" });

    expect(within(screen.getByRole("navigation", { name: "Settings categories" })).queryByRole("link", { name: "Updates" })).not.toBeInTheDocument();
    expect(document.querySelector('[data-settings-section="updates"]')).not.toBeInTheDocument();
  });
});

describe("host state display", () => {
  it("hides OS window controls immediately for the browser host while native retains them", () => {
    const pending = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValue(pending.promise);
    const { rerender } = render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    expect(document.getElementById("window-controls")).not.toBeInTheDocument();
    rerender(<App />);
    expect(document.getElementById("window-controls")).toBeInTheDocument();
  });

  it("locks browser snapshots only after saving drafts through a receiver-bound host capability", async () => {
    const lock = vi.fn().mockResolvedValue(undefined);
    onTestFinished(() => { delete bridge.lock_sync; });
    bridge.lock_sync = function() {
      expect(this).toBe(bridge);
      return lock();
    };
    const snapshot = host.load();
    vi.mocked(bridge.load_state).mockResolvedValue({ ...snapshot, mode: "browser", desktop: undefined });
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByText("Hello from Aurora");
    fireEvent.change(message(), { target: { value: "save before locking" } });
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const lockButton = screen.getByRole("button", { name: "Lock now" });
    fireEvent.click(lockButton);
    await waitFor(() => expect(lock).toHaveBeenCalledOnce());
    expect(bridge.save_draft).toHaveBeenCalled();
    expect(vi.mocked(bridge.save_draft).mock.invocationCallOrder[0]).toBeLessThan(lock.mock.invocationCallOrder[0]);
  });

  it("shows the remembered unlock warning and refreshes after browser lock cleanup fails", async () => {
    const lock = vi.fn().mockRejectedValue({ code: "recovery-clear-failed", message: "Browser recovery could not be forgotten." });
    onTestFinished(() => { delete bridge.lock_sync; });
    bridge.lock_sync = function() { return lock(); };
    const snapshot = host.load();
    vi.mocked(bridge.load_state).mockResolvedValue({ ...snapshot, mode: "browser", desktop: undefined });
    const loadState = vi.mocked(bridge.load_state);
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Lock now" }));

    expect(await screen.findByText("Sync is locked, but this browser may still remember your Vault key phrase.")).toBeInTheDocument();
    await waitFor(() => expect(loadState).toHaveBeenCalledTimes(2));
  });

  it("omits native update settings from the browser host", async () => {
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(document.querySelector('[data-settings-section="updates"]')).not.toBeInTheDocument();
  });

  it("loads browser attachment storage only when the account settings view opens", async () => {
    const retentionBridge = bridge as typeof bridge & Required<Pick<typeof bridge, "attachment_retention_status">>;
    const storageStatus = vi.spyOn(retentionBridge, "attachment_retention_status").mockResolvedValue({
      kind: "available",
      scopeId: "browser-scope",
      status: {
        usedBytes: 20_000_000_000,
        limitBytes: 75_000_000_000,
        baseBytes: 50_000_000_000,
        packBytes: 25_000_000_000,
        protectedBytes: 0,
        removedBytes: 0,
        cleanupState: "disabled",
        cleanupUnavailableReason: "cleanup_disabled",
      },
    });
    render(<App hostKind="browser" fixedOrigin="https://app.example.com" accountUrl="https://account.example.com/account" />);
    await screen.findByText("Hello from Aurora");
    expect(storageStatus).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    await waitFor(() => expect(document.getElementById("attachment-storage-meter")).toBeInTheDocument());
    expect(storageStatus).toHaveBeenCalledOnce();
    expect(screen.queryByRole("button", { name: "Sign out of Peppy" })).not.toBeInTheDocument();
  });

  it("preserves browser account links and native hosted account actions in settings order", async () => {
    const configure = vi.spyOn(bridge, "configure_server");
    vi.spyOn(bridge, "hosted_account").mockResolvedValue({ ...(await fixtureBridge.hosted_account()), signedIn: true });
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: false, website: true });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({ provider: "none", manageableIn: "website", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    render(<App hostKind="browser" fixedOrigin="https://app.example.com" accountUrl="https://account.example.com/account" />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    const section = document.querySelector('[data-settings-section="account-billing"]');
    const link = await screen.findByRole("link", { name: /manage storage on the website/i });
    expect(section).toBeInTheDocument();
    expect(link).toHaveAttribute("href", "https://account.example.com/account");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(screen.queryByLabelText("Server URL")).not.toBeInTheDocument();
    expect(configure).not.toHaveBeenCalled();
    expect(localStorage.getItem("peppy.setup.mode")).toBeNull();
    expect(document.querySelector('[data-settings-section="sync"]')?.compareDocumentPosition(section!)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    cleanup();
    render(<App accountUrl="https://account.example.com/account" />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    await screen.findByRole("button", { name: /manage storage on the website/i });
  });

  it.each([
    ["a Peppy Hosted browser app", true, true],
    ["a community browser app", false, false],
  ])("offers feedback from browser account settings for %s", async (_case, hostedDeployment, expected) => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue({ ...(await fixtureBridge.hosted_account()), signedIn: true });
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: false, website: true });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({ provider: "none", manageableIn: "website", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    render(<App hostKind="browser" fixedOrigin="https://app.example.com" accountUrl="https://account.example.com/account" hostedDeployment={hostedDeployment} />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    const section = await waitFor(() => {
      const element = document.getElementById("settings-account-billing");
      expect(element).toBeInTheDocument();
      return element!;
    });
    if (expected) {
      const link = within(section).getByRole("link", { name: /send feedback/i });
      expect(section).toContainElement(link);
      expect(link).toHaveAttribute("href", "https://account.example.com/feedback");
    } else {
      expect(within(section).queryByRole("link", { name: /send feedback/i })).not.toBeInTheDocument();
    }
  });

  it("uses the selected native mode to expose only its connection controls", async () => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue({ ...(await fixtureBridge.hosted_account()), signedIn: true });
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: false, website: true });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({ provider: "none", manageableIn: "website", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const connectionSummary = document.getElementById("settings-connection-summary");
    expect(connectionSummary).toHaveTextContent("Peppy Hosted");
    expect(connectionSummary).toHaveTextContent("https://example.test");
    expect(connectionSummary).not.toHaveTextContent("·");

    expect(screen.queryByLabelText("Server URL")).not.toBeInTheDocument();
    await screen.findByRole("button", { name: /manage storage on the website/i });

    cleanup();
    localStorage.setItem("peppy.setup.mode", "self-hosted");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.queryByRole("button", { name: /open account & billing/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByText("Change server"));
    expect(screen.getByLabelText("Server URL")).toBeInTheDocument();
  });



  it("keeps rejected unlock feedback in the sync section", async () => {
    host.encryption = { state: "locked" };
    const unlock = vi.spyOn(bridge, "unlock_sync").mockRejectedValue({ message: "Unlock rejected." });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Unlock sync natively" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Unlock rejected.");
    expect(alert.closest('[data-settings-section="sync"]')).toBeInTheDocument();
    expect(unlock).toHaveBeenCalledOnce();
  });

  it("offers native sync unlock to an unlocked native session and runs it only on click", async () => {
    host.encryption = { state: "unlocked" };
    const unlock = vi.spyOn(bridge, "unlock_sync").mockResolvedValue(undefined);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const unlockButton = screen.getByRole("button", { name: "Unlock sync natively" });
    expect(unlock).not.toHaveBeenCalled();
    fireEvent.click(unlockButton);
    await waitFor(() => expect(unlock).toHaveBeenCalledOnce());
  });

  it("hides native sync unlock when the connection reports credentials-required", async () => {
    host.encryption = { state: "unlocked" };
    host.connection = { state: "connected", origin: "https://example.test", errorCode: "credentials-required" };
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(document.querySelector('[data-settings-section="sync"]')).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Unlock sync natively" })).not.toBeInTheDocument();
  });

  it("offers no sync unlock button to an unlocked browser session", async () => {
    const snapshot = host.load();
    vi.mocked(bridge.load_state).mockResolvedValue({ ...snapshot, mode: "browser", desktop: undefined, encryption: { state: "unlocked" } });
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(document.querySelector('[data-settings-section="sync"]')).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^unlock sync/i })).not.toBeInTheDocument();
  });























  it("supplies a neutral loading status before the native snapshot arrives", () => {
    const pending = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValue(pending.promise);
    render(<App />);
    const trigger = document.querySelector("[data-status-trigger]") as HTMLButtonElement;
    expect(trigger).toHaveAttribute("data-status-tone", "neutral");
    expect(trigger).toHaveAccessibleName(/loading status/i);
    expect(document.getElementById("desktop-shell")).not.toHaveAttribute("aria-busy");
    expect(document.getElementById("startup-title")).toHaveTextContent("Opening your messages…");
    expect(document.getElementById("desktop-loading-state")).toBeVisible();
    expect(screen.queryByLabelText("Message")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.queryByLabelText("Server URL")).not.toBeInTheDocument();
    fireEvent.click(trigger);
    expect(document.querySelector("[data-status-panel]")).toBeVisible();
    expect(document.querySelector("[data-status-panel]")).toHaveTextContent("Loading status…");
  });

  it("formats numeric conversation labels while preserving existing names", async () => {
    host.conversations[1].name = "+12025550100";
    render(<App />);
    expect(await screen.findByRole("button", { name: /^Aurora/ })).toBeInTheDocument();
    const numericConversation = screen.getByRole("button", {
      name: /^\(202\) 555-0100/,
    });
    fireEvent.click(numericConversation);
    await waitFor(() =>
      expect(document.querySelector("[data-header-title]")).toHaveTextContent(
        "(202) 555-0100",
      ),
    );
    expect(screen.getByRole("button", { name: /^Aurora/ })).toBeInTheDocument();
  });







  it("replaces both panes with notifications and preserves the draft when returning", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.change(screen.getByRole("textbox", { name: "Message" }), { target: { value: "Keep this draft" } });
    fireEvent.click(screen.getByRole("button", { name: /^Notifications/ }));
    expect(screen.getByRole("region", { name: "Notifications" })).toBeInTheDocument();
    expect(document.getElementById("thread-list")).not.toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Notification settings" }));
    expect(document.getElementById("notification-settings")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Conversations" }));
    expect(document.getElementById("thread-list")).toBeVisible();
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveValue("Keep this draft");
  });

  it("locks vault-synced banner controls in settings while encryption is locked", async () => {
    host.encryption = { state: "locked" } as DesktopSnapshot["encryption"];
    render(<App />);
    await waitFor(() => expect(document.getElementById("desktop-shell")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    expect(await screen.findByRole("region", { name: "Settings" })).toBeInTheDocument();
    expect(document.getElementById("notification-banner-locked-note")).toHaveTextContent("Unlock Peppy to change banner settings.");
    expect(screen.getByRole("switch", { name: "SMS/MMS banners" })).toBeDisabled();
    expect(screen.getByRole("switch", { name: "App notification banners" })).toBeDisabled();
    expect(screen.getByLabelText("Banner preview")).toBeDisabled();
  });

  it("switches to settings from the rail and applies the selected theme class", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(
      screen.getByRole("region", { name: "Settings" }),
    ).toBeInTheDocument();
    const trigger = document.querySelector("[data-status-trigger]") as HTMLButtonElement;
    fireEvent.click(trigger);
    const statusDetails = screen.getByRole("region", { name: "Status details" });
    expect(statusDetails).toBeVisible();
    expect(within(statusDetails).getByText("Carrier SMS/MMS not end-to-end encrypted")).toBeVisible();
    expect(within(statusDetails).getByText("Carrier SMS/MMS not end-to-end encrypted").closest("[data-disclosure]")).toHaveAttribute("title", "Carrier SMS/MMS not end-to-end encrypted");
    expect(within(statusDetails).getByText("Device sync encrypted").closest("[data-disclosure]")).toHaveAttribute("title", "Device sync encrypted");
    expect(statusDetails.querySelector("[data-status-details]")).toBeInTheDocument();
    expect(within(statusDetails).getByText(/Connected/).closest("#connection-status")).toHaveAttribute(
      "data-connection-state",
      "connected",
    );
    expect(statusDetails.querySelector("#connection-status")).toHaveAttribute("title", "Connected");
    expect(document.getElementById("thread-list")).not.toBeVisible();
    expect(
      screen.queryByRole("separator", { name: "Resize thread list" }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByRole("heading", { level: 1, name: "Settings" }),
    ).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("Theme"), {
      target: { value: "dark" },
    });
    expect(document.getElementById("desktop-shell")).toHaveClass("theme-dark");
    fireEvent.click(screen.getByRole("button", { name: "Conversations" }));
    expect(document.getElementById("thread-list")).toBeVisible();
    expect(
      screen.queryByRole("region", { name: "Settings" }),
    ).not.toBeInTheDocument();
    expect(screen.getByText("Hello from Aurora")).toBeInTheDocument();
  });

  it("uses only rendered settings categories and updates the active category from navigation", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    const navigation = screen.getByRole("navigation", { name: "Settings categories" });
    expect(within(navigation).getByRole("link", { name: "Server" })).toHaveAttribute("aria-current", "location");
    expect(within(navigation).getByRole("link", { name: "Advanced" })).toBeInTheDocument();
    expect(within(navigation).queryByRole("link", { name: "RCS Features" })).not.toBeInTheDocument();
    expect(document.getElementById("settings-rcs-features")).toBeNull();
    const account = within(navigation).getByRole("link", { name: "Account" });
    fireEvent.click(account);

    expect(account).toHaveAttribute("aria-current", "location");
    expect(document.getElementById("settings-account-billing")).toHaveAttribute("data-settings-section", "account-billing");
    expect(within(navigation).getAllByRole("link").at(-1)).toHaveTextContent("Diagnostics");
    expect(within(navigation).queryByRole("link", { name: "Privacy" })).not.toBeInTheDocument();
    expect(document.getElementById("settings-privacy")).toHaveAttribute("data-settings-section", "privacy-links");
  });

  it("shows the Google Play account billing intro", async () => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue({ ...(await fixtureBridge.hosted_account()), signedIn: true });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({ provider: "google_play", manageableIn: "google_play", planActive: true, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: false, website: true });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    expect(await screen.findByText("Your Peppy subscription is managed through Google Play.")).toHaveAttribute("id", "account-billing-intro-google-play");
    expect(screen.queryByText("Manage your Peppy subscription and account on Peppy’s website.")).not.toBeInTheDocument();
  });

  it.each([false, true])("scrolls only the settings content when selecting Account (reduced motion: %s)", async (reducedMotion) => {
    vi.stubGlobal("matchMedia", vi.fn((query: string) => ({
      matches: reducedMotion && query === "(prefers-reduced-motion: reduce)",
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    const content = document.getElementById("settings-content")!;
    const account = document.getElementById("settings-account-billing")!;
    content.scrollTop = 80;
    Object.defineProperty(content, "clientTop", { value: 2 });
    vi.spyOn(content, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 120, 500, 400));
    vi.spyOn(account, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 820, 500, 160));
    account.style.scrollMarginTop = "8px";
    const scrollContent = vi.fn();
    const scrollAncestors = vi.fn();
    const scrollWindow = vi.spyOn(window, "scrollTo");
    content.scrollTo = scrollContent;
    account.scrollIntoView = scrollAncestors;

    fireEvent.click(screen.getByRole("link", { name: "Account" }));

    expect(scrollContent).toHaveBeenCalledWith({ top: 770, behavior: reducedMotion ? "instant" : "smooth" });
    expect(scrollAncestors).not.toHaveBeenCalled();
    expect(scrollWindow).not.toHaveBeenCalled();
  });

  it.each([false, true])("opens notification settings in its content and consumes each navigation request (reduced motion: %s)", async (reducedMotion) => {
    vi.stubGlobal("matchMedia", vi.fn((query: string) => ({
      matches: reducedMotion && query === "(prefers-reduced-motion: reduce)",
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: /^Notifications/ }));

    const originalScrollTo = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTo");
    const originalScrollIntoView = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");
    const originalClientTop = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientTop");
    const originalBounds = HTMLElement.prototype.getBoundingClientRect;
    const scrollContent = vi.fn();
    const scrollAncestors = vi.fn();
    const scrollWindow = vi.spyOn(window, "scrollTo");
    const margin = document.createElement("style");
    margin.textContent = "#notification-settings { scroll-margin-top: 8px; }";
    document.head.append(margin);
    Object.defineProperty(HTMLElement.prototype, "scrollTo", { configurable: true, value: scrollContent });
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scrollAncestors });
    Object.defineProperty(HTMLElement.prototype, "clientTop", {
      configurable: true,
      get() { return this.id === "settings-content" ? 2 : originalClientTop?.get?.call(this) ?? 0; },
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      if (this.id === "settings-content") return new DOMRect(0, 120, 500, 400);
      if (this.id === "notification-settings") return new DOMRect(0, 820, 500, 160);
      return originalBounds.call(this);
    });

    try {
      fireEvent.click(screen.getByRole("button", { name: "Notification settings" }));
      await waitFor(() => expect(scrollContent).toHaveBeenCalledTimes(1));
      expect(scrollContent).toHaveBeenLastCalledWith({ top: 690, behavior: reducedMotion ? "instant" : "smooth" });
      expect(scrollContent.mock.contexts[0]).toBe(document.getElementById("settings-content"));
      expect(scrollAncestors).not.toHaveBeenCalled();
      expect(scrollWindow).not.toHaveBeenCalled();
      expect(screen.getByRole("link", { name: "Notifications" })).toHaveAttribute("aria-current", "location");

      fireEvent.click(screen.getByRole("button", { name: /^Notifications/ }));
      fireEvent.click(screen.getByRole("button", { name: "Notification settings" }));
      await waitFor(() => expect(scrollContent).toHaveBeenCalledTimes(2));

      fireEvent.click(screen.getByRole("button", { name: "Conversations" }));
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      expect(scrollContent).toHaveBeenCalledTimes(2);
      expect(screen.getByRole("link", { name: "Server" })).toHaveAttribute("aria-current", "location");

      fireEvent.change(screen.getByLabelText("Settings category"), { target: { value: "notifications" } });
      expect(scrollContent).toHaveBeenCalledTimes(3);
      expect(scrollContent.mock.contexts[2]).toBe(document.getElementById("settings-content"));
      expect(screen.getByRole("link", { name: "Notifications" })).toHaveAttribute("aria-current", "location");
      expect(scrollAncestors).not.toHaveBeenCalled();
      expect(scrollWindow).not.toHaveBeenCalled();
    } finally {
      margin.remove();
      if (originalScrollTo) Object.defineProperty(HTMLElement.prototype, "scrollTo", originalScrollTo);
      else delete (HTMLElement.prototype as { scrollTo?: typeof HTMLElement.prototype.scrollTo }).scrollTo;
      if (originalScrollIntoView) Object.defineProperty(HTMLElement.prototype, "scrollIntoView", originalScrollIntoView);
      else delete (HTMLElement.prototype as { scrollIntoView?: typeof HTMLElement.prototype.scrollIntoView }).scrollIntoView;
      if (originalClientTop) Object.defineProperty(HTMLElement.prototype, "clientTop", originalClientTop);
      else delete (HTMLElement.prototype as { clientTop?: number }).clientTop;
    }
  });

  it("keeps a titlebar compose fallback when the thread list is hidden by another view", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    fireEvent.click(screen.getByRole("button", { name: "New conversation" }));

    await waitFor(() => expect(document.getElementById("thread-list")).toBeVisible());
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
  });

  it("keeps a titlebar compose fallback when the conversation list is collapsed", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Conversations" }));

    expect(document.getElementById("thread-list")).not.toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "New conversation" }));

    await waitFor(() => expect(document.getElementById("thread-list")).toBeVisible());
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
  });

  it("resets the active settings category when a conditional section is removed", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("link", { name: "Startup" }));
    expect(screen.getByRole("link", { name: "Startup" })).toHaveAttribute("aria-current", "location");

    host.desktop = { ...host.desktop, startupSupported: false };
    await act(async () => hint?.());

    await waitFor(() => expect(screen.queryByRole("link", { name: "Startup" })).not.toBeInTheDocument());
    expect(screen.getByRole("link", { name: "Server" })).toHaveAttribute("aria-current", "location");
  });

  it("rolls back and re-enables start at login after a failed change", async () => {
    const pending = deferred<void>();
    vi.mocked(bridge.set_start_at_login).mockImplementation(() => pending.promise);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const startup = screen.getByRole("switch", { name: "Start at login" });
    fireEvent.click(startup);
    expect(startup).toBeDisabled();
    expect(startup).not.toBeChecked();
    pending.reject({ message: "Registration denied." });
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    await waitFor(() => expect(startup).toBeEnabled());
    expect(startup).not.toBeChecked();
  });

  it.each([
    ["on", true, false],
    ["off", false, false],
    ["approval_needed", true, true],
    ["unavailable", false, false],
  ] as const)("renders the %s startup state", async (state, checked, background) => {
    vi.spyOn(bridge, "startup_status").mockResolvedValue({ state, background });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    const card = document.getElementById("settings-startup")!;
    await waitFor(() => expect(card).toHaveAttribute("data-startup-state", state));
    expect(screen.getByRole("switch", { name: "Start at login" })).toHaveProperty("checked", checked);
    const backgroundToggle = screen.getByRole("switch", { name: "Open in the background" });
    expect(backgroundToggle).toHaveProperty("checked", background);
    if (state === "unavailable") expect(backgroundToggle).toBeDisabled();
  });

  it("disables opening in the background until start at login is enabled", async () => {
    vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
    host.desktop = { ...host.desktop, trayAvailable: true };
    vi.spyOn(bridge, "startup_status").mockResolvedValue({ state: "off", background: false });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    expect(await screen.findByRole("switch", { name: "Open in the background" })).toBeDisabled();
    expect(document.getElementById("startup-open-background-hint")).toHaveTextContent("Turn on Start at login to use this.");
  });

  it.each(["on", "off"] as const)("keeps Linux startup independent of an unavailable tray when %s", async state => {
    vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
    host.desktop = { ...host.desktop, trayAvailable: false };
    vi.spyOn(bridge, "startup_status").mockResolvedValue({ state, background: true });
    const setBackground = vi.spyOn(bridge, "set_open_in_background");
    const setLogin = vi.spyOn(bridge, "set_start_at_login");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    await waitFor(() => expect(document.getElementById("settings-startup")).toHaveAttribute("data-startup-state", state));

    const background = screen.getByRole("switch", { name: "Open in the background" });
    expect(background).toBeDisabled();
    expect(background).toBeChecked();
    expect(background).toHaveAccessibleDescription(peppyCopy.startup_background_tray_unavailable);
    expect(setBackground).not.toHaveBeenCalled();
    const login = screen.getByRole("switch", { name: "Start at login" });
    expect(login).toBeEnabled();
    fireEvent.click(login);
    await waitFor(() => expect(setLogin).toHaveBeenCalledWith(state === "off"));
  });

  it.each([
    ["Linux x86_64", true, peppyCopy.startup_background_hint_system_tray],
    ["MacIntel", false, peppyCopy.startup_background_hint_menu_bar],
    ["Win32", false, peppyCopy.startup_background_hint_notification_area],
  ])("uses the platform startup hint on %s", async (platform, trayAvailable, hint) => {
    vi.spyOn(navigator, "platform", "get").mockReturnValue(platform);
    host.desktop = { ...host.desktop, trayAvailable };
    vi.spyOn(bridge, "startup_status").mockResolvedValue({ state: "on", background: false });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    await waitFor(() => expect(document.getElementById("settings-startup")).toHaveAttribute("data-startup-state", "on"));

    const background = screen.getByRole("switch", { name: "Open in the background" });
    expect(background).toBeEnabled();
    expect(background).toHaveAccessibleDescription(hint);
  });

  it("uses neutral feedback when changing the background startup option fails", async () => {
    vi.spyOn(bridge, "startup_status").mockResolvedValue({ state: "on", background: false });
    vi.spyOn(bridge, "set_open_in_background").mockRejectedValue(new Error("Permission denied."));
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));

    fireEvent.click(await screen.findByRole("switch", { name: "Open in the background" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Permission denied.");
    expect(screen.queryByText(/Start at login was not changed/)).not.toBeInTheDocument();
  });

  it("offers re-enrolment when the protected database key is unavailable", async () => {
    vi.mocked(bridge.load_state).mockRejectedValue({ code: "database-key-unavailable" });
    const connectComputer = vi.spyOn(bridge, "enrollment_connect_computer");
    render(<App />);

    expect(await screen.findByRole("heading", { name: "Reconnect this computer" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Show connection code" }));
    await waitFor(() => expect(document.getElementById("reenrol-enrollment")).toBeInTheDocument());
    await waitFor(() => expect(connectComputer).toHaveBeenCalledWith());
    await waitFor(() => expect(document.getElementById("enrollment-computer_waiting")).toBeInTheDocument());
  });

  it.each([
    ["deleted", "stripe", "Account deleted"],
    ["deleted", "apple", "Account deleted"],
    ["deleted", "google_play", "Account deleted"],
    ["pending", "none", "Account deletion scheduled"],
    ["pending", "apple", "Account deletion scheduled"],
    ["pending", "google_play", "Account deletion scheduled"],
  ] as const)("shows the %s account-deletion result for %s", async (outcome, provider, title) => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue({ ...(await fixtureBridge.hosted_account()), signedIn: true });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({ provider, manageableIn: provider === "apple" ? "app_store" : provider === "google_play" ? "google_play" : "website", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    vi.spyOn(bridge, "hosted_delete_account").mockResolvedValue(outcome);
    vi.spyOn(bridge, "hosted_deletion_status").mockResolvedValueOnce({ executeAfter: null, cancellable: false }).mockResolvedValue({ executeAfter: "2026-11-26T18:00:00Z", cancellable: true });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete account" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "I understand my account will be deleted in 7 days" }));
    fireEvent.click(document.getElementById("account-delete-submit")!);

    expect(await screen.findByRole("heading", { name: title, level: 2 })).toBeInTheDocument();
    expect(document.getElementById("account-deletion-result-dialog")).toBeInTheDocument();
    if (provider === "apple") expect(screen.getByRole("button", { name: "Manage App Store subscriptions" })).toBeInTheDocument();
    if (provider === "google_play") expect(screen.getByRole("button", { name: "Manage Google Play subscriptions" })).toBeInTheDocument();
  });

  it("shows processing without a cancellation promise after a non-cancellable 202", async () => {
    vi.spyOn(bridge, "hosted_account").mockResolvedValue({ ...(await fixtureBridge.hosted_account()), signedIn: true });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({ provider: "none", manageableIn: "none", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    vi.spyOn(bridge, "hosted_deletion_status").mockResolvedValueOnce({ executeAfter: null, cancellable: false }).mockResolvedValue({ executeAfter: "2026-11-26T18:00:00Z", cancellable: false });
    vi.spyOn(bridge, "hosted_delete_account").mockResolvedValue("pending");
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete account" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "I understand my account will be deleted in 7 days" }));
    fireEvent.click(document.getElementById("account-delete-submit")!);
    expect(await screen.findByRole("heading", { name: "Account deletion in progress", level: 2 })).toBeInTheDocument();
    expect(document.getElementById("account-deletion-result-body")).not.toHaveTextContent(/cancel/i);
    expect(document.getElementById("hosted-account-delete")).toHaveAttribute("data-deletion-phase", "processing");
  });

  it("reports when the protected key remains unavailable after retrying", async () => {
    vi.mocked(bridge.load_state).mockRejectedValue({ code: "database-key-unavailable" });
    render(<App />);

    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));
    expect(await screen.findByText("The protected key is still unavailable.")).toHaveAttribute("role", "status");
  });

  it("shows the public URL returned by publish_attachment and reports cancellation", async () => {
    vi.mocked(bridge.publish_attachment)
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce({
        url: "https://example.test/file/mms-usercontent/token/photo.png",
        expiresInSeconds: 7200,
      });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(
      screen.getByRole("button", { name: "Create public link for photo.png" }),
    );
    expect(
      await screen.findByText(/Public link not created/),
    ).toBeInTheDocument();
    fireEvent.click(
      screen.getByRole("button", { name: "Create public link for photo.png" }),
    );
    expect(
      await screen.findByLabelText("Public link for photo.png"),
    ).toHaveValue("https://example.test/file/mms-usercontent/token/photo.png");
    expect(screen.getByText("Expires in 2 h.")).toBeInTheDocument();
    expect(bridge.publish_attachment).toHaveBeenCalledWith("photo-1");
  });

  it("removes remote-only file-card actions and transfer state after storage policy removal", async () => {
    host.conversations[0].messages[0].attachments = [{
      id: "removed-file",
      name: "archive.pdf",
      mediaType: "application/pdf",
      byteSize: 10,
      state: "failed",
      transfer: "download",
      retryable: true,
      remoteState: "removed_by_storage_policy",
      localAvailable: false,
    }];
    render(<App />);

    await screen.findByText("archive.pdf");
    const card = document.querySelector<HTMLElement>('[data-attachment-id="removed-file"]')!;
    expect(card).toHaveTextContent("This attachment was removed from hosted storage to make room. The message remains.");
    expect(card).not.toHaveTextContent("Failed");
    expect(within(card).queryByRole("button", { name: /save|public link|retry/i })).not.toBeInTheDocument();
  });

  it("keeps a verified local policy-removed file-card save action", async () => {
    host.conversations[0].messages[0].attachments = [{
      id: "local-file",
      name: "archive.pdf",
      mediaType: "application/pdf",
      byteSize: 10,
      state: "ready",
      remoteState: "removed_by_storage_policy",
      localAvailable: true,
    }];
    render(<App />);

    await screen.findByText("archive.pdf");
    const card = document.querySelector<HTMLElement>('[data-attachment-id="local-file"]')!;
    expect(card).toHaveTextContent("Hosted copy removed. Available on this device.");
    expect(within(card).getByRole("button", { name: "Save archive.pdf" })).toBeInTheDocument();
  });

  it("shows the native connection error code", async () => {
    host.connection = {
      state: "connected",
      origin: "https://example.test",
      errorCode: "outbox-rejected",
    };
    render(<App />);
    const trigger = await screen.findByRole("button", { name: /status:/i });
    fireEvent.click(trigger);
    const statusDetails = screen.getByRole("region", { name: "Status details" });
    expect(within(statusDetails).getByText(/the server rejected queued messages/)).toBeVisible();
    expect(statusDetails.querySelector("#connection-status")).toHaveAttribute("data-error-code", "outbox-rejected");
    host.connection = {
      state: "offline",
      origin: "https://example.test",
      errorCode: "live-x",
    };
    await act(async () => hint?.());
    await waitFor(() => expect(within(statusDetails).getByText("Offline — live-x")).toBeVisible());
    expect(statusDetails.querySelector("#connection-status")).toHaveAttribute("data-error-code", "live-x");
  });

  it("binds status details to the rail popover instead of the main titlebar", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const titlebar = document.getElementById("desktop-titlebar")!;
    expect(titlebar.querySelector("#connection-status")).not.toBeInTheDocument();
    const trigger = document.querySelector("[data-status-trigger]") as HTMLButtonElement;
    const panel = document.querySelector("[data-status-panel]") as HTMLElement;
    expect(panel).toHaveAttribute("hidden");
    fireEvent.click(trigger);
    expect(panel).not.toHaveAttribute("hidden");
    expect(panel.querySelector("[data-disclosure=\"sync-state\"]")).toHaveAttribute("data-sync-state", "unlocked");
    expect(panel.querySelector("[data-disclosure=\"carrier-sms\"]")).toBeInTheDocument();
    expect(panel.querySelector("#connection-status")).toHaveAttribute("data-connection-state", "connected");
  });

  it("does not repeat a connection state used as its error code", async () => {
    host.connection = {
      state: "offline",
      origin: "https://example.test",
      errorCode: "offline",
    };
    render(<App />);
    expect(await screen.findByText("Offline")).toBeInTheDocument();
    expect(screen.queryByText("Offline — offline")).not.toBeInTheDocument();
  });

  it("retries a rejected visible-row mark after native state refresh without a refresh alert", async () => {
    const mark = vi.mocked(bridge.mark_seen);
    mark.mockRejectedValueOnce({ message: "Window is hidden." });
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const observed: ((
      entries: { target: Element; isIntersecting: boolean; intersectionRect?: Pick<DOMRectReadOnly, "width" | "height"> }[],
    ) => void)[] = [];
    const targets: Element[] = [];
    class Observer {
      constructor(
        private callback: (
          entries: { target: Element; isIntersecting: boolean; intersectionRect?: Pick<DOMRectReadOnly, "width" | "height"> }[],
        ) => void,
      ) {
        observed.push(callback);
      }
      observe(target: Element) {
        targets.push(target);
        this.callback([{ target, isIntersecting: false }]);
      }
      disconnect() {}
      unobserve() {}
      takeRecords() {
        return [];
      }
      root = null;
      rootMargin = "";
      thresholds = [];
    }
    stubIntersectionObserver(Observer);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(mark).not.toHaveBeenCalled();
    const row = targets.find(
      (target) => target.getAttribute("data-message-id") === "m-aurora",
    )!;
    act(() => observed.at(-1)!([{ target: row, isIntersecting: true, intersectionRect: { width: 240, height: 48 } }]));
    await waitFor(() => expect(mark).toHaveBeenCalledTimes(1));
    expect(document.querySelector('[data-app-notice-source="refresh"]')).not.toBeInTheDocument();
    await act(async () => hint?.());
    await waitFor(() => expect(mark).toHaveBeenCalledTimes(2));
    expect(mark).toHaveBeenLastCalledWith(["m-aurora"]);
  });

  it.each([
    { name: "retries a rejected mark after focus during flight", trigger: true, reject: true, focused: true, expected: 2 },
    { name: "does not retry a rejected mark without a trigger", trigger: false, reject: true, focused: true, expected: 1 },
    { name: "does not retry a successful mark after focus during flight", trigger: true, reject: false, focused: true, expected: 1 },
    { name: "does not retry a rejected mark after focus is lost", trigger: true, reject: true, focused: false, expected: 1 },
  ])("$name", async ({ trigger, reject, focused, expected }) => {
    const request = deferred<void>();
    const mark = vi.mocked(bridge.mark_seen).mockImplementationOnce(() => request.promise);
    const focus = vi.spyOn(document, "hasFocus").mockReturnValue(true);
    let callback: IntersectionObserverCallback;
    const targets: Element[] = [];
    class Observer {
      constructor(next: IntersectionObserverCallback) { callback = next; }
      observe(target: Element) { targets.push(target); }
      disconnect() {}
    }
    stubIntersectionObserver(Observer);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(targets.some(target => target.getAttribute("data-message-id") === "m-aurora")).toBe(true));
    const row = targets.find(target => target.getAttribute("data-message-id") === "m-aurora")!;
    act(() => callback([{ target: row, isIntersecting: true, intersectionRect: { width: 240, height: 48 } } as IntersectionObserverEntry], {} as IntersectionObserver));
    await waitFor(() => expect(mark).toHaveBeenCalledTimes(1));
    if (trigger) act(() => window.dispatchEvent(new Event("focus")));
    focus.mockReturnValue(focused);
    await act(async () => {
      if (reject) request.reject({ code: "window-not-visible" });
      else request.resolve();
      await request.promise.catch(() => {});
    });
    await waitFor(() => expect(mark).toHaveBeenCalledTimes(expected));
    if (expected === 2) {
      expect(mark).toHaveBeenLastCalledWith(["m-aurora"]);
      await act(async () => {});
      act(() => window.dispatchEvent(new Event("focus")));
      expect(mark).toHaveBeenCalledTimes(2);
    }
  });

  it.each([
    { name: "marks a visible photo with zero-area metadata", count: 1, visible: true },
    { name: "marks both messages in a visible photo carousel", count: 2, visible: true },
    { name: "does not mark a clipped photo with visible metadata", count: 1, visible: false },
  ])("$name", async ({ count, visible }) => {
    host.conversations[0].messages = Array.from({ length: count }, (_, index) => ({
      id: `photo-${index}`, revision: "1", sender: "other" as const, senderAddress: "+18015551234", body: "", timestamp: `${1788434460000 + index * 1000}`, transport: "mms" as const,
      attachments: [{ id: `image-${index}`, name: `${index}.jpg`, mediaType: "image/jpeg", byteSize: 1, state: "ready" as const }],
    }));
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const mark = vi.mocked(bridge.mark_seen);
    let callback: IntersectionObserverCallback;
    const targets = new Set<Element>();
    class Observer {
      constructor(next: IntersectionObserverCallback) { callback = next; }
      observe(target: Element) { targets.add(target); }
      disconnect() {}
    }
    stubIntersectionObserver(Observer);
    render(<App />);
    await waitFor(() => expect(document.querySelector('[data-message-row="photo-0"]')).toBeInTheDocument());
    const row = document.querySelector('[data-message-row="photo-0"]')!;
    const bubble = row.closest("[data-media-group]")!.querySelector("[data-media-message-content]")!;
    if (count === 2) expect(row.closest("[data-media-group]")!.querySelector('[data-message-row="photo-1"]')).toBeInTheDocument();
    await waitFor(() => expect(targets.size).toBeGreaterThan(0));
    const entries = [
      { target: row, isIntersecting: !visible, intersectionRect: { width: visible ? 0 : 240, height: visible ? 0 : 48 } },
      { target: bubble, isIntersecting: visible, intersectionRect: { width: visible ? 240 : 0, height: visible ? 48 : 0 } },
    ].filter(entry => targets.has(entry.target)) as IntersectionObserverEntry[];
    act(() => callback(entries, {} as IntersectionObserver));
    if (visible) await waitFor(() => expect(mark).toHaveBeenCalledWith(Array.from({ length: count }, (_, index) => `photo-${index}`)));
    else expect(mark).not.toHaveBeenCalled();
  });
});

describe("desktop presentation controls", () => {
  const stubNarrowBrowserMedia = () => {
    let matches = true;
    const listeners = new Set<(event: MediaQueryListEvent) => void>();
    vi.stubGlobal("matchMedia", vi.fn(() => ({
      get matches() { return matches; },
      media: "(max-width: 640px)",
      addEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) => listeners.add(listener),
      removeEventListener: (_type: string, listener: (event: MediaQueryListEvent) => void) => listeners.delete(listener),
      addListener: (listener: (event: MediaQueryListEvent) => void) => listeners.add(listener),
      removeListener: (listener: (event: MediaQueryListEvent) => void) => listeners.delete(listener),
      dispatchEvent: () => true,
    })));
    return (next: boolean) => {
      matches = next;
      listeners.forEach((listener) => listener({ matches, media: "(max-width: 640px)" } as MediaQueryListEvent));
    };
  };

  it("uses one browser pane on a narrow viewport without changing the saved desktop layout", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ listWidth: 342, listCollapsed: false }));
    const setNarrow = stubNarrowBrowserMedia();
    render(<App hostKind="browser" fixedOrigin="https://example.test" />);

    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(document.getElementById("thread-list")).not.toBeVisible());
    expect(document.getElementById("desktop-shell")).toHaveAttribute("data-narrow-browser", "true");
    expect(document.getElementById("handle-h1")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Toggle conversation list" }));
    expect(document.getElementById("thread-list")).toBeVisible();
    expect(document.getElementById("conversation-pane")).toHaveAttribute("data-mobile-list", "true");
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(document.getElementById("thread-list")).not.toBeVisible());
    expect(document.getElementById("conversation-pane")).not.toHaveAttribute("data-mobile-list");

    setNarrow(false);
    await waitFor(() => expect(document.getElementById("thread-list")).toBeVisible());
    expect(document.getElementById("thread-list")).toHaveStyle({ width: "342px" });
    expect(document.getElementById("handle-h1")).toBeInTheDocument();
    expect(localStorage.getItem("peppy.layout.v1")).toBe(JSON.stringify({ listWidth: 342, listCollapsed: false }));
  });

  it("leaves a narrow native desktop layout unchanged", async () => {
    stubNarrowBrowserMedia();
    render(<App />);

    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("desktop-shell")).not.toHaveAttribute("data-narrow-browser");
    expect(document.getElementById("thread-list")).toBeVisible();
    expect(document.getElementById("handle-h1")).toBeInTheDocument();
  });

  it("does not treat a released geometry correction as an upward history scroll", async () => {
    const geometry = { overlay: 100, viewport: 300 };
    const restoreGeometry = mockMessageListGeometry(geometry);
    host.conversations[0].hasOlderMessages = true;
    const loadHistory = vi.spyOn(bridge, "load_history").mockResolvedValue({ conversationId: "aurora", messages: [], hasMore: false });
    TestResizeObserver.reset();
    vi.stubGlobal("ResizeObserver", TestResizeObserver);
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await screen.findByRole("button", { name: "Load older messages" });
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));
      list.scrollTop = 400;
      fireEvent.scroll(list);
      geometry.overlay = 150;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));
      await waitFor(() => expect(list).not.toHaveAttribute("data-scroll-programmatic"));
      fireEvent.scroll(list);

      expect(loadHistory).not.toHaveBeenCalled();
    } finally {
      restoreGeometry();
    }
  });

  describe("navigation position", () => {
    it("defaults to the side rail without writing layout storage", async () => {
      const storedLayout = localStorage.getItem("peppy.layout.v1");
      render(<App />);

      await screen.findByText("Hello from Aurora");
      expect(document.getElementById("desktop-rail")).toBeInTheDocument();
      expect(document.getElementById("desktop-shell")).toHaveAttribute(
        "data-navigation",
        "side-rail",
      );
      expect(document.getElementById("titlebar-navigation")).not.toBeInTheDocument();
      expect(localStorage.getItem("peppy.layout.v1")).toBe(storedLayout);
    });

    it("restores title-bar navigation from layout storage", async () => {
      localStorage.setItem(
        "peppy.layout.v1",
        JSON.stringify({ navigationPosition: "title-bar" }),
      );
      render(<App />);

      await screen.findByText("Hello from Aurora");
      const titlebar = document.getElementById("desktop-titlebar")!;
      const navigation = document.getElementById("titlebar-navigation")!;
      expect(document.getElementById("desktop-rail")).not.toBeInTheDocument();
      expect(document.getElementById("desktop-shell")).toHaveAttribute(
        "data-navigation",
        "title-bar",
      );
      expect(titlebar).toContainElement(navigation);
      expect(navigation).toHaveAttribute("aria-label", "Main navigation");
      expect(document.getElementById("thread-list")).toBeVisible();
      expect(navigation.querySelectorAll("[data-rail-item]")).toHaveLength(4);
    });

    it.each(["side-rail", "title-bar"])("keeps compose in the main navbar with %s navigation", async navigationPosition => {
      localStorage.setItem("peppy.layout.v1", JSON.stringify({ navigationPosition }));
      render(<App />);
      await screen.findByText("Hello from Aurora");
      const action = within(document.getElementById("desktop-titlebar")!).getByRole("button", { name: "New conversation" });
      expect(document.querySelector("#thread-list-toolbar")).not.toBeInTheDocument();
      fireEvent.click(action);
      expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    });

    it.each(["Settings", "Notifications", "Contacts"])("navbar compose returns from %s to a new conversation", async view => {
      render(<App />);
      await screen.findByText("Hello from Aurora");
      fireEvent.click(screen.getByRole("button", { name: new RegExp(`^${view}`) }));
      fireEvent.click(within(document.getElementById("desktop-titlebar")!).getByRole("button", { name: "New conversation" }));
      await waitFor(() => expect(document.getElementById("conversation-pane")).toHaveAttribute("data-view", "conversations"));
      expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    });

    it.each([
      ["an invalid navigation value", JSON.stringify({ navigationPosition: "sidebar" })],
      ["a numeric navigation value", JSON.stringify({ navigationPosition: 42 })],
      ["corrupt layout JSON", "not-json"],
      ["a non-object layout", "42"],
    ])("falls back to the side rail for %s", async (_description, storedLayout) => {
      localStorage.setItem("peppy.layout.v1", storedLayout);
      expect(() => render(<App />)).not.toThrow();

      await screen.findByText("Hello from Aurora");
      expect(document.getElementById("desktop-rail")).toBeInTheDocument();
      expect(document.getElementById("desktop-shell")).toHaveAttribute(
        "data-navigation",
        "side-rail",
      );
    });

    it("places title-bar navigation by platform", async () => {
      const originalPlatform = Object.getOwnPropertyDescriptor(navigator, "platform");
      const assertPlacement = async (
        platform: string,
        placement: "leading" | "trailing",
      ) => {
        Object.defineProperty(navigator, "platform", {
          configurable: true,
          value: platform,
        });
        localStorage.setItem(
          "peppy.layout.v1",
          JSON.stringify({ navigationPosition: "title-bar" }),
        );
        const { unmount } = render(<App />);
        await screen.findByText("Hello from Aurora");
        const titlebar = document.getElementById("desktop-titlebar")!;
        const navigation = document.getElementById("titlebar-navigation")!;
        expect(titlebar).toHaveAttribute("data-navigation-placement", placement);
        expect(
          placement === "leading"
            ? titlebar.firstElementChild
            : titlebar.lastElementChild,
        ).toBe(navigation);
        unmount();
        localStorage.removeItem("peppy.layout.v1");
      };

      try {
        await assertPlacement("MacIntel", "trailing");
        await assertPlacement("Win32", "leading");
        await assertPlacement("Linux x86_64", "leading");
      } finally {
        if (originalPlatform)
          Object.defineProperty(navigator, "platform", originalPlatform);
        else delete (navigator as { platform?: string }).platform;
      }
    });

    it("keeps title-bar navigation interactive with badges and list toggling", async () => {
      host.notifications = [{
        target: { sourceDeviceId: "phone-1", notificationKey: "k1", lifetime: "1" },
        packageName: "com.example.chat",
        appName: "Chat",
        title: "Morgan",
        text: "Hello",
        postedAt: Date.now(),
        dismissible: true,
        seen: false,
        dismissalPending: false,
      }];
      vi.mocked(bridge.load_state).mockImplementation(async id => ({
        ...host.load(id),
        contactsPendingCount: 2,
      }));
      localStorage.setItem(
        "peppy.layout.v1",
        JSON.stringify({ navigationPosition: "title-bar" }),
      );
      render(<App />);

      await screen.findByText("Hello from Aurora");
      const navigation = document.getElementById("titlebar-navigation")!;
      const conversations = within(navigation).getByRole("button", {
        name: "Conversations",
      });
      const contacts = within(navigation).getByRole("button", {
        name: "Contacts, 2 pending",
      });
      const notifications = within(navigation).getByRole("button", {
        name: "Notifications, 1 unread",
      });
      const settings = within(navigation).getByRole("button", { name: "Settings" });

      fireEvent.click(contacts);
      expect(document.getElementById("conversation-pane")).toHaveAttribute(
        "aria-label",
        "Contacts pane",
      );
      expect(contacts).toHaveAttribute("aria-current", "page");

      fireEvent.click(notifications);
      expect(document.getElementById("conversation-pane")).toHaveAttribute(
        "aria-label",
        "Notifications pane",
      );
      expect(notifications).toHaveAttribute("aria-current", "page");

      fireEvent.click(settings);
      expect(screen.getByRole("region", { name: "Settings" })).toBeInTheDocument();
      expect(settings).toHaveAttribute("aria-current", "page");

      fireEvent.click(conversations);
      expect(document.getElementById("thread-list")).toBeVisible();
      expect(conversations).toHaveAttribute("aria-current", "page");
      fireEvent.click(conversations);
      expect(document.getElementById("thread-list")).toHaveAttribute(
        "data-collapsed",
        "true",
      );
    });

    it("persists navigation changes from Settings without changing the active view", async () => {
      localStorage.setItem(
        "peppy.layout.v1",
        JSON.stringify({ listWidth: 320, composerHeight: 128 }),
      );
      render(<App />);

      await screen.findByText("Hello from Aurora");
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      const position = document.getElementById("settings-navigation-position")!;
      expect(position).toHaveClass("settings-option-cards");
      expect(within(position).getByRole("radio", { name: "Side rail" })).toBeChecked();
      const titleBar = within(position).getByRole("radio", { name: "Title bar" });
      expect(titleBar).toBeInTheDocument();
      fireEvent.click(titleBar);

      expect(document.getElementById("desktop-rail")).not.toBeInTheDocument();
      expect(screen.getByRole("region", { name: "Settings" })).toBeInTheDocument();
      expect(
        within(document.getElementById("titlebar-navigation")!).getByRole("button", {
          name: "Settings",
        }),
      ).toHaveAttribute("aria-current", "page");
      expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({
        listWidth: 320,
        composerHeight: 128,
        navigationPosition: "title-bar",
      });

      fireEvent.click(screen.getByRole("radio", { name: "Side rail" }));
      expect(document.getElementById("desktop-rail")).toBeInTheDocument();
      expect(screen.getByRole("region", { name: "Settings" })).toBeInTheDocument();
      expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({
        navigationPosition: "side-rail",
      });
    });

    it("persists the pop-out mode and restores it after remounting", async () => {
      const { unmount } = render(<App />);
      await screen.findByText("Hello from Aurora");
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      const mode = document.getElementById("settings-popout-mode")!;
      expect(mode).toHaveClass("settings-option-cards");
      expect(within(mode).getByDisplayValue("bubble")).toBeChecked();
      expect(within(mode).getByRole("radio", { name: "Chat bubble" })).toHaveAccessibleDescription("Floating bubble that stays on top and expands into the conversation.");
      expect(within(mode).getByRole("radio", { name: "Window" })).toHaveAccessibleDescription("A normal conversation window without a bubble.");
      fireEvent.click(within(mode).getByDisplayValue("window"));
      expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({ popoutMode: "window" });
      unmount();

      render(<App />);
      await screen.findByText("Hello from Aurora");
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      expect(within(document.getElementById("settings-popout-mode")!).getByDisplayValue("window")).toBeChecked();
    });

    it("moves the status trigger between the titlebar and rail", async () => {
      localStorage.setItem(
        "peppy.layout.v1",
        JSON.stringify({ navigationPosition: "title-bar" }),
      );
      const { unmount } = render(<App />);

      await screen.findByText("Hello from Aurora");
      expect(document.getElementById("titlebar-status")).toContainElement(
        document.querySelector("[data-status-trigger]"),
      );
      expect(document.getElementById("desktop-rail")).not.toBeInTheDocument();
      unmount();

      localStorage.removeItem("peppy.layout.v1");
      render(<App />);
      await screen.findByText("Hello from Aurora");
      expect(document.getElementById("desktop-rail")).toContainElement(
        document.querySelector("[data-status-trigger]"),
      );
    });

    it("increases the thread-list resize maximum by the removed rail width", async () => {
      const originalInnerWidth = Object.getOwnPropertyDescriptor(window, "innerWidth");
      Object.defineProperty(window, "innerWidth", {
        configurable: true,
        value: 800,
      });
      try {
        const { unmount } = render(<App />);
        await screen.findByText("Hello from Aurora");
        const sideRailMaximum = Number(
          document.getElementById("handle-h1")!.getAttribute("aria-valuemax"),
        );
        unmount();

        localStorage.setItem(
          "peppy.layout.v1",
          JSON.stringify({ navigationPosition: "title-bar" }),
        );
        render(<App />);
        await screen.findByText("Hello from Aurora");
        const titleBarMaximum = Number(
          document.getElementById("handle-h1")!.getAttribute("aria-valuemax"),
        );
        expect(titleBarMaximum - sideRailMaximum).toBe(48);
      } finally {
        if (originalInnerWidth)
          Object.defineProperty(window, "innerWidth", originalInnerWidth);
      }
    });

  });

  it("uses titlebar conversation actions to restore the list before starting a draft", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const toggle = screen.getByRole("button", { name: "Toggle conversation list" });
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(document.getElementById("thread-list")).not.toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "New conversation" }));
    await waitFor(() => expect(toggle).toHaveAttribute("aria-expanded", "true"));
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalledWith(
      expect.objectContaining({ recipientIds: [] }),
    ));
    expect(vi.mocked(bridge.save_draft).mock.calls.some(([input]) => input.recipientIds.includes(""))).toBe(false);
  });

  it("shows the overlay scrollbar while the message list is scrolled", async () => {
    render(<App />);
    const list = await screen.findByRole("log", { name: "Messages" });
    await waitFor(() =>
      expect(list).not.toHaveAttribute("data-scroll-programmatic"),
    );
    fireEvent.scroll(list);
    expect(list).toHaveAttribute("data-scrolling", "true");
  });

  it("scrolls the message list to the bottom when a conversation opens", async () => {
    const scrollHeight = Object.getOwnPropertyDescriptor(
      HTMLElement.prototype,
      "scrollHeight",
    );
    const clientHeight = Object.getOwnPropertyDescriptor(
      HTMLElement.prototype,
      "clientHeight",
    );
    Object.defineProperty(HTMLElement.prototype, "scrollHeight", {
      configurable: true,
      get: () => 400,
    });
    Object.defineProperty(HTMLElement.prototype, "clientHeight", {
      configurable: true,
      get: () => 100,
    });
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      expect(list.scrollTop).toBe(400);
    } finally {
      if (scrollHeight)
        Object.defineProperty(HTMLElement.prototype, "scrollHeight", scrollHeight);
      else delete (HTMLElement.prototype as { scrollHeight?: number }).scrollHeight;
      if (clientHeight)
        Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight);
      else delete (HTMLElement.prototype as { clientHeight?: number }).clientHeight;
    }
  });

  it("observes the message list after a composer loading shell clears", async () => {
    TestResizeObserver.reset();
    vi.stubGlobal("ResizeObserver", TestResizeObserver);
    openComposerWindow("aurora");
    render(<App />);

    const list = await screen.findByRole("log", { name: "Messages" });
    const content = document.getElementById("message-list-content")!;

    await waitFor(() => expect(TestResizeObserver.observers.some((observer) => observer.targets.has(list) && observer.targets.has(content))).toBe(true));
  });

  it("keeps a reader anchored to the unobscured bottom when the composer grows", async () => {
    const geometry = { overlay: 100, viewport: 300 };
    const restoreGeometry = mockMessageListGeometry(geometry);
    TestResizeObserver.reset();
    vi.stubGlobal("ResizeObserver", TestResizeObserver);
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));
      await waitFor(() => expect(document.getElementById("conversation-stage")).toHaveStyle({ "--composer-overlay-height": "100px" }));
      list.scrollTop = 400;
      fireEvent.scroll(list);

      geometry.overlay = 150;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));

      expect(list.scrollTop).toBe(450);
      geometry.overlay = 100;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));

      expect(list.scrollTop).toBe(400);
      geometry.overlay = 400;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));

      expect(list.scrollTop).toBe(600);
    } finally {
      restoreGeometry();
    }
  });

  it("rebaselines after a hidden message list returns without treating it as a reader scroll", async () => {
    const geometry = { overlay: 100, viewport: 300 };
    const restoreGeometry = mockMessageListGeometry(geometry);
    const loadHistory = vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: "aurora",
      messages: [],
      hasMore: false,
    });
    host.conversations[0].hasOlderMessages = true;
    TestResizeObserver.reset();
    vi.stubGlobal("ResizeObserver", TestResizeObserver);
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await waitFor(() => expect(document.getElementById("conversation-stage")).toHaveStyle({ "--composer-overlay-height": "100px" }));
      list.scrollTop = 400;
      fireEvent.scroll(list);

      fireEvent.click(screen.getByRole("tab", { name: "Media" }));
      geometry.viewport = 0;
      await act(async () => TestResizeObserver.resize(list));
      geometry.overlay = 150;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));
      fireEvent.click(screen.getByRole("tab", { name: "Messages" }));
      geometry.viewport = 300;
      await act(async () => TestResizeObserver.resize(list));

      expect(list.scrollTop).toBe(400);
      expect(loadHistory).not.toHaveBeenCalled();
      await waitFor(() =>
        expect(list).not.toHaveAttribute("data-scroll-programmatic"),
      );
      list.scrollTop = 300;
      fireEvent.scroll(list);
      await waitFor(() => expect(loadHistory).toHaveBeenCalledOnce());
    } finally {
      restoreGeometry();
    }
  });

  it("applies a combined list and composer change once while ignoring content-only resizes", async () => {
    const geometry = { overlay: 100, viewport: 300 };
    const restoreGeometry = mockMessageListGeometry(geometry);
    TestResizeObserver.reset();
    vi.stubGlobal("ResizeObserver", TestResizeObserver);
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await waitFor(() => expect(document.getElementById("conversation-stage")).toHaveStyle({ "--composer-overlay-height": "100px" }));
      list.scrollTop = 400;
      fireEvent.scroll(list);

      await act(async () => TestResizeObserver.resize(document.getElementById("message-list-content")!));
      expect(list.scrollTop).toBe(400);

      geometry.overlay = 150;
      geometry.viewport = 220;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!, list));
      expect(list.scrollTop).toBe(530);
      await act(async () => TestResizeObserver.resize(list));
      expect(list.scrollTop).toBe(530);
    } finally {
      restoreGeometry();
    }
  });

  it("pins a near-bottom reader when the composer geometry changes", async () => {
    const geometry = { overlay: 100, viewport: 300 };
    const restoreGeometry = mockMessageListGeometry(geometry);
    TestResizeObserver.reset();
    vi.stubGlobal("ResizeObserver", TestResizeObserver);
    try {
      render(<App />);
      const list = await screen.findByRole("log", { name: "Messages" });
      await waitFor(() => expect(document.getElementById("conversation-stage")).toHaveStyle({ "--composer-overlay-height": "100px" }));
      list.scrollTop = 652;
      fireEvent.scroll(list);

      geometry.overlay = 150;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));

      expect(list.scrollTop).toBe(1000);
      list.scrollTop = 651;
      fireEvent.scroll(list);
      geometry.overlay = 100;
      await act(async () => TestResizeObserver.resize(document.getElementById("composer-area")!));

      expect(list.scrollTop).toBe(601);
    } finally {
      restoreGeometry();
    }
  });

  it("reattaches geometry observation after returning from Settings", async () => {
    const geometry = { overlay: 100, viewport: 478, scrollHeight: 2000 };
    const restoreGeometry = mockMessageListGeometry(geometry);
    TestResizeObserver.reset();
    vi.stubGlobal("ResizeObserver", TestResizeObserver);
    try {
      render(<App />);
      await screen.findByRole("log", { name: "Messages" });
      fireEvent.click(screen.getByRole("button", { name: "Settings" }));
      fireEvent.click(screen.getByRole("button", { name: "Conversations" }));
      const list = await screen.findByRole("log", { name: "Messages" });
      await act(async () => TestResizeObserver.resize(list));
      list.scrollTop = 500;
      fireEvent.scroll(list);

      geometry.viewport = 378;
      await act(async () => TestResizeObserver.resize(list));

      expect(list.scrollTop).toBe(600);
    } finally {
      restoreGeometry();
    }
  });

  it("renders a narrow list without persisting its window clamp", async () => {
    localStorage.setItem(
      "peppy.layout.v1",
      JSON.stringify({ listWidth: 480, listCollapsed: false }),
    );
    const innerWidth = Object.getOwnPropertyDescriptor(window, "innerWidth");
    Object.defineProperty(window, "innerWidth", {
      configurable: true,
      value: 760,
    });
    try {
      render(<App />);
      await screen.findByText("Hello from Aurora");
      fireEvent.resize(window);
      const list = document.getElementById("thread-list")!;
      expect(Number.parseFloat(list.style.width)).toBeLessThanOrEqual(351);
      fireEvent.keyDown(
        screen.getByRole("separator", { name: "Resize composer" }),
        { key: "ArrowDown" },
      );
      expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({
        listWidth: 480,
      });
    } finally {
      if (innerWidth) Object.defineProperty(window, "innerWidth", innerWidth);
    }
  });

  it("falls back safely from corrupt persisted layout", async () => {
    localStorage.setItem("peppy.layout.v1", "not-json");
    expect(() => render(<App />)).not.toThrow();
    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("thread-list")).toBeVisible();
  });

  it("clamps a too-small saved composer height without persisting the display clamp", async () => {
    localStorage.setItem(
      "peppy.layout.v1",
      JSON.stringify({ listWidth: 280, listCollapsed: false, composerHeight: 72 }),
    );
    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(document.getElementById("handle-h2")).toHaveAttribute(
      "aria-valuenow",
      "96",
    );
    expect(localStorage.getItem("peppy.layout.v1")).toContain(
      '"composerHeight":72',
    );
  });

  it("puts the composer resize grip on the floating card over the message list", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const stage = document.getElementById("conversation-stage")!;
    const area = document.getElementById("composer-area")!;
    expect(stage).toContainElement(screen.getByRole("log", { name: "Messages" }));
    expect(stage).toContainElement(area);
    expect(area).toContainElement(
      screen.getByRole("separator", { name: "Resize composer" }),
    );
  });

  it("renders the recipient panel in the safe rail layer between messages and composer", async () => {
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() =>
      expect(bridge.load_state).toHaveBeenLastCalledWith("conv-new-1"),
    );
    const panel = screen.getByRole("region", { name: "Message recipients" });
    const stage = document.getElementById("conversation-stage")!;
    const layer = document.getElementById("recipient-rail-layer")!;
    const composer = document.getElementById("composer-area")!;
    expect(layer.parentElement).toBe(stage);
    expect(panel.parentElement).toBe(layer);
    expect(layer.previousElementSibling).toBe(document.getElementById("tabpanel-messages"));
    expect(layer.nextElementSibling).toBe(composer);
    expect(composer).not.toContainElement(panel);
  });

  it("restores a valid persisted recipient panel position", async () => {
    localStorage.setItem(
      "peppy.layout.v1",
      JSON.stringify({ listWidth: 320, recipientPosition: { x: 37, y: 53 } }),
    );
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() =>
      expect(bridge.load_state).toHaveBeenLastCalledWith("conv-new-1"),
    );
    const panel = screen.getByRole("region", { name: "Message recipients" });
    expect(panel).toHaveStyle({ left: "37px", top: "53px" });
    const savedLayout = localStorage.getItem("peppy.layout.v1");
    fireEvent.resize(window);
    expect(localStorage.getItem("peppy.layout.v1")).toBe(savedLayout);
  });

  it("defaults invalid recipient panel positions and preserves layout fields on keyboard movement", async () => {
    localStorage.setItem(
      "peppy.layout.v1",
      JSON.stringify({ listWidth: 320, recipientAnchor: "bottom-left", sibling: true, recipientPosition: { x: -1, y: 53 } }),
    );
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "+1 202 555 0100" } });
    fireEvent.keyDown(picker, { key: "Enter" });
    await waitFor(() =>
      expect(bridge.load_state).toHaveBeenLastCalledWith("conv-new-1"),
    );
    const panel = screen.getByRole("region", { name: "Message recipients" });
    expect(panel.style.left).not.toBe("-1px");
    fireEvent.keyDown(
      screen.getByRole("button", { name: "Move recipients panel" }),
      { key: "ArrowDown" },
    );
    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).toMatchObject({
        listWidth: 320,
        sibling: true,
        recipientPosition: expect.objectContaining({ x: expect.any(Number), y: expect.any(Number) }),
      });
      expect(JSON.parse(localStorage.getItem("peppy.layout.v1")!)).not.toHaveProperty("recipientAnchor");
    });
  });

  it("renders the recipient panel in the safe rail layer in a composer window", async () => {
    // jsdom does not supply PointerEvent coordinates without a constructor.
    vi.stubGlobal("PointerEvent", MouseEvent);
    openComposerWindow("aurora");
    host.conversations[0].messages = [];
    // A history-less draft is a new message: the host reports it as a compose intent that is also draft-only.
    host.save({ id: "", conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    render(<App />);
    const panel = await screen.findByRole("region", { name: "Message recipients" });
    const stage = document.getElementById("conversation-stage")!;
    const layer = document.getElementById("recipient-rail-layer")!;
    expect(layer.parentElement).toBe(stage);
    expect(panel.parentElement).toBe(layer);
    expect(layer.previousElementSibling).toBe(document.getElementById("tabpanel-messages"));
    expect(layer.nextElementSibling).toBe(document.getElementById("composer-area"));
    const grip = screen.getByRole("button", { name: "Move recipients panel" });
    const before = { left: panel.style.left, top: panel.style.top };
    const saved = localStorage.getItem("peppy.layout.v1");
    fireEvent.pointerDown(grip, {
      pointerId: 1,
      clientX: 10,
      clientY: 10,
    });
    fireEvent.pointerMove(grip, { pointerId: 1, clientX: 80, clientY: 60 });
    fireEvent.pointerCancel(grip, { pointerId: 1 });
    expect(panel.style.left).toBe(before.left);
    expect(panel.style.top).toBe(before.top);
    expect(localStorage.getItem("peppy.layout.v1")).toBe(saved);
  });

  it("collapses and restores the thread list with Enter and persists it", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const handle = document.getElementById("handle-h1")!;
    fireEvent.keyDown(handle, { key: "Enter" });
    expect(document.getElementById("thread-list")).toHaveAttribute(
      "data-collapsed",
      "true",
    );
    expect(localStorage.getItem("peppy.layout.v1")).toContain(
      '"listCollapsed":true',
    );
    fireEvent.keyDown(handle, { key: "Enter" });
    expect(document.getElementById("thread-list")).not.toHaveAttribute(
      "data-collapsed",
    );
  });

  it("uses the Conversations rail button to toggle the list", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const conversations = screen.getByRole("button", { name: "Conversations" });
    expect(conversations).toHaveAttribute("aria-expanded", "true");
    fireEvent.click(conversations);
    expect(conversations).toHaveAttribute("aria-expanded", "false");
    expect(document.getElementById("thread-list")).toHaveAttribute(
      "data-collapsed",
      "true",
    );
  });
});

describe("account ribbon action", () => {
  const origin = "https://example.test";
  const otherOrigin = "https://other.example.test";
  const signedOut = { available: false, signedIn: false, accountLabel: null, classification: null, entitlement: null, access: null, hasVault: false, resumable: false } as const;
  const pastDue = { kind: "read_only_past_due", severity: "error", deadline: null, manageUrl: "https://peppy.pro/account", dismissible: false, snoozeKey: "read_only_past_due:none" } as const;
  const billing = (provider: "apple" | "none") => ({ provider, manageableIn: provider === "apple" ? "app_store" : "none", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false }) as const;
  const appStoreAction = `${peppyCopy.account_read_only_past_due_action}, ${peppyCopy.store_manage_cta}`;
  let current: DesktopSnapshot;

  /* Enrolled native desktop on the given origin; `current` lets a later hint switch accounts. */
  const enrollAt = async (connectionOrigin: string) => {
    const snapshot = await fixtureBridge.load_state();
    current = { ...snapshot, activeConversationId: undefined, connection: { state: "connected", origin: connectionOrigin }, encryption: { state: "unlocked" } };
    vi.spyOn(bridge, "load_state").mockImplementation(async () => current);
    vi.spyOn(bridge, "hosted_account").mockResolvedValue(signedOut);
    vi.spyOn(bridge, "enrollment_discover").mockResolvedValue({ mode: "community", stage: "server" });
  };

  it("sends an Apple-billed recovery notice to App Store management, not the website", async () => {
    await enrollAt(origin);
    vi.spyOn(bridge, "account_access").mockResolvedValue({ kind: "notice", notice: pastDue });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue(billing("apple"));
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: true, website: true });
    const openStore = vi.spyOn(bridge, "open_store_subscriptions").mockResolvedValue(undefined);
    const openExternal = vi.spyOn(bridge, "open_external_url").mockResolvedValue(undefined);
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: appStoreAction }));
    await waitFor(() => expect(openStore).toHaveBeenCalledTimes(1));
    expect(openExternal).not.toHaveBeenCalled();
  });

  it("shows no ribbon action for a non-Apple account outside the website storefront", async () => {
    await enrollAt(origin);
    vi.spyOn(bridge, "account_access").mockResolvedValue({ kind: "notice", notice: pastDue });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue(billing("none"));
    const purchaseOptions = vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: true, website: false });
    render(<App />);
    await screen.findByText(peppyCopy.account_read_only_past_due_title);
    await waitFor(() => expect(purchaseOptions).toHaveBeenCalled());
    await act(async () => undefined);
    expect(document.getElementById("system-ribbon-action")).toBeNull();
  });

  it("shows no ribbon action until billing resolves", async () => {
    await enrollAt(origin);
    vi.spyOn(bridge, "account_access").mockResolvedValue({ kind: "notice", notice: pastDue });
    let answerBilling!: (value: ReturnType<typeof billing>) => void;
    vi.spyOn(bridge, "billing_summary").mockReturnValue(new Promise(resolve => { answerBilling = resolve; }));
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: true, website: true });
    render(<App />);
    await screen.findByText(peppyCopy.account_read_only_past_due_title);
    expect(document.getElementById("system-ribbon-action")).toBeNull();
    await act(async () => answerBilling(billing("apple")));
    expect(await screen.findByRole("button", { name: appStoreAction })).toBeInTheDocument();
  });

  it("keeps the App Store action when purchase options fail to load", async () => {
    await enrollAt(origin);
    vi.spyOn(bridge, "account_access").mockResolvedValue({ kind: "notice", notice: pastDue });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue(billing("apple"));
    vi.spyOn(bridge, "purchase_options").mockRejectedValue(new Error("unavailable"));
    render(<App />);
    expect(await screen.findByRole("button", { name: appStoreAction })).toBeInTheDocument();
  });

  it("refetches billing once a notice arrives after a transient billing failure", async () => {
    await enrollAt(origin);
    let answerNotice!: (value: { kind: "notice"; notice: typeof pastDue }) => void;
    const noticeReply = new Promise<{ kind: "notice"; notice: typeof pastDue }>(resolve => { answerNotice = resolve; });
    vi.spyOn(bridge, "account_access").mockReturnValue(noticeReply);
    const billingSummary = vi.spyOn(bridge, "billing_summary").mockRejectedValueOnce(new Error("offline")).mockResolvedValue(billing("apple"));
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: true, website: false });
    render(<App />);
    await waitFor(() => expect(billingSummary).toHaveBeenCalledTimes(1));
    await act(async () => answerNotice({ kind: "notice", notice: pastDue }));
    await screen.findByText(peppyCopy.account_read_only_past_due_title);
    await waitFor(() => expect(billingSummary).toHaveBeenCalledTimes(2));
    expect(await screen.findByRole("button", { name: appStoreAction })).toBeInTheDocument();
    expect(billingSummary).toHaveBeenCalledTimes(2);
  });

  it("does not show another account's billing facts while the new account's billing is pending", async () => {
    await enrollAt(origin);
    vi.spyOn(bridge, "account_access").mockResolvedValue({ kind: "notice", notice: pastDue });
    const pending: Array<(value: ReturnType<typeof billing>) => void> = [];
    vi.spyOn(bridge, "billing_summary")
      .mockResolvedValueOnce(billing("apple"))
      .mockImplementation(() => new Promise(resolve => { pending.push(resolve); }));
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: true, website: true });
    render(<App />);
    expect(await screen.findByRole("button", { name: appStoreAction })).toBeInTheDocument();

    await enrollAt(otherOrigin);
    await act(async () => hint?.());
    await screen.findByText(peppyCopy.account_read_only_past_due_title);
    await waitFor(() => expect(pending.length).toBeGreaterThan(0));
    expect(document.getElementById("system-ribbon-action")).toBeNull();

    await act(async () => pending.forEach(resolve => resolve(billing("apple"))));
    expect(await screen.findByRole("button", { name: appStoreAction })).toBeInTheDocument();
  });

  it("clears a failed App Store open when the account changes", async () => {
    await enrollAt(origin);
    vi.spyOn(bridge, "account_access").mockResolvedValue({ kind: "notice", notice: pastDue });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue(billing("apple"));
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: true, website: true });
    vi.spyOn(bridge, "open_store_subscriptions").mockRejectedValueOnce(new Error("denied"));
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: appStoreAction }));
    expect(await screen.findByText(peppyCopy.store_manage_failed)).toBeInTheDocument();

    await enrollAt(otherOrigin);
    await act(async () => hint?.());
    expect(await screen.findByRole("button", { name: appStoreAction })).toBeInTheDocument();
    expect(screen.queryByText(peppyCopy.store_manage_failed)).not.toBeInTheDocument();
  });
});

describe("hosted titlebar account link", () => {
  const accountUrl = "https://account.example.com/account";
  const linkName = "Account (opens in a new tab)";
  const pastDue = { kind: "read_only_past_due", severity: "error", deadline: null, manageUrl: accountUrl, dismissible: false, snoozeKey: "read_only_past_due:none" } as const;
  const grace = { kind: "payment_failed_grace", severity: "warning", deadline: null, manageUrl: accountUrl, dismissible: true, snoozeKey: "payment_failed_grace:none" } as const;
  const hostedBrowser = { hostKind: "browser", fixedOrigin: "https://app.example.com", accountUrl, hostedDeployment: true } as const;

  it.each([
    ["an active account", { kind: "none" }],
    ["a failed payment in its grace period", { kind: "notice", notice: grace }],
  ] as const)("links the hosted browser app to the account website for %s", async (_case, access) => {
    vi.spyOn(bridge, "account_access").mockResolvedValue(access);
    render(<App {...hostedBrowser} />);
    await screen.findByText("Hello from Aurora");
    const link = await screen.findByRole("link", { name: linkName });
    expect(link).toHaveAttribute("id", "titlebar-account-link");
    expect(link).toHaveAttribute("href", accountUrl);
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(document.getElementById("desktop-titlebar")).toContainElement(link);
  });

  it.each([
    ["the account is read-only", hostedBrowser, { kind: "notice", notice: pastDue }],
    ["the server reports no account access", hostedBrowser, { kind: "unsupported" }],
    ["account access is not known yet", hostedBrowser, { kind: "temporarily_unavailable" }],
    ["a community server serves the browser app", { ...hostedBrowser, hostedDeployment: false }, { kind: "none" }],
    ["no account URL is configured", { ...hostedBrowser, accountUrl: undefined }, { kind: "none" }],
    ["it runs as the desktop app", { accountUrl, hostedDeployment: true }, { kind: "none" }],
  ] as const)("shows no account link when %s", async (_case, props, access) => {
    const accountAccess = vi.spyOn(bridge, "account_access").mockResolvedValue(access);
    render(<App {...props} />);
    await screen.findByText("Hello from Aurora");
    await waitFor(() => expect(accountAccess).toHaveBeenCalled());
    await act(async () => undefined);
    expect(screen.queryByRole("link", { name: linkName })).not.toBeInTheDocument();
  });
});

describe("development fixture bridge", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("runs the new-recipient flow in fixture mode with assigned draft identity", async () => {
    const save = vi.spyOn(fixtureBridge, "save_draft");
    render(<App />);
    const omni = await screen.findByRole("combobox", { name: "Search Peppy" });
    fireEvent.change(omni, { target: { value: "+1 202 555 0199" } });
    fireEvent.click(await screen.findByText("Start conversation with (202) 555-0199"));
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    const assigned = await save.mock.results[0].value;
    expect(assigned.conversationId).not.toBe("");
    type("fixture text");
    await waitFor(() => expect(save).toHaveBeenCalledTimes(2));
    expect(save.mock.calls[1][0]).toMatchObject({
      id: assigned.id,
      conversationId: assigned.conversationId,
      expectedRevision: "1",
      text: "fixture text",
    });
    await waitFor(() =>
      expect(screen.queryByRole("alert")).not.toBeInTheDocument(),
    );
    expect(
      within(document.getElementById("thread-list")!).getByRole("button", {
        name: /^\(202\) 555-0199/,
      }),
    ).toHaveAttribute("data-conversation-id", assigned.conversationId);
  });
});

describe("display-only contact names", () => {
  it("shows resolved names and photos without changing stored names or recipient IDs", async () => {
    host.conversations.push({
      ...conversationWireDefaults,
      id: "ada",
      name: "+12025550100",
      preview: "Ping",
      unread: 0,
      participants: ["+12025550100"],
      messages: [{ id: "m-ada", revision: "1", sender: "other", body: "Ping", timestamp: "now", attachments: [] }],
    });
    host.contactResolution = {
      "+12025550100": { contactId: "c1", bookId: "b1", displayName: "Ada Lovelace", photoDataUrl: "data:image/jpeg;base64,AA==" },
    };
    render(<App />);
    const row = await screen.findByText("Ada Lovelace");
    const avatar = row.closest("[data-conversation-row]")?.querySelector("[data-avatar-color]");
    expect(avatar?.querySelector("img")).toHaveAttribute("src", "data:image/jpeg;base64,AA==");
    expect(avatar).toHaveAttribute("data-avatar-color", String(paletteIndex("+12025550100")));
    expect(host.conversations.find((c) => c.id === "ada")?.name).toBe("+12025550100");
    // Unresolved conversations keep their stored names.
    expect(document.querySelector('[data-conversation-id="aurora"]')).toHaveTextContent("Aurora");
  });

  it("uses person and group identities from raw conversation addresses", async () => {
    host.conversations.push(
      { ...conversationWireDefaults, id: "short-code", name: "5556", preview: "Ping", unread: 0, messages: [] },
      { ...conversationWireDefaults, id: "unresolved-number", name: "+18015551234", preview: "Ping", unread: 0, participants: ["+18015551234"], messages: [] },
      {
        ...conversationWireDefaults,
        id: "group-addresses",
        name: "+18015551234, +15555550199",
        preview: "Group ping",
        unread: 0,
        participants: ["+18015551234", "+15555550199"],
        messages: [],
      },
    );
    render(<App />);
    await waitFor(() => expect(document.querySelector('[data-conversation-id="short-code"] [data-avatar-color]')).toBeInTheDocument());
    expect(document.querySelector('[data-conversation-id="short-code"] [data-avatar-color]')).toHaveAttribute("data-avatar-kind", "person");
    expect(document.querySelector('[data-conversation-id="unresolved-number"] [data-avatar-color]')).toHaveAttribute("data-avatar-kind", "person");
    const groupAvatar = document.querySelector('[data-conversation-id="group-addresses"] [data-avatar-color]');
    expect(groupAvatar).toHaveAttribute("data-avatar-kind", "group");
    expect(groupAvatar).toHaveAttribute(
      "data-avatar-color",
      String(paletteIndex(conversationAvatar({ id: "group-addresses", name: "+18015551234, +15555550199", participants: ["+18015551234", "+15555550199"] }).seed)),
    );

    fireEvent.click(document.querySelector('[data-conversation-id="group-addresses"]')!);
    await waitFor(() => expect(document.querySelector("#thread-contact-avatar [data-avatar-color]")).toHaveAttribute("data-avatar-color", groupAvatar?.getAttribute("data-avatar-color")));
  });

  it("starts a message to a contact phone that has no conversation, using the phone address", async () => {
    vi.spyOn(bridge, "search_contact_recipients").mockResolvedValue([
      { address: "+12025550160", bookId: "book-phone", displayName: "Sol Rivera", number: "+12025550160", label: "mobile", normalized: true, contactId: "c-sol", phoneId: "p1" },
      { address: "+12025550161", bookId: "book-phone", displayName: "Sol Rivera", number: "+12025550161", label: "work", normalized: true, contactId: "c-sol", phoneId: "p2" },
    ]);
    const save = vi.mocked(bridge.save_draft);
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    await waitFor(() => expect(save).toHaveBeenCalledOnce());
    save.mockClear();
    fireEvent.change(picker, { target: { value: "Sol" } });
    const work = await screen.findByText("work · (202) 555-0161");
    expect(screen.getByText("mobile · (202) 555-0160")).toBeInTheDocument();
    fireEvent.mouseDown(work.closest("li")!);
    await waitFor(() => expect(save).toHaveBeenCalled());
    expect(save.mock.calls[0][0].recipientIds).toEqual(["+12025550161"]);
  });

  it("does not restore an already resolved picked contact after its next snapshot deletes it", async () => {
    const address = "+12025550160";
    host.contactResolution = { [address]: { bookId: "book-phone", contactId: "c-sol", displayName: "Sol Rivera", photoDataUrl: "data:image/jpeg;base64,AA==" } };
    vi.spyOn(bridge, "search_contact_recipients").mockResolvedValue([
      { address, bookId: "book-phone", displayName: "Sol Rivera", number: address, label: "mobile", normalized: true, contactId: "c-sol", phoneId: "p1" },
    ]);
    render(<App />);
    fireEvent.click(await findNewConversationAction());
    const picker = await screen.findByLabelText("Recipients");
    fireEvent.change(picker, { target: { value: "Sol" } });
    fireEvent.mouseDown((await screen.findByText("mobile · (202) 555-0160")).closest("li")!);
    await waitFor(() => expect(screen.getByText("Sol Rivera")).toBeInTheDocument());

    host.contactResolution = undefined;
    await act(async () => hint?.());
    await waitFor(() => expect(within(screen.getByRole("region", { name: "Message recipients" })).getByText("(202) 555-0160")).toBeInTheDocument());
    expect(screen.queryByText("Sol Rivera")).not.toBeInTheDocument();
  });

  it("maps each contact result to its book, contact, and phone row identity", async () => {
    vi.spyOn(bridge, "search_contact_recipients").mockResolvedValue([
      { address: "+12025550160", bookId: "book-a", displayName: "Ada", number: "+12025550160", normalized: true, contactId: "contact-a", phoneId: "phone-a" },
      { address: "+12025550160", bookId: "book-b", displayName: "Ada Lovelace", number: "+12025550160", normalized: true, contactId: "contact-b", phoneId: "phone-b" },
    ]);

    await expect(searchRecipientSuggestions("Ada")).resolves.toEqual([
      expect.objectContaining({ id: "+12025550160", rowId: '["book-a","contact-a","phone-a"]' }),
      expect.objectContaining({ id: "+12025550160", rowId: '["book-b","contact-b","phone-b"]' }),
    ]);
  });

  it("shows one suggestion when two books hold the same name for a number", async () => {
    vi.spyOn(bridge, "search_contact_recipients").mockResolvedValue([
      { address: "+12025550160", bookId: "book-a", displayName: "Ada", number: "+12025550160", normalized: true, contactId: "contact-a", phoneId: "phone-a" },
      { address: "+12025550160", bookId: "book-b", displayName: "Ada", number: "+12025550160", normalized: true, contactId: "contact-b", phoneId: "phone-b" },
    ]);

    await expect(searchRecipientSuggestions("Ada")).resolves.toEqual([
      expect.objectContaining({ id: "+12025550160", label: "Ada", source: null }),
    ]);
  });

  it("resolves phone-number notification titles in the feed only for display", async () => {
    host.notifications = [{
      target: { sourceDeviceId: "phone-1", notificationKey: "k1", lifetime: "1" },
      packageName: "com.example.chat", appName: "Chat", title: "+12025550100", text: "Lunch?",
      postedAt: Date.now(), dismissible: true, seen: false, dismissalPending: false,
    }];
    host.contactResolution = { "+12025550100": { contactId: "c1", bookId: "b1", displayName: "Ada Lovelace" } };
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    expect(await screen.findByText("Ada Lovelace")).toBeInTheDocument();
    expect(host.notifications[0].title).toBe("+12025550100");
  });
});

describe("notification bulk dismissal", () => {
  const notification = (index: number, overrides: Partial<DesktopSnapshot["notifications"][number]> = {}) => ({
    target: { sourceDeviceId: "phone-1", notificationKey: `notification-${index}`, lifetime: "1" },
    packageName: "com.example.chat",
    appName: "Chat",
    title: `Message ${index}`,
    text: "Body",
    postedAt: Date.now() - index,
    dismissible: true,
    seen: false,
    dismissalPending: false,
    ...overrides,
  });

  it("hides bulk dismissal while notifications are locked", async () => {
    host.encryption = { state: "locked" };
    host.notifications = [notification(1)];
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    expect(screen.queryByRole("button", { name: "Dismiss all" })).not.toBeInTheDocument();
    expect(screen.getByText("Sync is locked")).toBeInTheDocument();
  });

  it("removes the thread header for notifications and restores it for conversations", async () => {
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    expect(document.getElementById("thread-pane-header")).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Notifications" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Conversations" }));
    expect(document.getElementById("thread-pane-header")).toBeInTheDocument();
  });

  it("disables bulk dismissal when unlocked notifications are all pending, nondismissible, or muted", async () => {
    host.notifications = [
      notification(1, { dismissalPending: true }),
      notification(2, { dismissible: false }),
      notification(3, { packageName: "com.example.mail" }),
    ];
    host.appFilters = [{ sourceDeviceId: "phone-1", packageName: "com.example.mail", appName: "Mail", muted: true }];
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    expect(screen.getByRole("button", { name: "Dismiss all" })).toBeDisabled();
  });

  it("labels more than one hundred eligible notifications and sends at most one hundred in one call", async () => {
    host.notifications = Array.from({ length: 101 }, (_, index) => notification(index));
    const request = deferred<{ target: DesktopSnapshot["notifications"][number]["target"]; outcome: "recorded" }[]>();
    const dismiss = vi.spyOn(bridge, "dismiss_notifications").mockReturnValue(request.promise);
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    const bulk = screen.getByRole("button", { name: "Dismiss up to 100" });
    fireEvent.click(bulk);
    expect(dismiss).toHaveBeenCalledTimes(1);
    expect(dismiss.mock.calls[0][0]).toHaveLength(100);
    expect(screen.getAllByRole("article")).toHaveLength(1);
    request.resolve(dismiss.mock.calls[0][0].map(target => ({ target, outcome: "recorded" as const })));
    await waitFor(() => expect(screen.getByRole("button", { name: "Dismiss all" })).toBeEnabled());
    expect(dismiss).toHaveBeenCalledTimes(1);
  });

  it("labels exactly one hundred eligible notifications as dismiss all", async () => {
    host.notifications = Array.from({ length: 100 }, (_, index) => notification(index));
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));

    expect(screen.getByRole("button", { name: "Dismiss all" })).toBeEnabled();
  });

  it("calls, refreshes, and positions the eligible bulk action in the toolbar", async () => {
    host.notifications = [notification(1), notification(2)];
    const dismiss = vi.spyOn(bridge, "dismiss_notifications").mockImplementation(async targets => targets.map(target => ({ target, outcome: "recorded" as const })));
    const load = vi.mocked(bridge.load_state);
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    const bulk = screen.getByRole("button", { name: "Dismiss all" });
    expect(bulk.closest("#notifications-toolbar")).not.toBeNull();
    const initialLoads = load.mock.calls.length;
    fireEvent.click(bulk);
    await waitFor(() => expect(dismiss).toHaveBeenCalledTimes(1));
    expect(dismiss.mock.calls[0][0]).toHaveLength(2);
    await waitFor(() => expect(load.mock.calls.length).toBeGreaterThan(initialLoads));
  });

  it("returns the rows and shows a bulk dismissal failure with Try again", async () => {
    host.notifications = [notification(1), notification(2)];
    vi.spyOn(bridge, "dismiss_notifications").mockRejectedValue(new Error("offline"));
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    fireEvent.click(screen.getByRole("button", { name: "Dismiss all" }));
    expect(await screen.findByText("Couldn't dismiss 2 notifications. Peppy couldn't save this.")).toBeVisible();
    expect(screen.getAllByRole("article")).toHaveLength(2);
    expect(document.getElementById("notifications-action-notice-action")).toHaveTextContent("Try again");
  });

  it("clears a bulk dismissal error before a successful retry", async () => {
    host.notifications = [notification(1), notification(2)];
    const dismiss = vi.spyOn(bridge, "dismiss_notifications")
      .mockRejectedValueOnce(new Error("offline"))
      .mockImplementationOnce(async targets => targets.map(target => ({ target, outcome: "recorded" as const })));
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Notifications/ }));
    fireEvent.click(screen.getByRole("button", { name: "Dismiss all" }));
    expect(await screen.findByText("Couldn't dismiss 2 notifications. Peppy couldn't save this.")).toBeVisible();

    fireEvent.click(document.getElementById("notifications-action-notice-action")!);
    await waitFor(() => expect(dismiss).toHaveBeenCalledTimes(2));
    expect(screen.queryByText("Couldn't dismiss 2 notifications. Peppy couldn't save this.")).not.toBeInTheDocument();
  });
});

describe("desktop app lock", () => {
  const lockedSnapshot = (errorCode: string): DesktopSnapshot => ({
    ...host.load(),
    connection: { state: "offline", origin: "https://example.test", errorCode },
  });

  it("defaults the password requirement off and never renders a password field", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const checkbox = await screen.findByRole("switch", { name: "Require a password when Peppy starts" });
    expect(checkbox).not.toBeChecked();
    expect(document.querySelector("input[type=\"password\"]")).toBeNull();
    expect(screen.getByText(/Changes apply the next time Peppy starts/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Lock now" })).not.toBeInTheDocument();
  });

  it("enables the requirement only through the native prompt and reflects the fresh status", async () => {
    const setLock = vi.spyOn(bridge, "set_app_lock").mockResolvedValue(true);
    vi.spyOn(bridge, "get_app_lock_status")
      .mockResolvedValueOnce({ enabled: false, locked: false, storageAvailable: true, pending: false })
      .mockResolvedValueOnce({ enabled: true, locked: false, storageAvailable: true, pending: false });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const checkbox = await screen.findByRole("switch", { name: "Require a password when Peppy starts" });
    fireEvent.click(checkbox);
    await waitFor(() => expect(setLock).toHaveBeenCalledWith(true));
    await waitFor(() => expect(screen.getByRole("switch", { name: "Require a password when Peppy starts" })).toBeChecked());
    expect(document.querySelector("input[type=\"password\"]")).toBeNull();
  });

  it("keeps the prior setting when the native prompt is cancelled", async () => {
    const setLock = vi.spyOn(bridge, "set_app_lock").mockResolvedValue(false);
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const checkbox = await screen.findByRole("switch", { name: "Require a password when Peppy starts" });
    fireEvent.click(checkbox);
    await waitFor(() => expect(setLock).toHaveBeenCalledWith(true));
    expect(await screen.findByText("The password requirement was not changed.")).toBeInTheDocument();
    expect(screen.getByRole("switch", { name: "Require a password when Peppy starts" })).not.toBeChecked();
  });

  it("disables the control and explains storage failure when secure storage is unavailable", async () => {
    vi.spyOn(bridge, "get_app_lock_status").mockResolvedValue({ enabled: false, locked: false, storageAvailable: false, pending: false });
    render(<App />);
    await screen.findByText("Hello from Aurora");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("switch", { name: "Require a password when Peppy starts" })).toBeDisabled();
    expect(screen.getByText("Secure storage is unavailable, so this setting cannot be changed.")).toBeInTheDocument();
  });

  it("replaces the shell with a plain lock screen that shows no host data until unlocked", async () => {
    vi.mocked(bridge.load_state).mockResolvedValueOnce(lockedSnapshot("app-locked"));
    const unlock = vi.spyOn(bridge, "unlock_app").mockResolvedValue(true);
    render(<App />);
    expect(await screen.findByRole("heading", { name: "Peppy is locked" })).toBeInTheDocument();
    expect(screen.queryByText("Hello from Aurora")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Settings" })).not.toBeInTheDocument();
    expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Unlock" }));
    expect(await screen.findByText("Hello from Aurora")).toBeInTheDocument();
    expect(unlock).toHaveBeenCalledOnce();
    expect(screen.queryByRole("heading", { name: "Peppy is locked" })).not.toBeInTheDocument();
  });

  it("stays locked when the native unlock is cancelled or rejected", async () => {
    vi.mocked(bridge.load_state).mockResolvedValue(lockedSnapshot("app-locked"));
    const unlock = vi.spyOn(bridge, "unlock_app").mockResolvedValue(false);
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Unlock" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Peppy could not unlock.");
    expect(unlock).toHaveBeenCalledOnce();
    expect(bridge.load_state).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("heading", { name: "Peppy is locked" })).toBeInTheDocument();
  });

  it("shows a storage recovery message instead of an unlock action when secure storage fails", async () => {
    vi.mocked(bridge.load_state).mockResolvedValue(lockedSnapshot("secure-store-unavailable"));
    const unlock = vi.spyOn(bridge, "unlock_app").mockResolvedValue(true);
    render(<App />);
    expect(await screen.findByRole("heading", { name: "Peppy cannot check its lock" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Unlock" })).not.toBeInTheDocument();
    expect(screen.queryByText(/wrong password|incorrect password|server/i)).not.toBeInTheDocument();
    expect(screen.queryByText("Hello from Aurora")).not.toBeInTheDocument();
    expect(unlock).not.toHaveBeenCalled();
  });

  it("shows the checking lock screen, then refreshes status and focuses Unlock when it resolves", async () => {
    const initialStatus = deferred<{ enabled: boolean; locked: boolean; storageAvailable: boolean; pending: boolean }>();
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    vi.spyOn(bridge, "get_app_lock_status")
      .mockReturnValueOnce(initialStatus.promise)
      .mockResolvedValueOnce({ enabled: true, locked: true, storageAvailable: true, pending: false });
    vi.mocked(bridge.load_state)
      .mockResolvedValueOnce(lockedSnapshot("app-lock-checking"))
      .mockResolvedValueOnce(lockedSnapshot("app-locked"))
      .mockResolvedValue(host.load());

    render(<App />);
    expect(await screen.findByRole("heading", { name: "Checking Peppy's lock" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Unlock" })).toBeDisabled();

    await act(async () => { hint?.(); });
    const unlock = await screen.findByRole("button", { name: "Unlock" });
    await waitFor(() => expect(unlock).toHaveFocus());
    await waitFor(() => expect(bridge.get_app_lock_status).toHaveBeenCalledTimes(2));

    initialStatus.resolve({ enabled: false, locked: false, storageAvailable: true, pending: false });
    await act(async () => undefined);
    expect(unlock).toBeEnabled();

    await act(async () => { hint?.(); });
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    expect(screen.getByRole("switch", { name: "Require a password when Peppy starts" })).toBeChecked();
  });

  it("starts a fresh app lock check when storage retry is selected", async () => {
    vi.mocked(bridge.load_state)
      .mockResolvedValueOnce(lockedSnapshot("secure-store-unavailable"))
      .mockResolvedValue(lockedSnapshot("app-lock-checking"));
    const retry = vi.spyOn(bridge, "retry_app_lock_check").mockResolvedValue({ enabled: false, locked: true, storageAvailable: true, pending: true });

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));

    await waitFor(() => expect(retry).toHaveBeenCalledOnce());
    expect(await screen.findByRole("heading", { name: "Checking Peppy's lock" })).toBeInTheDocument();
  });

  it("refreshes pending startup status after the first healthy snapshot", async () => {
    vi.spyOn(bridge, "get_app_lock_status")
      .mockResolvedValueOnce({ enabled: false, locked: true, storageAvailable: true, pending: true })
      .mockResolvedValueOnce({ enabled: true, locked: false, storageAvailable: true, pending: false });

    render(<App />);
    await screen.findByText("Hello from Aurora");

    await waitFor(() => expect(bridge.get_app_lock_status).toHaveBeenCalledTimes(2));
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    const checkbox = screen.getByRole("switch", { name: "Require a password when Peppy starts" });
    expect(checkbox).toBeChecked();
    expect(checkbox).toBeEnabled();
  });

  it("refreshes pending retry status after an immediate unlocked snapshot", async () => {
    vi.mocked(bridge.load_state)
      .mockResolvedValueOnce(lockedSnapshot("secure-store-unavailable"))
      .mockResolvedValue(host.load());
    vi.spyOn(bridge, "get_app_lock_status")
      .mockResolvedValueOnce({ enabled: false, locked: true, storageAvailable: false, pending: false })
      .mockResolvedValueOnce({ enabled: true, locked: false, storageAvailable: true, pending: false });
    vi.spyOn(bridge, "retry_app_lock_check").mockResolvedValue({ enabled: false, locked: true, storageAvailable: true, pending: true });

    render(<App />);
    await waitFor(() => expect(bridge.get_app_lock_status).toHaveBeenCalledTimes(1));
    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));

    await waitFor(() => expect(bridge.get_app_lock_status).toHaveBeenCalledTimes(2));
    const checkbox = screen.getByRole("switch", { name: "Require a password when Peppy starts" });
    expect(checkbox).toBeChecked();
    expect(checkbox).toBeEnabled();
  });

  it("never applies the local app lock in the browser host", async () => {
    vi.mocked(bridge.load_state).mockResolvedValue({ ...lockedSnapshot("app-locked"), mode: "browser", desktop: undefined });
    const status = vi.spyOn(bridge, "get_app_lock_status");
    render(<App hostKind="browser" fixedOrigin="https://community.example" />);
    await screen.findByRole("button", { name: "Settings" });
    expect(screen.queryByRole("heading", { name: "Peppy is locked" })).not.toBeInTheDocument();
    expect(status).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.queryByRole("switch", { name: "Require a password when Peppy starts" })).not.toBeInTheDocument();
  });
});

describe("vault shared secret reveal", () => {
  it("shows the generic fallback, not the raw native message, for an unknown reveal error", async () => {
    vi.mocked(bridge.load_state).mockResolvedValue({
      ...host.load(),
      deviceRole: "owner",
      connection: { state: "connected", origin: "https://example.test" },
    });
    const reveal = vi.spyOn(bridge, "reveal_vault_secret").mockRejectedValue(
      Object.assign(new Error("raw keychain detail /private/secret"), { code: "keychain-unexpected" }),
    );
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Show vault shared secret" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The native operation failed. Your edits remain in this window.",
    );
    expect(reveal).toHaveBeenCalledOnce();
    expect(screen.queryByText(/raw keychain detail/)).not.toBeInTheDocument();
  });
});

describe("theme persistence and window sync (M26)", () => {
  const LAYOUT_KEY = "peppy.layout.v1";
  const shell = () => document.getElementById("desktop-shell");
  const chooseTheme = (theme: "light" | "dark" | "system") => {
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.change(screen.getByLabelText("Theme"), { target: { value: theme } });
  };
  const storedLayout = () => JSON.parse(localStorage.getItem(LAYOUT_KEY) ?? "{}") as Record<string, unknown>;
  const otherWindowWrites = (newValue: string | null) => act(() => {
    window.dispatchEvent(new StorageEvent("storage", { key: LAYOUT_KEY, newValue }));
  });

  it("keeps a chosen Light theme on the document and body, and sibling layout keys across remount", async () => {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ composerHeight: 128 }));
    const first = render(<App />);
    await screen.findByText("Hello from Aurora");

    chooseTheme("light");

    expect(shell()).toHaveClass("theme-light");
    expect(document.documentElement).toHaveClass("theme-light");
    expect(document.body).toHaveClass("theme-light");
    expect(storedLayout()).toMatchObject({ theme: "light", composerHeight: 128 });
    first.unmount();
    expect(document.documentElement).not.toHaveClass("theme-light");
    expect(document.body).not.toHaveClass("theme-light");

    render(<App />);
    await screen.findByText("Hello from Aurora");
    expect(shell()).toHaveClass("theme-light");
    expect(document.documentElement).toHaveClass("theme-light");
    expect(document.body).toHaveClass("theme-light");
  });

  it("follows another window's theme change without writing it back", async () => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    const setItem = vi.spyOn(localStorage, "setItem");

    otherWindowWrites(JSON.stringify({ theme: "dark", composerHeight: 140 }));

    expect(shell()).toHaveClass("theme-dark");
    expect(document.documentElement).toHaveClass("theme-dark");
    expect(document.body).toHaveClass("theme-dark");
    expect(setItem.mock.calls.filter(([key]) => key === LAYOUT_KEY)).toEqual([]);
  });

  it.each([
    ["an unknown theme", JSON.stringify({ theme: "purple" })],
    ["a non-string theme", JSON.stringify({ theme: 1 })],
    ["corrupt layout JSON", "not-json"],
  ])("defaults to the system theme for %s", async (_description, layout) => {
    localStorage.setItem(LAYOUT_KEY, layout);
    render(<App />);
    await screen.findByText("Hello from Aurora");

    expect(shell()).toHaveClass("theme-system");
    expect(document.documentElement).toHaveClass("theme-system");
    expect(document.body).toHaveClass("theme-system");
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.getByLabelText("Theme")).toHaveValue("system");
  });

  it.each([
    ["an unknown theme", JSON.stringify({ theme: "neon" })],
    ["corrupt layout JSON", "{"],
    ["a cleared layout", null],
  ])("keeps the current theme when another window writes %s", async (_description, newValue) => {
    render(<App />);
    await screen.findByText("Hello from Aurora");
    chooseTheme("dark");

    otherWindowWrites(newValue);

    expect(shell()).toHaveClass("theme-dark");
    expect(screen.getByLabelText("Theme")).toHaveValue("dark");
  });
});
