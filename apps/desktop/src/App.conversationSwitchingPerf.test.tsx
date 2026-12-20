import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App, activateCachedConversation, mergeConversationOnlySnapshot } from "./App";
import {
  bridge,
  fixtureBridge,
  type AttachmentView,
  type ConversationView,
  type DesktopSnapshot,
  type MessageView,
} from "./bridge/bridge";
import { deferred, openComposerWindow } from "./test-support/appFixtures";

class ImmediateVisibleObserver {
  private readonly callback: IntersectionObserverCallback;
  constructor(callback: IntersectionObserverCallback) {
    this.callback = callback;
  }
  observe(target: Element) {
    const rect = {
      width: 120,
      height: 120,
      top: 10,
      bottom: 130,
      left: 0,
      right: 120,
      x: 0,
      y: 10,
      toJSON() {},
    };
    this.callback(
      [
        {
          target,
          isIntersecting: true,
          intersectionRatio: 1,
          boundingClientRect: rect,
          intersectionRect: rect,
        } as unknown as IntersectionObserverEntry,
      ],
      this as unknown as IntersectionObserver,
    );
  }
  unobserve() {}
  disconnect() {}
  takeRecords() {
    return [];
  }
}

const makeMessage = (id: string, body: string, overrides: Partial<MessageView> = {}): MessageView => ({
  id,
  revision: "1",
  sender: "other",
  body,
  timestamp: "1788434460000",
  attachments: [],
  ...overrides,
});

const makeConversation = (
  id: string,
  name: string,
  participants: string[],
  messages: MessageView[],
): ConversationView => ({
  id,
  name,
  participants,
  preview: messages.at(-1)?.body ?? "No messages",
  unread: 0,
  recipientlessDraft: false,
  draftOnly: false,
  composeIntent: false,
  pinned: false,
  folder: "inbox",
  canUnblock: false,
  messages,
  hasOlderMessages: false,
});

describe("App conversation switching performance & caching", () => {
  let baseSnapshot: DesktopSnapshot;
  let stateListener: (() => void) | undefined;
  let hydratePreviewDescriptor: PropertyDescriptor | undefined;

  beforeEach(async () => {
    vi.restoreAllMocks();
    hydratePreviewDescriptor = Object.getOwnPropertyDescriptor(bridge, "hydrate_media_preview");
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
    const raw = structuredClone(await fixtureBridge.load_state());
    const convA = makeConversation(
      "conv-a",
      "+12025550101",
      ["+12025550101"],
      [makeMessage("msg-a-1", "First message from Alice"), makeMessage("msg-a-2", "Second message from Alice")],
    );
    const convB = makeConversation(
      "conv-b",
      "+12025550102",
      ["+12025550102"],
      [makeMessage("msg-b-1", "Hello from Bob")],
    );
    const convC = makeConversation(
      "conv-c",
      "+12025550103",
      ["+12025550103"],
      [makeMessage("msg-c-1", "Hello from Carol")],
    );
    baseSnapshot = {
      ...raw,
      mode: "native",
      sessionScopeId: "session-alpha",
      connection: { state: "connected", origin: "https://peppy.example" },
      encryption: { state: "unlocked", profileFingerprint: "fp-alpha" },
      activeConversationId: "conv-a",
      conversations: [convA, convB, convC],
      contactResolution: {
        "+12025550101": { contactId: "c-1", bookId: "book-1", displayName: "Alice Adams" },
        "+12025550102": { contactId: "c-2", bookId: "book-1", displayName: "Bob Baker" },
        "+12025550103": { contactId: "c-3", bookId: "book-1", displayName: "Carol Clark" },
      },
      contactNameConflicts: ["+12025550103"],
      toneOverrides: { "+12025550101": 12 },
    };
    stateListener = undefined;
    vi.spyOn(bridge, "subscribe").mockImplementation((listener) => {
      stateListener = listener;
      return () => {
        if (stateListener === listener) stateListener = undefined;
      };
    });
    vi.spyOn(bridge, "subscribe_drafts").mockImplementation(() =>
      Object.assign(() => undefined, { ready: Promise.resolve() }),
    );
    vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => undefined);
    vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => undefined);
    vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
    vi.spyOn(bridge, "mark_seen").mockResolvedValue();
    vi.spyOn(bridge, "get_app_lock_status").mockResolvedValue({
      enabled: false,
      locked: false,
      storageAvailable: true,
      pending: false,
    });
    vi.spyOn(bridge, "billing_summary").mockResolvedValue({
      provider: "none",
      manageableIn: "website",
      planActive: true,
      storagePacks: 0,
      storageRenewsWithoutPlan: false,
      deletionPending: false,
    });
    vi.spyOn(bridge, "purchase_options").mockResolvedValue({ appStore: false, website: true });
    vi.spyOn(bridge, "notification_reply_recoveries").mockResolvedValue({
      sessionGeneration: "gen-1",
      items: [],
    });
  });

  afterEach(() => {
    cleanup();
    localStorage.clear();
    window.history.replaceState({}, "", "/");
    vi.restoreAllMocks();
    if (hydratePreviewDescriptor) Object.defineProperty(bridge, "hydrate_media_preview", hydratePreviewDescriptor);
    else Reflect.deleteProperty(bridge, "hydrate_media_preview");
    vi.unstubAllGlobals();
  });

  const buildFullSnapshot = (activeId = "conv-a"): DesktopSnapshot => {
    const clone = structuredClone(baseSnapshot);
    clone.activeConversationId = activeId;
    clone.conversations = clone.conversations.map((conversation) =>
      conversation.id === activeId ? conversation : { ...conversation, messages: [] },
    );
    return clone;
  };

  it("rechecks the current draft after a reply claim completes", async () => {
    const claim = deferred<boolean>();
    vi.spyOn(bridge, "load_state").mockResolvedValue(buildFullSnapshot());
    vi.mocked(bridge.notification_reply_recoveries!).mockResolvedValue({
      sessionGeneration: "gen-1",
      items: [{ id: "reply-1", conversationId: "conv-a", body: "é", reason: "needs-route-choice", state: "ready" }],
    });
    vi.spyOn(bridge, "claim_notification_reply_restore").mockReturnValue(claim.promise);
    const release = vi.spyOn(bridge, "release_notification_reply_restore").mockResolvedValue();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Unsent replies (1)" }));
    fireEvent.click(screen.getByRole("button", { name: "Add to draft" }));
    const composer = document.getElementById("composer-textarea") as HTMLTextAreaElement;
    fireEvent.change(composer, { target: { value: "x".repeat(64 * 1024) } });
    await act(async () => claim.resolve(true));
    await waitFor(() => expect(release).toHaveBeenCalledTimes(1));
    expect(await screen.findByRole("alert")).toHaveTextContent("too long to combine");
    expect(composer.value).toBe("x".repeat(64 * 1024));
  });

  it("waits for both startup listeners before reading the current draft", async () => {
    const stateReady = deferred<void>();
    const draftReady = deferred<void>();
    let startupHint: (() => void) | undefined;
    vi.mocked(bridge.subscribe).mockImplementation((listener) => {
      startupHint = listener;
      return Object.assign(() => undefined, { ready: stateReady.promise });
    });
    vi.mocked(bridge.subscribe_drafts!).mockReturnValue(Object.assign(() => undefined, { ready: draftReady.promise }));
    let text = "old draft";
    const load = vi.spyOn(bridge, "load_state").mockImplementation(async () => ({
      ...buildFullSnapshot(),
      draft: { id: "draft-a", conversationId: "conv-a", text, recipientIds: [], attachmentIds: [], revision: "2" },
    }));

    render(<App />);
    await act(async () => { await Promise.resolve(); });
    expect(load).not.toHaveBeenCalled();
    await act(async () => { stateReady.resolve(); });
    expect(load).not.toHaveBeenCalled();
    await act(async () => { startupHint?.(); startupHint?.(); });
    expect(load).not.toHaveBeenCalled();
    text = "latest draft";
    await act(async () => { draftReady.resolve(); });
    await waitFor(() => expect(screen.getByDisplayValue("latest draft")).toBeInTheDocument());
    expect(load).toHaveBeenCalledTimes(1);
  });

  const buildScopedPartial = (conversationId: string, historyFromMessageId?: string): DesktopSnapshot => {
    const source = baseSnapshot.conversations.find((item) => item.id === conversationId);
    if (!source) throw { code: "not-found", message: "Conversation not found" };
    const clone = structuredClone(source);
    if (historyFromMessageId) {
      const anchorIndex = clone.messages.findIndex((msg) => msg.id === historyFromMessageId);
      if (anchorIndex >= 0) {
        clone.messages = clone.messages.slice(anchorIndex);
        clone.hasOlderMessages = anchorIndex > 0;
      }
    }
    const participant = clone.participants?.[0] ?? clone.name;
    const resolved = baseSnapshot.contactResolution?.[participant];
    return {
      ...structuredClone(baseSnapshot),
      activeConversationId: conversationId,
      conversations: [clone],
      notifications: [],
      appFilters: [],
      notificationDismissalBlocks: [],
      contactBooks: undefined,
      contactsPendingCount: undefined,
      contactSync: undefined,
      contactResolution: resolved ? { [participant]: resolved } : {},
      contactNameConflicts: baseSnapshot.contactNameConflicts?.includes(participant) ? [participant] : [],
    };
  };

  const waitForMessageInList = (text: string) =>
    waitFor(() => expect(within(document.getElementById("message-list")!).getByText(text)).toBeInTheDocument());

  it("replaces cached history when the host does not return the requested anchor", () => {
    const previous = buildFullSnapshot();
    previous.conversations[0].messages.push(makeMessage("msg-a-3", "Third"));
    const partial = buildScopedPartial("conv-a");
    partial.conversations[0].messages = previous.conversations[0].messages.slice(1);
    const merged = mergeConversationOnlySnapshot(previous, partial, "msg-a-1", "conv-a");
    expect(merged.conversations[0].messages.map((message) => message.id)).toEqual(["msg-a-2", "msg-a-3"]);
  });

  it("reads message keys within a linear bound for an anchored merge", () => {
    const previous = buildFullSnapshot();
    let keyReads = 0;
    previous.conversations[0].messages = Array.from({ length: 100 }, (_, i) => {
      const message = makeMessage(`msg-${i}`, `Message ${i}`);
      return { ...message, get id() { keyReads++; return message.id; } };
    });
    const partial = buildScopedPartial("conv-a");
    partial.conversations[0].messages = Array.from({ length: 100 }, (_, i) => {
      const message = makeMessage(`msg-${i}`, `Message ${i}`);
      return { ...message, get id() { keyReads++; return message.id; } };
    });
    mergeConversationOnlySnapshot(previous, partial, "msg-0", "conv-a");
    expect(keyReads).toBeLessThanOrEqual(4 * previous.conversations[0].messages.length);
  });

  it.each([false, true])("drops inactive windows from the partial merge (multiple rows: %s)", (multiple) => {
    const previous = buildFullSnapshot();
    const partial = buildScopedPartial("conv-b");
    if (multiple) partial.conversations.push(structuredClone(baseSnapshot.conversations[0]));
    const merged = mergeConversationOnlySnapshot(previous, partial, undefined, "conv-b");
    expect(merged.conversations.find((item) => item.id === "conv-a")?.messages).toEqual([]);
    expect(merged.conversations.find((item) => item.id === "conv-b")?.messages).toHaveLength(1);
  });

  it("drops the previous window when activating a cached conversation", () => {
    const snapshot = buildFullSnapshot();
    const cached = { messages: baseSnapshot.conversations[1].messages, hasOlderMessages: true, historyExhausted: false };
    const activated = activateCachedConversation(snapshot, "conv-b", cached);
    expect(activated.conversations.find((item) => item.id === "conv-a")?.messages).toEqual([]);
    expect(activated.conversations.find((item) => item.id === "conv-b")?.messages).toEqual(cached.messages);
  });

  it("keeps the inactive empty message window stable across fast commits", () => {
    const first = mergeConversationOnlySnapshot(buildFullSnapshot(), buildScopedPartial("conv-b"), undefined, "conv-b");
    const second = mergeConversationOnlySnapshot(first, buildScopedPartial("conv-b"), undefined, "conv-b");
    expect(second.conversations.find((item) => item.id === "conv-a")?.messages)
      .toBe(first.conversations.find((item) => item.id === "conv-a")?.messages);
  });

  it("keeps only the active window through 26 fast switches", () => {
    const rows = Array.from({ length: 27 }, (_, index) =>
      makeConversation(`thread-${index}`, `Thread ${index}`, [], [makeMessage(`message-${index}`, `Message ${index}`)]));
    let snapshot: DesktopSnapshot = { ...buildFullSnapshot(), activeConversationId: rows[0].id, conversations: rows };
    for (const row of rows.slice(1)) {
      snapshot = activateCachedConversation(snapshot, row.id, { messages: row.messages, hasOlderMessages: false });
      const partial = { ...snapshot, activeConversationId: row.id, conversations: [row] };
      snapshot = mergeConversationOnlySnapshot(snapshot, partial, undefined, row.id);
      expect(snapshot.conversations.filter((item) => item.id !== row.id).every((item) => item.messages.length === 0)).toBe(true);
    }
  });

  it("revalidates a cached network conversation without an anchor", async () => {
    const revisit = deferred<DesktopSnapshot>();
    let revisiting = false;
    baseSnapshot.conversations[0].source = { kind: "network", network: "example", accountId: "account", label: "Example" };
    baseSnapshot.conversations[0].messages = Array.from({ length: 51 }, (_, index) => makeMessage(`network-${index}`, `Network ${index}`));
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (revisiting && options?.conversationOnly && id === "conv-a") return revisit.promise;
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    render(<App />);
    await screen.findByText("Network 50");
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    revisiting = true;
    fireEvent.click(screen.getByRole("button", { name: /ExampleAlice Adams/ }));
    expect(screen.getByText("Network 50")).toBeInTheDocument();
    expect(bridge.load_state).toHaveBeenLastCalledWith("conv-a", undefined, { conversationOnly: true });
    const partial = buildScopedPartial("conv-a");
    partial.conversations[0].messages = partial.conversations[0].messages.slice(25);
    partial.conversations[0].hasOlderMessages = true;
    await act(async () => revisit.resolve(partial));
    await waitFor(() => expect(screen.queryByText("Network 0")).not.toBeInTheDocument());
  });

  it("keeps an older page loaded while an honored fast-switch anchor is in flight", async () => {
    const revisit = deferred<DesktopSnapshot>();
    let revisiting = false;
    baseSnapshot.conversations[0].hasOlderMessages = true;
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (revisiting && options?.conversationOnly && id === "conv-a") return revisit.promise;
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    vi.spyOn(bridge, "load_history").mockResolvedValue({
      conversationId: "conv-a", messages: [makeMessage("older", "Older during revisit")], hasMore: false,
    });
    render(<App />);
    await screen.findByText("First message from Alice");
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    revisiting = true;
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    expect(screen.getByText("First message from Alice")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    await screen.findByText("Older during revisit");
    await act(async () => revisit.resolve(buildScopedPartial("conv-a", "msg-a-1")));
    expect(screen.getByText("Older during revisit")).toBeInTheDocument();
  });

  it("replaces the full snapshot and draft on a scope change without old history", async () => {
    baseSnapshot.draft = { id: "old-draft", conversationId: "conv-a", text: "old scoped draft", recipientIds: [], attachmentIds: [], revision: "1" };
    baseSnapshot.conversations[0].hasOlderMessages = true;
    const full = deferred<DesktopSnapshot>();
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) =>
      options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a"));
    render(<App />);
    await screen.findByText("First message from Alice");
    await screen.findByDisplayValue("old scoped draft");
    vi.mocked(bridge.load_state).mockReturnValueOnce(full.promise);
    vi.spyOn(bridge, "load_history").mockResolvedValueOnce({ conversationId: "conv-a", messages: [makeMessage("old-prefix", "Old scoped history")], hasMore: false });
    await act(async () => stateListener?.());
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    await screen.findByText("Old scoped history");
    const replacement = buildFullSnapshot();
    replacement.sessionScopeId = "new-scope";
    replacement.connection = { ...replacement.connection, origin: "https://another.example" };
    replacement.conversations[0].messages = [makeMessage("msg-a-1", "New scope message")];
    replacement.draft = { id: "new-draft", conversationId: "conv-a", text: "new scoped draft", recipientIds: [], attachmentIds: [], revision: "1" };
    const nextRead = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockReturnValue(nextRead.promise);
    await act(async () => full.resolve(replacement));
    await screen.findByText("New scope message");
    expect(screen.queryByText("Old scoped history")).not.toBeInTheDocument();
    expect(screen.getByDisplayValue("new scoped draft")).toBeInTheDocument();
  });

  it("discards an old-scope history page after a full scope replacement", async () => {
    baseSnapshot.conversations[0].hasOlderMessages = true;
    const older = deferred<{ conversationId: string; messages: MessageView[]; hasMore: boolean }>();
    vi.spyOn(bridge, "load_state").mockImplementation(async (id) => buildFullSnapshot(id ?? "conv-a"));
    vi.spyOn(bridge, "load_history").mockReturnValueOnce(older.promise);
    render(<App />);
    await screen.findByText("First message from Alice");
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    const replacement = buildFullSnapshot();
    replacement.sessionScopeId = "other-scope";
    replacement.conversations[0].messages = [makeMessage("msg-a-1", "New scoped timeline")];
    vi.mocked(bridge.load_state).mockResolvedValueOnce(replacement);
    await act(async () => stateListener?.());
    await screen.findByText("New scoped timeline");
    await act(async () => older.resolve({ conversationId: "conv-a", messages: [makeMessage("old", "Old scoped page")], hasMore: false }));
    expect(screen.queryByText("Old scoped page")).not.toBeInTheDocument();
  });

  it.each(["locked", "revoked", "local update"] as const)("applies a %s invalidation after the replacement full refresh starts", async (scenario) => {
    const first = deferred<DesktopSnapshot>();
    const scoped = deferred<DesktopSnapshot>();
    const replacement = deferred<DesktopSnapshot>();
    let fullCount = 0;
    let inRace = false;
    baseSnapshot.conversations[0].hasOlderMessages = true;
    vi.spyOn(bridge, "load_history").mockResolvedValue({ conversationId: "conv-a", messages: [makeMessage("older-race", "Local history update")], hasMore: false });
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (inRace && options?.conversationOnly && id === "conv-a") return scoped.promise;
      if (inRace && !options?.conversationOnly) return ++fullCount === 1 ? first.promise : replacement.promise;
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    render(<App />);
    await screen.findByText("First message from Alice");
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    inRace = true;
    await act(async () => stateListener?.());
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    expect(screen.getByText("First message from Alice")).toBeInTheDocument();
    if (scenario === "local update") {
      fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
      await screen.findByText("Local history update");
    }
    await act(async () => first.resolve(buildFullSnapshot("conv-b")));
    await waitFor(() => expect(fullCount).toBe(2));
    const locked = { ...buildFullSnapshot(), encryption: { state: "locked" as const }, connection: scenario === "revoked" ? { state: "offline" as const, errorCode: "revoked" } : baseSnapshot.connection, conversations: [], activeConversationId: undefined, draft: undefined };
    await act(async () => scoped.resolve(locked));
    expect(screen.queryByText("First message from Alice")).not.toBeInTheDocument();
    await act(async () => replacement.reject(new Error("offline")));
    expect(screen.queryByText("First message from Alice")).not.toBeInTheDocument();
  });

  it.each(["locked", "account"] as const)("commits the replacement after a stale %s scoped reply", async (kind) => {
    const first = deferred<DesktopSnapshot>();
    const scoped = deferred<DesktopSnapshot>();
    const replacement = deferred<DesktopSnapshot>();
    let fullCount = 0;
    let inRace = false;
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (inRace && options?.conversationOnly && id === "conv-a") return scoped.promise;
      if (inRace && !options?.conversationOnly) return ++fullCount === 1 ? first.promise : replacement.promise;
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    render(<App />);
    await screen.findByText("First message from Alice");
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    inRace = true;
    await act(async () => stateListener?.());
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    await act(async () => first.resolve(buildFullSnapshot("conv-b")));
    await waitFor(() => expect(fullCount).toBe(2));
    const incoming = buildFullSnapshot();
    if (kind === "locked") {
      incoming.encryption = { state: "locked" };
      incoming.conversations = [];
      incoming.activeConversationId = undefined;
    } else {
      incoming.connection = { ...incoming.connection, origin: "https://another.example" };
    }
    await act(async () => scoped.resolve(incoming));
    const latest = buildFullSnapshot();
    if (kind === "account") latest.connection = { ...latest.connection, origin: "https://another.example" };
    latest.conversations[0].messages = [makeMessage("latest", "Replacement timeline")];
    await act(async () => replacement.resolve(latest));
    await screen.findByText("Replacement timeline");
  });

  it("keeps the host fence after an older latest-page navigation commits", async () => {
    const latest = deferred<DesktopSnapshot>();
    const stale = deferred<DesktopSnapshot>();
    let fallback = false;
    let switching = false;
    vi.spyOn(bridge, "search_local").mockResolvedValue({
      query: "missing", items: [{ kind: "message", conversationId: "conv-a", messageId: "missing", title: "Alice", snippet: "missing", timestamp: "1" }],
      indexState: "ready", hasMore: { conversation: false, message: false, contact: false },
    });
    vi.spyOn(bridge, "load_message_window").mockResolvedValue({
      conversationId: "conv-a", messages: [], hasOlder: false, hasNewer: false,
    });
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (fallback && id === "conv-a" && !options) {
        fallback = false;
        return latest.promise;
      }
      if (switching && id === "conv-b" && options?.conversationOnly) return stale.promise;
      if (switching && id === "conv-a" && options?.conversationOnly) {
        const newer = buildScopedPartial(id, anchor);
        newer.conversations[0].messages = [makeMessage("newer-fence", "Newer unlocked commit")];
        return newer;
      }
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    render(<App />);
    await screen.findByText("First message from Alice");
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "missing" } });
    const hit = await waitFor(() => {
      const element = document.querySelector<HTMLElement>("[data-search-hit]");
      expect(element).not.toBeNull();
      return element!;
    });
    fallback = true;
    fireEvent.click(hit);
    await waitFor(() => expect(fallback).toBe(false));
    switching = true;
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-b", undefined, { conversationOnly: true }));
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-a", expect.anything(), { conversationOnly: true }));
    await waitForMessageInList("Newer unlocked commit");
    await act(async () => latest.resolve(buildFullSnapshot("conv-a")));
    await act(async () => stale.resolve({ ...buildFullSnapshot(), encryption: { state: "locked" }, conversations: [], activeConversationId: undefined }));
    expect(screen.getByText("First message from Alice")).toBeInTheDocument();
  });

  it("ignores a stale locked scoped reply after a newer unlocked host commit", async () => {
    const scoped = deferred<DesktopSnapshot>();
    let holding = false;
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (holding && options?.conversationOnly && id === "conv-a") return scoped.promise;
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    render(<App />);
    await screen.findByText("First message from Alice");
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    holding = true;
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    await act(async () => stateListener?.());
    await waitFor(() => expect(bridge.load_state).toHaveBeenLastCalledWith("conv-a", "msg-a-1"));
    await act(async () => scoped.resolve({ ...buildFullSnapshot(), encryption: { state: "locked" }, conversations: [], activeConversationId: undefined }));
    expect(screen.getByText("First message from Alice")).toBeInTheDocument();
  });

  it.each([
    ["carrier", "replacement-first"], ["network", "replacement-first"],
    ["carrier", "page-first"], ["network", "page-first"],
  ] as const)("discards an older page after a %s replacement (%s)", async (kind, order) => {
    const revisit = deferred<DesktopSnapshot>();
    const older = deferred<{ conversationId: string; messages: MessageView[]; hasMore: boolean }>();
    let revisiting = false;
    baseSnapshot.conversations[0].hasOlderMessages = true;
    if (kind === "network") baseSnapshot.conversations[0].source = { kind: "network", network: "example", accountId: "account", label: "Example" };
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (revisiting && options?.conversationOnly && id === "conv-a") return revisit.promise;
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    vi.spyOn(bridge, "load_history").mockReturnValue(older.promise);
    render(<App />);
    await screen.findByText("First message from Alice");
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    revisiting = true;
    fireEvent.click(screen.getByRole("button", { name: kind === "network" ? /ExampleAlice Adams/ : /^Alice Adams/ }));
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    const replacement = buildScopedPartial("conv-a");
    replacement.conversations[0].messages = [makeMessage("newest", "New replacement")];
    replacement.conversations[0].hasOlderMessages = true;
    if (order === "page-first") {
      await act(async () => older.resolve({ conversationId: "conv-a", messages: [makeMessage("obsolete", "Obsolete page")], hasMore: false }));
      await screen.findByText("Obsolete page");
    }
    await act(async () => revisit.resolve(replacement));
    await screen.findByText("New replacement");
    if (order === "replacement-first") {
      await act(async () => older.resolve({ conversationId: "conv-a", messages: [makeMessage("obsolete", "Obsolete page")], hasMore: false }));
    }
    expect(screen.queryByText("Obsolete page")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Load older messages" })).toBeInTheDocument();
  });

  it.each(["locked", "revoked", "scope"] as const)("removes cached plaintext on a %s scoped response before fallback", async (kind) => {
    const scoped = deferred<DesktopSnapshot>();
    const fallback = deferred<DesktopSnapshot>();
    let revisiting = false;
    baseSnapshot.draft = { id: "draft-a", conversationId: "conv-a", text: "private draft", recipientIds: [], attachmentIds: [], revision: "1" };
    vi.spyOn(bridge, "load_state").mockImplementation(async (id, anchor, options) => {
      if (revisiting && options?.conversationOnly && id === "conv-a") return scoped.promise;
      if (revisiting && !options?.conversationOnly) return fallback.promise;
      return options?.conversationOnly && id ? buildScopedPartial(id, anchor) : buildFullSnapshot(id ?? "conv-a");
    });
    render(<App />);
    await screen.findByText("First message from Alice");
    await screen.findByDisplayValue("private draft");
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    revisiting = true;
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    expect(screen.getByText("First message from Alice")).toBeInTheDocument();
    const partial = buildScopedPartial("conv-a");
    partial.draft = undefined;
    if (kind === "locked") {
      partial.encryption = { state: "locked" };
      partial.conversations = [];
      partial.activeConversationId = undefined;
    } else if (kind === "revoked") {
      partial.connection = { state: "offline", origin: "https://peppy.example", errorCode: "revoked" };
      partial.conversations = [];
      partial.activeConversationId = undefined;
    } else {
      partial.sessionScopeId = "new-scope";
      partial.connection = { ...partial.connection, origin: "https://another.example" };
      partial.conversations[0].messages = [];
    }
    await act(async () => scoped.resolve(partial));
    await waitFor(() => {
      expect(screen.queryByText("First message from Alice")).not.toBeInTheDocument();
      expect(screen.queryByDisplayValue("private draft")).not.toBeInTheDocument();
    });
    await act(async () => fallback.reject(new Error("offline")));
    expect(screen.queryByText("First message from Alice")).not.toBeInTheDocument();
    expect(screen.queryByDisplayValue("private draft")).not.toBeInTheDocument();
  });

  it("uses conversationOnly partial merge on uncached switch, renders cached revisits in 0 ms without aria-busy, and purges on lock", async () => {
    const switchToB = deferred<DesktopSnapshot>();
    const revalidateA = deferred<DesktopSnapshot>();
    let lockedMode = false;

    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, historyFromMessageId, options) => {
      if (lockedMode) {
        return {
          ...buildFullSnapshot("conv-a"),
          encryption: { state: "locked" },
          conversations: [],
          notifications: [],
          activeConversationId: undefined,
        };
      }
      if (options?.conversationOnly) {
        if (conversationId === "conv-b") return switchToB.promise;
        if (conversationId === "conv-a") return revalidateA.promise;
      }
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await screen.findByText("First message from Alice");
    expect(screen.getByRole("button", { name: /^Alice Adams/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Bob Baker/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Carol Clark/ })).toBeInTheDocument();

    // 1. Switch to uncached Conv B: shows Loading conversation… + aria-busy="true", calls conversationOnly
    vi.mocked(bridge.notification_reply_recoveries!).mockClear();
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));

    const logDuringUncachedSwitch = document.getElementById("message-list")!;
    expect(logDuringUncachedSwitch).toHaveAttribute("aria-busy", "true");
    expect(logDuringUncachedSwitch.querySelector("p")).toHaveTextContent("Loading conversation…");
    expect(bridge.load_state).toHaveBeenLastCalledWith("conv-b", undefined, { conversationOnly: true });

    await act(async () => {
      switchToB.resolve(buildScopedPartial("conv-b"));
    });
    const messageLog = () => within(document.getElementById("message-list")!);
    await messageLog().findByText("Hello from Bob");
    expect(document.getElementById("message-list")).not.toHaveAttribute("aria-busy");

    // Partial merge MUST preserve all 3 sidebar conversations, contact resolutions, and notification_reply_recoveries fired ONCE!
    expect(screen.getByRole("button", { name: /^Alice Adams/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Bob Baker/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Carol Clark/ })).toBeInTheDocument();
    expect(bridge.notification_reply_recoveries).toHaveBeenCalledTimes(1);
    expect(bridge.notification_reply_recoveries).toHaveBeenCalledWith("conv-b");

    // 2. Switch back to cached Conv A: 0 ms synchronous render BEFORE revalidateA resolves!
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));

    const logDuringCachedRevisit = document.getElementById("message-list")!;
    expect(messageLog().getByText("First message from Alice")).toBeInTheDocument();
    expect(messageLog().getByText("Second message from Alice")).toBeInTheDocument();
    expect(messageLog().queryByText("Loading conversation…")).not.toBeInTheDocument();
    expect(logDuringCachedRevisit).not.toHaveAttribute("aria-busy");
    expect(bridge.load_state).toHaveBeenLastCalledWith("conv-a", "msg-a-1", { conversationOnly: true });

    // Background revalidation appends a newly synced message on Conv A
    baseSnapshot.conversations[0].messages.push(makeMessage("msg-a-3", "New background message from Alice"));
    await act(async () => {
      revalidateA.resolve(buildScopedPartial("conv-a", "msg-a-1"));
    });
    await messageLog().findByText("New background message from Alice");
    expect(messageLog().getByText("First message from Alice")).toBeInTheDocument();

    // 3. Vault lock purges ConversationWindowCache immediately
    lockedMode = true;
    await act(async () => {
      stateListener?.();
    });
    await waitFor(() => expect(screen.queryByText("First message from Alice")).not.toBeInTheDocument());

    // Unlock again, with Conv B load held pending: switching to Conv B MUST NOT have cached messages from before lock!
    lockedMode = false;
    const postUnlockSwitchB = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockImplementation(async (conversationId, _anchor, options) => {
      if (options?.conversationOnly && conversationId === "conv-b") return postUnlockSwitchB.promise;
      return buildFullSnapshot(conversationId ?? "conv-a");
    });
    await act(async () => {
      stateListener?.();
    });
    await messageLog().findByText("First message from Alice");

    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    expect(messageLog().queryByText("Hello from Bob")).not.toBeInTheDocument();
    expect(document.getElementById("message-list")).toHaveAttribute("aria-busy", "true");
    expect(document.getElementById("message-list")?.querySelector("p")).toHaveTextContent("Loading conversation…");
    await act(async () => {
      postUnlockSwitchB.resolve(buildScopedPartial("conv-b"));
    });
    await messageLog().findByText("Hello from Bob");
  });

  it("caches hydrated media previews across MessageList remounts in 0 ms and purges them on app lock", async () => {
    vi.stubGlobal("IntersectionObserver", ImmediateVisibleObserver);
    const photoAttachment: AttachmentView = {
      id: "att-photo-a",
      name: "trip.jpg",
      mediaType: "image/jpeg",
      byteSize: 1024,
      state: "ready",
      mediaMeta: {
        thumbnail: {
          id: "thumb-photo-a",
          name: "thumb.jpg",
          mediaType: "image/jpeg",
          byteSize: 256,
          state: "ready",
        },
      },
    };
    baseSnapshot.conversations[0].messages = [
      makeMessage("msg-photo-a", "", { transport: "mms", attachments: [photoAttachment] }),
    ];

    const hydratePreview = vi.fn(async (_messageId: string, attachmentId: string): Promise<AttachmentView> => ({
      ...photoAttachment,
      id: attachmentId,
      mediaMeta: {
        thumbnail: {
          ...photoAttachment.mediaMeta!.thumbnail!,
          previewUrl: "blob:hydrated-photo-a",
        },
      },
    }));
    bridge.hydrate_media_preview = hydratePreview;
    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, anchor, options) => {
      if (options?.conversationOnly && conversationId) return buildScopedPartial(conversationId, anchor);
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-media-attachment="att-photo-a"]')).toHaveAttribute("data-state", "ready"),
    );
    expect(document.querySelector('[data-media-attachment="att-photo-a"] img')).toHaveAttribute(
      "src",
      "blob:hydrated-photo-a",
    );
    expect(hydratePreview).toHaveBeenCalledTimes(1);

    // Switch Conv A -> Conv B (unmounts Conv A's MessageList)
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");

    // Switch Conv B -> Conv A: MediaTile renders ready synchronously in 0 ms with ZERO extra hydrate_media_preview calls!
    const slowRevalidateA = deferred<DesktopSnapshot>();
    vi.mocked(bridge.load_state).mockImplementationOnce(async () => slowRevalidateA.promise);
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));

    const tile = document.querySelector('[data-media-attachment="att-photo-a"]')!;
    expect(tile).toHaveAttribute("data-state", "ready");
    expect(tile.querySelector("img")).toHaveAttribute("src", "blob:hydrated-photo-a");
    expect(hydratePreview).toHaveBeenCalledTimes(1);

    await act(async () => {
      slowRevalidateA.resolve(buildScopedPartial("conv-a", "msg-photo-a"));
    });

    // App lock purges HydratedPreviewCache so unlocking must re-hydrate
    vi.mocked(bridge.get_app_lock_status).mockResolvedValue({
      enabled: true,
      locked: true,
      storageAvailable: true,
      pending: false,
    });
    vi.mocked(bridge.load_state).mockResolvedValueOnce({
      ...buildFullSnapshot("conv-a"),
      connection: { state: "offline", origin: "https://peppy.example", errorCode: "app-locked" },
      encryption: { state: "locked" },
      conversations: [],
      notifications: [],
      activeConversationId: undefined,
    });
    await act(async () => {
      stateListener?.();
    });
    await screen.findByRole("heading", { name: "Peppy is locked" });

    vi.spyOn(bridge, "unlock_app").mockResolvedValue(true);
    vi.mocked(bridge.get_app_lock_status).mockResolvedValue({
      enabled: true,
      locked: false,
      storageAvailable: true,
      pending: false,
    });
    vi.mocked(bridge.load_state).mockImplementation(async (conversationId) =>
      buildFullSnapshot(conversationId ?? "conv-a"),
    );
    fireEvent.click(screen.getByRole("button", { name: "Unlock" }));
    await waitFor(() => expect(hydratePreview).toHaveBeenCalledTimes(2));
  });

  it("loads Conv B immediately without waiting behind a slow background load_state for Conv A, and drops A's late response", async () => {
    const slowBackgroundA = deferred<DesktopSnapshot>();
    const fastSwitchB = deferred<DesktopSnapshot>();

    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, anchor, options) => {
      if (options?.conversationOnly && conversationId === "conv-b") return fastSwitchB.promise;
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await screen.findByText("First message from Alice");

    // Start a slow background full refresh for Conv A
    const callsBeforeRefresh = vi.mocked(bridge.load_state).mock.calls.length;
    vi.mocked(bridge.load_state).mockImplementationOnce(async () => slowBackgroundA.promise);
    await act(async () => {
      stateListener?.();
    });
    expect(bridge.load_state).toHaveBeenCalledTimes(callsBeforeRefresh + 1);
    expect(bridge.load_state).toHaveBeenLastCalledWith("conv-a", "msg-a-1");

    // Click Conv B while slowBackgroundA is STILL pending: must fire immediately!
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    expect(bridge.load_state).toHaveBeenCalledTimes(callsBeforeRefresh + 2);
    expect(bridge.load_state).toHaveBeenLastCalledWith("conv-b", undefined, { conversationOnly: true });

    await act(async () => {
      fastSwitchB.resolve(buildScopedPartial("conv-b"));
    });
    const messageLog = () => within(document.getElementById("message-list")!);
    await messageLog().findByText("Hello from Bob");

    // Now resolve slowBackgroundA late: Conv B MUST remain selected with its messages intact!
    baseSnapshot.conversations[2].preview = "Carol updated preview";
    baseSnapshot.conversations[2].unread = 3;
    await act(async () => {
      slowBackgroundA.resolve(buildFullSnapshot("conv-a"));
    });
    await screen.findByText("Carol updated preview");
    expect(screen.getByRole("button", { name: /^Carol Clark/ })).toHaveTextContent("3");
    expect(messageLog().getByText("Hello from Bob")).toBeInTheDocument();
    expect(messageLog().queryByText("First message from Alice")).not.toBeInTheDocument();
  });

  it("falls back to full load_state on conversationOnly not-found and keeps cached timeline on background revalidation error", async () => {
    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, anchor, options) => {
      if (options?.conversationOnly && conversationId === "conv-c") {
        throw { code: "not-found", message: "Conversation missing in scoped read" };
      }
      if (options?.conversationOnly && conversationId) {
        return buildScopedPartial(conversationId, anchor);
      }
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await screen.findByText("First message from Alice");

    // 1. Clicking Conv C gets not-found on conversationOnly -> seamlessly falls back to full load_state("conv-c")
    fireEvent.click(screen.getByRole("button", { name: /^Carol Clark/ }));
    await waitForMessageInList("Hello from Carol");
    expect(bridge.load_state).toHaveBeenCalledWith("conv-c", undefined, { conversationOnly: true });
    expect(bridge.load_state).toHaveBeenCalledWith("conv-c");

    // 2. Switching back to cached Conv A when background revalidation fails keeps Conv A's cached timeline visible!
    vi.mocked(bridge.load_state).mockRejectedValueOnce(new Error("Transient IPC timeout"));
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));

    await waitFor(() =>
      expect(document.querySelector('[data-app-notice-source="refresh"]')).toHaveTextContent("Transient IPC timeout"),
    );
    expect(screen.getByText("First message from Alice")).toBeInTheDocument();
    expect(screen.queryByText("Loading conversation…")).not.toBeInTheDocument();
    expect(document.getElementById("message-list")).not.toHaveAttribute("aria-busy");
  });

  it("defers peppy://state refreshes while document.visibilityState is hidden and flushes once when visible", async () => {
    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId) =>
      buildFullSnapshot(conversationId ?? "conv-a"),
    );

    render(<App />);
    await screen.findByText("First message from Alice");
    const callsAfterMount = vi.mocked(bridge.load_state).mock.calls.length;

    vi.mocked(vi.spyOn(document, "visibilityState", "get")).mockReturnValue("hidden");

    await act(async () => {
      stateListener?.();
      stateListener?.();
      stateListener?.();
    });
    expect(bridge.load_state).toHaveBeenCalledTimes(callsAfterMount);

    vi.mocked(vi.spyOn(document, "visibilityState", "get")).mockReturnValue("visible");
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledTimes(callsAfterMount + 1));
  });

  it("boots composer/head windows with singular startup copy, themed shell, single load_state, and zero main-window IPCs", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ theme: "dark", accentColor: 99 }));
    const initialLoad = deferred<DesktopSnapshot>();
    vi.spyOn(bridge, "load_state").mockImplementation(async () => initialLoad.promise);
    const originalLaunchProgress = bridge.launch_progress;
    const originalSubscribeLaunchProgress = bridge.subscribe_launch_progress;
    bridge.launch_progress = vi.fn().mockResolvedValue({ phase: "loading", elapsedMs: 120, steps: [] });
    bridge.subscribe_launch_progress = vi
      .fn()
      .mockImplementation(() => Object.assign(() => undefined, { ready: Promise.resolve() }));

    try {
      openComposerWindow("conv-a", true);
      render(<App />);

      const shellWhileLoading = document.getElementById("composer-shell")!;
      expect(shellWhileLoading).toHaveClass("theme-dark", "head-panel-shell");
      expect(shellWhileLoading).toHaveAttribute("data-accent", "99");
      await waitFor(() => expect(document.getElementById("startup-title")).toHaveTextContent("Loading conversation…"));

      await act(async () => {
        initialLoad.resolve({
          ...buildScopedPartial("conv-a"),
          head: { enabled: true, capability: "supported", panel: true },
        });
      });
      await waitForMessageInList("First message from Alice");

      expect(bridge.load_state).toHaveBeenCalledTimes(1);
      expect(bridge.get_app_lock_status).not.toHaveBeenCalled();
      expect(bridge.billing_summary).not.toHaveBeenCalled();
      expect(bridge.purchase_options).not.toHaveBeenCalled();
    } finally {
      bridge.launch_progress = originalLaunchProgress;
      bridge.subscribe_launch_progress = originalSubscribeLaunchProgress;
    }
  });

  it("clears stale rcsStatus and syncProgress to undefined and updates counts when switching via conversationOnly partial merge", async () => {
    const gatewayId = baseSnapshot.gateways[0].id;
    const expiresAtMs = String(Date.now() + 60_000);
    baseSnapshot.gateways = [{ ...baseSnapshot.gateways[0], simulated: false }];
    baseSnapshot.rcsStatus = {
      gateways: [
        {
          gatewayId,
          state: "linked",
          current: true,
          available: true,
          healthy: true,
          phoneResponsive: true,
          observedAtMs: "0",
          capabilityRevision: "1",
          expiresAtMs,
        },
      ],
      eligibilities: [
        {
          conversationId: "conv-a",
          gatewayId,
          eligibility: "eligible",
          observedAtMs: "0",
          mappingRevision: "1",
          expiresAtMs,
        },
      ],
    };
    baseSnapshot.syncProgress = {
      phase: "updating",
      receivedThrough: "10",
      processedThrough: "5",
      updateCompleted: "5",
      updateTotal: "10",
    };
    baseSnapshot.pendingCount = 5;
    baseSnapshot.quarantineCount = 2;
    baseSnapshot.conversations[1] = {
      ...baseSnapshot.conversations[1],
      rcsEncryption: true,
      messages: [makeMessage("msg-b-1", "Hello from Bob", { transport: "rcs" })],
    };

    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, anchor, options) => {
      if (options?.conversationOnly && conversationId === "conv-b") {
        return {
          ...buildScopedPartial("conv-b", anchor),
          rcsStatus: undefined,
          syncProgress: undefined,
          pendingCount: 0,
          quarantineCount: 9,
        };
      }
      if (options?.conversationOnly && conversationId) {
        return buildScopedPartial(conversationId, anchor);
      }
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await screen.findByText("First message from Alice");
    expect(document.querySelector('[data-disclosure="history"]')).toHaveAttribute("data-history-phase", "updating");

    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");

    // Direct partial-merge contract: rcsStatus and syncProgress clear to undefined, and pendingCount/quarantineCount update
    const merged = mergeConversationOnlySnapshot(
      buildFullSnapshot("conv-a"),
      {
        ...buildScopedPartial("conv-b"),
        rcsStatus: undefined,
        syncProgress: undefined,
        pendingCount: 0,
        quarantineCount: 9,
      },
      undefined,
      "conv-b",
    );
    expect(merged.rcsStatus).toBeUndefined();
    expect(merged.syncProgress).toBeUndefined();
    expect(merged.pendingCount).toBe(0);
    expect(merged.quarantineCount).toBe(9);

    // Cleared syncProgress (undefined) must not retain Conv A's "updating" status
    expect(document.querySelector('[data-disclosure="history"]')).toBeNull();

    // Cleared rcsStatus (undefined) must not leak Conv A's linked gatewayStatus onto known-RCS Conv B and block Send
    const textarea = document.getElementById("composer-textarea")!;
    fireEvent.change(textarea, { target: { value: "Reply without stale RCS block" } });
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
  });

  it("evicts cached conversation windows immediately on intermediate connection.errorCode === 'revoked' snapshots", async () => {
    let mode: "normal" | "revoked-refresh" | "hold-a" | "revoked-partial-b" = "normal";
    const heldLoadA = deferred<DesktopSnapshot>();

    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, anchor, options) => {
      if (mode === "revoked-refresh") {
        return {
          ...buildFullSnapshot("conv-b"),
          connection: { state: "offline", origin: "https://peppy.example", errorCode: "revoked" },
          encryption: { state: "unlocked", profileFingerprint: "fp-alpha" },
        };
      }
      if (mode === "hold-a" && options?.conversationOnly && conversationId === "conv-a") {
        return heldLoadA.promise;
      }
      if (mode === "revoked-partial-b" && options?.conversationOnly && conversationId === "conv-b") {
        return {
          ...buildScopedPartial("conv-b", anchor),
          connection: { state: "offline", origin: "https://peppy.example", errorCode: "revoked" },
          encryption: { state: "unlocked", profileFingerprint: "fp-alpha" },
        };
      }
      if (options?.conversationOnly && conversationId) {
        return buildScopedPartial(conversationId, anchor);
      }
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await screen.findByText("First message from Alice");

    // Switch Conv A -> Conv B so Conv A is cached in ConversationWindowCache
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");

    // 1. Intermediate revoked snapshot (while encryption.state is still "unlocked") purges caches immediately
    mode = "revoked-refresh";
    await act(async () => {
      stateListener?.();
    });
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Set up Peppy"));

    // Recover connection on Conv B, then click Conv A: Conv A MUST NOT render pre-revocation cached messages
    mode = "hold-a";
    await act(async () => {
      stateListener?.();
    });
    await waitForMessageInList("Hello from Bob");

    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    const logAfterRevoke = document.getElementById("message-list")!;
    expect(within(logAfterRevoke).queryByText("First message from Alice")).not.toBeInTheDocument();
    expect(logAfterRevoke).toHaveAttribute("aria-busy", "true");

    await act(async () => {
      heldLoadA.resolve(buildScopedPartial("conv-a"));
    });
    await waitForMessageInList("First message from Alice");

    // 2. If performConversationSwitch receives partial.connection.errorCode === "revoked", it clears caches and falls back to full refresh
    mode = "revoked-partial-b";
    vi.mocked(bridge.load_state).mockClear();
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-b"));
  });

  it("clears data-revalidating when a concurrent peppy://state refresh or not-found fallback supersedes revalidation", async () => {
    const revalidateA = deferred<DesktopSnapshot>();
    const revalidateB = deferred<DesktopSnapshot>();
    const fallbackB = deferred<DesktopSnapshot>();
    let failCachedBWithNotFound = false;

    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, anchor, options) => {
      if (options?.conversationOnly && conversationId === "conv-a") {
        return revalidateA.promise;
      }
      if (options?.conversationOnly && conversationId === "conv-b" && failCachedBWithNotFound) {
        return revalidateB.promise;
      }
      if (!options?.conversationOnly && conversationId === "conv-b" && failCachedBWithNotFound) return fallbackB.promise;
      if (options?.conversationOnly && conversationId) {
        return buildScopedPartial(conversationId, anchor);
      }
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await screen.findByText("First message from Alice");

    // Switch Conv A -> Conv B (caches both A and B)
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");

    // 1. Switch back to cached Conv A: data-revalidating="true" while revalidateA is pending
    fireEvent.click(screen.getByRole("button", { name: /^Alice Adams/ }));
    expect(document.getElementById("message-list")).toHaveAttribute("data-revalidating", "true");

    // Concurrent peppy://state refresh runs and finishes while revalidateA is in flight
    await act(async () => {
      stateListener?.();
    });
    await waitFor(() => expect(document.getElementById("message-list")).not.toHaveAttribute("data-revalidating"));

    await act(async () => {
      revalidateA.resolve(buildScopedPartial("conv-a", "msg-a-1"));
    });
    expect(document.getElementById("message-list")).not.toHaveAttribute("data-revalidating");

    // 2. Switch to cached Conv B when conversationOnly rejects with not-found -> fallback full refresh must also clear data-revalidating
    failCachedBWithNotFound = true;
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    expect(document.getElementById("message-list")).toHaveAttribute("data-revalidating", "true");
    await act(async () => revalidateB.reject({ code: "not-found", message: "Conversation missing in scoped read" }));
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-b"));
    await waitFor(() => expect(document.getElementById("message-list")).not.toHaveAttribute("data-revalidating"));
    const fallback = buildFullSnapshot("conv-b");
    fallback.conversations[1].messages.push(makeMessage("fallback-only", "Fallback-only message"));
    await act(async () => fallbackB.resolve(fallback));
    await waitForMessageInList("Fallback-only message");
  });

  it("preserves active conversation hasOlderMessages when an out-of-order explicit refresh settles for another conversation", async () => {
    baseSnapshot.conversations[1] = {
      ...baseSnapshot.conversations[1],
      hasOlderMessages: true,
    };
    baseSnapshot.conversations[2] = {
      ...baseSnapshot.conversations[2],
      hasOlderMessages: false,
    };

    const pinDeferred = deferred<void>();
    vi.spyOn(bridge, "list_contact_name_candidates").mockResolvedValue({
      candidates: [{ bookId: "book-1", contactId: "c-3", displayName: "Carol Clark" }],
      pinned: null,
      moreIndexing: false,
    });
    vi.spyOn(bridge, "set_contact_name_pin").mockImplementation(() => pinDeferred.promise);
    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId, anchor, options) => {
      if (options?.conversationOnly && conversationId) {
        return buildScopedPartial(conversationId, anchor);
      }
      return buildFullSnapshot(conversationId ?? "conv-a");
    });

    render(<App />);
    await screen.findByText("First message from Alice");

    // 1. Open Conv C (which has a contact conflict) and start saving a contact-name pin
    fireEvent.click(screen.getByRole("button", { name: /^Carol Clark/ }));
    await waitForMessageInList("Hello from Carol");
    fireEvent.click(document.getElementById("conversation-contact-chooser")!);
    const radio = await screen.findByRole("radio");
    fireEvent.click(radio);
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-action="remember-contact-name"]')!);
    expect(bridge.set_contact_name_pin).toHaveBeenCalledTimes(1);

    // 2. Before set_contact_name_pin settles, switch to Conv B (which has hasOlderMessages: true)
    fireEvent.click(screen.getByRole("button", { name: /^Bob Baker/ }));
    await waitForMessageInList("Hello from Bob");
    expect(document.getElementById("history-load-button")).toBeInTheDocument();

    // 3. Resolve set_contact_name_pin -> triggers explicit refresh("conv-c") while Conv B is active
    await act(async () => {
      pinDeferred.resolve();
    });
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("conv-c"));

    // Conv B must remain active AND retain its hasOlderMessages: true ("Load older messages" button)!
    expect(within(document.getElementById("message-list")!).getByText("Hello from Bob")).toBeInTheDocument();
    expect(document.getElementById("history-load-button")).toBeInTheDocument();
  });
});
