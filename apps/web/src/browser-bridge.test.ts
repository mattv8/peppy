import { afterEach, describe, expect, it, vi } from "vitest";
import type { HistorySearchAttemptInput, SendDraftInput, StartHistorySearchInput } from "@peppy/desktop-ui/bridge-contracts";
import { BrowserBridge, parseVaultRequestSnapshot } from "./browser-bridge";

const originalCreateObjectURL = Object.getOwnPropertyDescriptor(URL, "createObjectURL");
const originalRevokeObjectURL = Object.getOwnPropertyDescriptor(URL, "revokeObjectURL");

afterEach(() => {
  vi.useRealTimers();
  if (originalCreateObjectURL) Object.defineProperty(URL, "createObjectURL", originalCreateObjectURL);
  else delete (URL as { createObjectURL?: typeof URL.createObjectURL }).createObjectURL;
  if (originalRevokeObjectURL) Object.defineProperty(URL, "revokeObjectURL", originalRevokeObjectURL);
  else delete (URL as { revokeObjectURL?: typeof URL.revokeObjectURL }).revokeObjectURL;
});

class TestPort {
  public onmessage: ((event: MessageEvent) => void) | null = null;
  public onmessageerror: (() => void) | null = null;
  public readonly sent: unknown[] = [];
  public readonly transfers: Transferable[][] = [];
  public start = vi.fn();
  public close = vi.fn();
  public postMessage(message: unknown, transfer: Transferable[] = []): void {
    this.sent.push(message);
    this.transfers.push(transfer);
  }
  public reply(message: unknown): void { this.onmessage?.({ data: message } as MessageEvent); }
}

describe("BrowserBridge.send_again", () => {
  it("routes owner promotion through the private worker port", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const result = bridge.enrollment_promote_owner("vault phrase");
    expect(port.sent).toEqual([{ id: 1, command: "enrollment_promote_owner", args: { passphrase: "vault phrase" } }]);
    port.reply({ id: 1, ok: true, value: { outcome: "promoted" } });
    await expect(result).resolves.toEqual({ outcome: "promoted" });
    bridge.dispose();
  });
  it("sends flat arguments and resolves with the worker's new message id", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const sent = bridge.send_again({ messageId: "message-old", gatewayId: "gateway-pixel", simId: "sim-1" });
    expect(port.sent).toEqual([{ id: 1, command: "send_again", args: { messageId: "message-old", gatewayId: "gateway-pixel", simId: "sim-1" } }]);
    port.reply({ id: 1, ok: true, value: { messageId: "message-new" } });
    await expect(sent).resolves.toEqual({ messageId: "message-new" });
    bridge.dispose();
  });
});

function stubShowModal(showModal = vi.fn()): () => void {
  const original = Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, "showModal");
  Object.defineProperty(HTMLDialogElement.prototype, "showModal", { configurable: true, value: showModal });
  return () => {
    if (original) Object.defineProperty(HTMLDialogElement.prototype, "showModal", original);
    else delete (HTMLDialogElement.prototype as { showModal?: unknown }).showModal;
  };
}

function installLocalStorage(): { storage: Storage; restore(): void } {
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const values = new Map<string, string>();
  const storage = {
    get length() { return values.size; },
    clear: () => values.clear(),
    getItem: (key: string) => values.get(key) ?? null,
    key: (index: number) => [...values.keys()][index] ?? null,
    removeItem: (key: string) => values.delete(key),
    setItem: (key: string, value: string) => values.set(key, value),
  } as Storage;
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: storage });
  return { storage, restore: () => { if (original) Object.defineProperty(globalThis, "localStorage", original); else delete (globalThis as { localStorage?: Storage }).localStorage; } };
}

describe("BrowserBridge network conversations", () => {
  const networkSource = { kind: "network", network: "whatsapp", accountId: "acct-1", label: "WhatsApp" };

  it("refuses to send from a network conversation without reaching the worker", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const state = bridge.load_state();
    port.reply({ id: 1, ok: true, value: { version: "1", mode: "browser", conversations: [{ id: "net-1", name: "Alice", source: networkSource, messages: [] }, { id: "carrier-1", name: "Bob", messages: [] }] } });
    await state;
    const sent = bridge.send_draft({ id: "draft-1", conversationId: "net-1", text: "hi", recipientIds: [], attachmentIds: [], gatewayId: "gw", simId: "sim", expectedRevision: "1" } as unknown as SendDraftInput);
    await expect(sent).rejects.toThrow("Network conversations are read-only in the browser.");
    expect(port.sent).toHaveLength(1);
  });

  it("keeps carrier sends unchanged", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const state = bridge.load_state();
    port.reply({ id: 1, ok: true, value: { version: "1", mode: "browser", conversations: [{ id: "net-1", name: "Alice", source: networkSource, messages: [] }] } });
    await state;
    void bridge.send_draft({ id: "draft-2", conversationId: "carrier-1", text: "hi", recipientIds: [], attachmentIds: [], gatewayId: "gw", simId: "sim", expectedRevision: "1" } as unknown as SendDraftInput);
    expect(port.sent[1]).toMatchObject({ command: "send_draft", args: { input: { conversationId: "carrier-1" } } });
  });

  it("labels search hits from their source", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const search = bridge.search_local({ query: "alice", kind: "conversation" });
    port.reply({ id: 1, ok: true, value: { query: "alice", indexState: "ready", hasMore: { conversation: false, message: false, contact: false }, items: [{ kind: "conversation", conversationId: "net-1", title: "Alice", subtitle: "", timestamp: "", source: networkSource }] } });
    const page = await search;
    expect(page.items[0]).toMatchObject({ conversationId: "net-1", source: networkSource });
  });
});

describe("BrowserBridge", () => {
  it.each([
    [true, undefined, { remember: "failed" }],
    [false, undefined, { remember: "skipped" }],
    [true, { remember: "saved" }, { remember: "saved" }],
    [true, { remember: "saved", extra: 1 }, { remember: "saved" }],
    [true, { remember: "failed" }, { remember: "failed" }],
    [true, { remember: "failed", reason: "no-account-session" }, { remember: "failed" }],
    [false, { remember: "skipped" }, { remember: "skipped" }],
    [true, null, { remember: "failed" }],
    [true, "saved", { remember: "failed" }],
    [true, { remember: "bogus" }, { remember: "failed" }],
  ])("maps unlock reply with remember=%s and %j", async (remember, value, expected) => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const result = bridge.unlock_with_passphrase("phrase", remember);
    expect(port.sent[0]).toEqual({ id: 1, command: "unlock", args: { passphrase: "phrase", remember } });
    port.reply({ id: 1, ok: true, value });
    expect(await result).toStrictEqual(expected);
  });

  it.each(["unlock-failed", "busy"])("preserves unlock rejection %s", async code => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const result = bridge.unlock_with_passphrase("phrase", false);
    port.reply({ id: 1, ok: false, error: { code, message: "failed" } });
    await expect(result).rejects.toMatchObject({ code });
  });

  it("passes the worker-selected icon to forwarded browser notifications", () => {
    const port = new TestPort();
    const original = globalThis.Notification;
    const posted = vi.fn();
    class TestNotification {
      public static permission: NotificationPermission = "granted";
      public onclose: (() => void) | null = null;
      public constructor(title: string, options: NotificationOptions) { posted(title, options); }
      public close(): void { this.onclose?.(); }
    }
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: TestNotification });
    try {
      new BrowserBridge(port as unknown as MessagePort);
      port.reply({ event: "banner", candidate: { id: "candidate-1", title: "Source", body: "", icon: "data:image/png;base64,icon" } });
      expect(posted).toHaveBeenCalledWith("Source", { body: "", tag: "peppy-candidate-1", icon: "data:image/png;base64,icon" });
    } finally {
      Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
    }
  });

  it("uses the local indefinite setting for forwarded browser notifications", () => {
    const port = new TestPort();
    const original = globalThis.Notification;
    const posted = vi.fn();
    class TestNotification {
      public static permission: NotificationPermission = "granted";
      public onclose: (() => void) | null = null;
      public constructor(title: string, options: NotificationOptions) { posted(title, options); }
      public close(): void { this.onclose?.(); }
    }
    const local = installLocalStorage();
    Object.defineProperty(TestNotification.prototype, "requireInteraction", { configurable: true, value: false });
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: TestNotification });
    local.storage.setItem("peppy.notification-persistence", JSON.stringify({ seconds: null }));
    try {
      new BrowserBridge(port as unknown as MessagePort);
      port.reply({ event: "banner", candidate: { id: "candidate-1", title: "Source", body: "" } });
      expect(posted).toHaveBeenCalledWith("Source", { body: "", tag: "peppy-candidate-1", requireInteraction: true });
    } finally {
      local.restore();
      Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
    }
  });

  it("defaults malformed persistence and refreshes notification context after saving", async () => {
    const port = new TestPort();
    const original = globalThis.Notification;
    class TestNotification { public static permission: NotificationPermission = "granted"; }
    const local = installLocalStorage();
    Object.defineProperty(TestNotification.prototype, "requireInteraction", { configurable: true, value: false });
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: TestNotification });
    local.storage.setItem("peppy.notification-persistence", "not-json");
    try {
      const bridge = new BrowserBridge(port as unknown as MessagePort);
      await expect(bridge.get_notification_persistence?.()).resolves.toEqual({ seconds: 5, supported: true, platform: "browser" });
      const context = bridge.set_notification_context("settings");
      port.reply({ id: 1, ok: true, value: undefined });
      await context;
      expect(port.sent).toContainEqual(expect.objectContaining({ command: "set_notification_context", args: expect.objectContaining({ requireInteraction: false }) }));
      await bridge.set_notification_persistence?.({ seconds: null });
      expect(port.sent.at(-1)).toEqual(expect.objectContaining({ command: "set_notification_context", args: expect.objectContaining({ requireInteraction: true }) }));
    } finally {
      local.restore();
      Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
    }
  });

  it("reports persistence unsupported when browser notifications are unavailable", async () => {
    const original = Object.getOwnPropertyDescriptor(globalThis, "Notification");
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: undefined });
    try {
      await expect(new BrowserBridge(new TestPort() as unknown as MessagePort).get_notification_persistence?.()).resolves.toEqual({ seconds: 5, supported: false, platform: "browser" });
    } finally {
      if (original) Object.defineProperty(globalThis, "Notification", original);
      else delete (globalThis as { Notification?: typeof Notification }).Notification;
    }
  });

  it("does not require interaction for finite persistence or an unsupported indefinite setting", async () => {
    const original = globalThis.Notification;
    const local = installLocalStorage();
    const posted = vi.fn();
    class SupportedNotification {
      public static permission: NotificationPermission = "granted";
      public onclose: (() => void) | null = null;
      public constructor(title: string, options: NotificationOptions) { posted(title, options); }
      public close(): void { this.onclose?.(); }
    }
    Object.defineProperty(SupportedNotification.prototype, "requireInteraction", { configurable: true, value: false });
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: SupportedNotification });
    try {
      local.storage.setItem("peppy.notification-persistence", JSON.stringify({ seconds: 30 }));
      const finitePort = new TestPort();
      new BrowserBridge(finitePort as unknown as MessagePort);
      finitePort.reply({ event: "banner", candidate: { id: "finite", title: "Source", body: "" } });
      expect(posted).toHaveBeenCalledWith("Source", { body: "", tag: "peppy-finite" });

      local.storage.removeItem("peppy.notification-persistence");
      const defaultPort = new TestPort();
      new BrowserBridge(defaultPort as unknown as MessagePort);
      defaultPort.reply({ event: "banner", candidate: { id: "default", title: "Source", body: "" } });
      expect(posted).toHaveBeenLastCalledWith("Source", { body: "", tag: "peppy-default" });

      class UnsupportedNotification {
        public static permission: NotificationPermission = "granted";
        public onclose: (() => void) | null = null;
        public constructor(title: string, options: NotificationOptions) { posted(title, options); }
        public close(): void { this.onclose?.(); }
      }
      Object.defineProperty(globalThis, "Notification", { configurable: true, value: UnsupportedNotification });
      local.storage.setItem("peppy.notification-persistence", JSON.stringify({ seconds: null }));
      const unsupportedPort = new TestPort();
      const unsupported = new BrowserBridge(unsupportedPort as unknown as MessagePort);
      await expect(unsupported.get_notification_persistence?.()).resolves.toEqual({ seconds: null, supported: false, platform: "browser" });
      unsupportedPort.reply({ event: "banner", candidate: { id: "unsupported", title: "Source", body: "" } });
      expect(posted).toHaveBeenLastCalledWith("Source", { body: "", tag: "peppy-unsupported" });
    } finally {
      local.restore();
      Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
    }
  });

  it("refreshes notification context only for persistence storage changes and removes the listener on dispose", async () => {
    const port = new TestPort();
    const add = vi.spyOn(window, "addEventListener");
    const remove = vi.spyOn(window, "removeEventListener");
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const context = bridge.set_notification_context("settings");
    port.reply({ id: 1, ok: true, value: undefined });
    await context;
    port.sent.length = 0;
    try {
      window.dispatchEvent(new StorageEvent("storage", { key: "another-key" }));
      expect(port.sent).toEqual([]);
      window.dispatchEvent(new StorageEvent("storage", { key: "peppy.notification-persistence" }));
      expect(port.sent).toHaveLength(1);
      window.dispatchEvent(new StorageEvent("storage", { key: null }));
      expect(port.sent).toHaveLength(2);
      expect(add).toHaveBeenCalledWith("storage", expect.any(Function));

      bridge.dispose();
      port.sent.length = 0;
      window.dispatchEvent(new StorageEvent("storage", { key: "peppy.notification-persistence" }));
      expect(port.sent).toEqual([]);
      expect(remove).toHaveBeenCalledWith("storage", expect.any(Function));
    } finally {
      add.mockRestore();
      remove.mockRestore();
    }
  });

  it("reports local persistence write failures without exposing storage details", async () => {
    const local = installLocalStorage();
    const failure = vi.spyOn(local.storage, "setItem").mockImplementation(() => { throw new Error("quota"); });
    try {
      await expect(new BrowserBridge(new TestPort() as unknown as MessagePort).set_notification_persistence({ seconds: 30 }))
        .rejects.toMatchObject({ code: "notification-persistence", message: "Notification persistence could not be saved." });
    } finally {
      failure.mockRestore();
      local.restore();
    }
  });

  it("parses only server-shaped vault request snapshots", () => {
    expect(parseVaultRequestSnapshot(JSON.stringify({ type: "snapshot", requests: [{ request_id: "request", display_name: "Taylor", client: "browser", state: "pending", created_at: "2026-10-12T00:00:00Z", expires_in_seconds: 60 }] }))).toEqual([{ requestId: "request", displayName: "Taylor", client: "browser", state: "pending", createdAt: "2026-10-12T00:00:00Z", expiresInSeconds: 60 }]);
    expect(() => parseVaultRequestSnapshot("{}")).toThrow("Invalid vault request snapshot.");
  });

  it("captures and scrubs an invite fragment before bridge use", async () => {
    history.replaceState(null, "", "/#invite=invite-token");
    vi.resetModules();
    const module = await import("./browser-bridge");
    const bridge = new module.BrowserBridge(new TestPort() as unknown as MessagePort);
    await expect(bridge.enrollment_pending_invite()).resolves.toBe(`${location.origin}/#invite=invite-token`);
    await expect(bridge.enrollment_pending_invite()).resolves.toBeNull();
    expect(location.hash).toBe("");
    bridge.dispose();
  });

  it("canonicalizes a captured invite without retaining its tracking path", async () => {
    history.replaceState(null, "", "/join/anything?tracking=value#invite=invite-token");
    vi.resetModules();
    const module = await import("./browser-bridge");
    const bridge = new module.BrowserBridge(new TestPort() as unknown as MessagePort);
    await expect(bridge.enrollment_pending_invite()).resolves.toBe(`${location.origin}/#invite=invite-token`);
    bridge.dispose();
  });

  it("maps bridge calls to typed worker RPC and receives replies", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const state = bridge.load_state("conversation-1");
    expect(port.sent).toEqual([{ id: 1, command: "load_state", args: { conversationId: "conversation-1" } }]);
    port.reply({ id: 1, ok: true, value: { mode: "browser" } });
    await expect(state).resolves.toEqual({ mode: "browser" });
  });

  it("dismisses an open secret dialog before notifying stopped listeners", async () => {
    const restoreShowModal = stubShowModal();
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const trigger = document.createElement("button");
    document.body.append(trigger);
    trigger.focus();
    let stoppedWithDialog = false;
    bridge.onStopped(() => { stoppedWithDialog = document.getElementById("browser-unlock") !== null; });
    try {
      const pending = bridge.unlock_sync();
      const input = document.getElementById("browser-unlock-passphrase") as HTMLInputElement;
      input.value = "secret";
      port.reply({ event: "stopped", reason: "fatal" });
      await expect(pending).resolves.toBeUndefined();
      expect(input.value).toBe("");
      expect(document.getElementById("browser-unlock")).toBeNull();
      expect(document.activeElement).toBe(trigger);
      expect(stoppedWithDialog).toBe(false);
      expect(port.sent.filter(message => (message as { command?: string }).command === "unlock")).toEqual([]);
    } finally {
      trigger.remove();
      restoreShowModal();
    }
  });

  const stoppedCredentialCases: Array<[string, string, string[], (bridge: BrowserBridge) => Promise<unknown>]> = [
    ["owner credentials", "browser-enrollment-owner", ["setupToken", "adminPassword", "adminPasswordConfirm"], (bridge: BrowserBridge) => bridge.enrollment_create_owner()],
    ["owner setup-code correction", "browser-enrollment-owner-code", ["setupToken"], (bridge: BrowserBridge) => bridge.enrollment_create_owner()],
    ["vault credentials", "browser-enrollment-vault", ["adminPassword", "adminPasswordConfirm"], (bridge: BrowserBridge) => bridge.enrollment_create_vault({ username: "vault" })],
    ["vault password correction", "browser-enrollment-vault-password", ["adminPassword", "adminPasswordConfirm"], (bridge: BrowserBridge) => bridge.enrollment_create_vault({ username: "vault" })],
    ["community sign-in", "browser-enrollment-signin", ["adminPassword"], (bridge: BrowserBridge) => bridge.enrollment_sign_in()],
    ["shared-secret admission", "browser-enrollment-secret", ["passphrase"], (bridge: BrowserBridge) => bridge.enrollment_connect_shared_secret()],
  ];

  it.each(stoppedCredentialCases)("scrubs and cancels %s when the worker stops", async (_name, id, fields, begin) => {
    const restoreShowModal = stubShowModal();
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const state = bridge as unknown as {
      enrollmentMode: "community";
      setupCodeRequired: boolean;
      ownerClaimDraft?: { adminPassword: string; passphrase: string };
      vaultClaimDraft?: { username: string; adminPassword: string; passphrase: string };
    };
    state.enrollmentMode = "community";
    if (id === "browser-enrollment-owner-code") state.ownerClaimDraft = { adminPassword: "retained-owner-password", passphrase: "retained-owner-secret" };
    if (id === "browser-enrollment-vault-password") state.vaultClaimDraft = { username: "vault", adminPassword: "", passphrase: "retained-vault-secret" };
    const trigger = document.createElement("button");
    document.body.append(trigger);
    trigger.focus();
    let draftsClearedBeforeStopped = false;
    bridge.onStopped(() => { draftsClearedBeforeStopped = state.ownerClaimDraft === undefined && state.vaultClaimDraft === undefined; });
    try {
      const pending = begin(bridge);
      const inputs = fields.map(name => document.getElementById(`${id}-${name}`) as HTMLInputElement);
      inputs.forEach(input => { input.value = "secret"; });
      port.reply({ event: "stopped", reason: "fatal" });

      await expect(pending).rejects.toMatchObject({ code: "stopped" });
      expect(inputs.map(input => input.value)).toEqual(fields.map(() => ""));
      expect(document.getElementById(id)).toBeNull();
      expect(document.activeElement).toBe(trigger);
      expect(draftsClearedBeforeStopped).toBe(true);
      expect(port.sent).toEqual([]);
    } finally {
      trigger.remove();
      restoreShowModal();
    }
  });

  const generatedPhraseCases: Array<[string, string, (bridge: BrowserBridge) => Promise<unknown>]> = [
    ["owner", "browser-enrollment-owner", (bridge: BrowserBridge) => bridge.enrollment_create_owner()],
    ["vault", "browser-enrollment-vault", (bridge: BrowserBridge) => bridge.enrollment_create_vault({ username: "vault" })],
  ];

  it.each(generatedPhraseCases)("scrubs the generated phrase acknowledgement for %s before it can invoke the enrollment RPC", async (_name, formId, begin) => {
    const restoreShowModal = stubShowModal();
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const state = bridge as unknown as { enrollmentMode: "community"; setupCodeRequired: boolean };
    state.enrollmentMode = "community";
    const trigger = document.createElement("button");
    document.body.append(trigger);
    trigger.focus();
    try {
      const pending = begin(bridge);
      for (const field of ["setupToken", "adminPassword", "adminPasswordConfirm"]) {
        const input = document.getElementById(`${formId}-${field}`) as HTMLInputElement | null;
        if (input) input.value = field.includes("Password") ? "password-password" : "setup-token";
      }
      document.getElementById(`${formId}-form`)!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toContainEqual(expect.objectContaining({ command: "enrollment_generate_secret" })));
      const generated = port.sent.find(message => (message as { command?: string }).command === "enrollment_generate_secret") as { id: number; command: string };
      expect(generated.command).toBe("enrollment_generate_secret");
      port.reply({ id: generated.id, ok: true, value: { passphrase: "generated phrase" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());
      const secret = document.getElementById("browser-enrollment-owner-secret-passphrase") as HTMLInputElement;
      const acknowledgement = document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement;
      acknowledgement.checked = true;
      acknowledgement.dispatchEvent(new Event("change"));
      port.reply({ event: "stopped", reason: "fatal" });

      await expect(pending).rejects.toMatchObject({ code: "stopped" });
      expect(secret.value).toBe("");
      expect(acknowledgement.checked).toBe(false);
      expect(document.getElementById("browser-enrollment-owner-secret")).toBeNull();
      expect(document.activeElement).toBe(trigger);
      expect(port.sent.filter(message => (message as { command?: string }).command === "enrollment_create_owner" || (message as { command?: string }).command === "enrollment_create_vault")).toEqual([]);
    } finally {
      trigger.remove();
      restoreShowModal();
    }
  });

  it("flushes pending draft sync when the page hides or unloads, then removes lifecycle listeners", () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const visibility = Object.getOwnPropertyDescriptor(document, "visibilityState");
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });

    try {
      document.dispatchEvent(new Event("visibilitychange"));
      expect(port.sent).toContainEqual({ id: 1, command: "flush_draft_sync", args: {} });

      window.dispatchEvent(new PageTransitionEvent("pagehide"));
      expect(port.sent).toContainEqual({ id: 2, command: "flush_draft_sync", args: {} });

      bridge.dispose();
      document.dispatchEvent(new Event("visibilitychange"));
      window.dispatchEvent(new PageTransitionEvent("pagehide"));
      expect(port.sent).toHaveLength(3);
    } finally {
      if (visibility) Object.defineProperty(document, "visibilityState", visibility);
      else delete (document as { visibilityState?: unknown }).visibilityState;
    }
  });

  it("forwards conversation pin mutations with the canonical arguments", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const pinned = bridge.set_conversation_pinned("conversation-1", true);

    expect(port.sent).toEqual([{ id: 1, command: "set_conversation_pinned", args: { conversationId: "conversation-1", pinned: true } }]);
    port.reply({ id: 1, ok: true, value: {} });
    await expect(pinned).resolves.toEqual({});
    bridge.dispose();
  });

  it("forwards personal nickname sets and clears with the canonical arguments", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const set = bridge.set_conversation_nickname("conversation-1", "Mom");

    expect(port.sent).toEqual([{ id: 1, command: "set_conversation_nickname", args: { conversationId: "conversation-1", nickname: "Mom" } }]);
    port.reply({ id: 1, ok: true, value: {} });
    await expect(set).resolves.toEqual({});

    const cleared = bridge.set_conversation_nickname("conversation-1", null);
    expect(port.sent.at(-1)).toEqual({ id: 2, command: "set_conversation_nickname", args: { conversationId: "conversation-1", nickname: null } });
    port.reply({ id: 2, ok: true, value: {} });
    await expect(cleared).resolves.toEqual({});
    bridge.dispose();
  });

  it("prepares pasted images through the attachment worker command", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const bytes = new Uint8Array([1, 2, 3]).buffer;
    const prepared = bridge.prepare_pasted_attachments([{ bytes, name: "pasted.png", mediaType: "image/png" }]);

    expect(port.sent).toEqual([{ id: 1, command: "prepare_attachment", args: { bytes, displayName: "pasted.png", mediaType: "image/png" } }]);
    port.reply({ id: 1, ok: true, value: { id: "attachment-1", name: "pasted.png", mediaType: "image/png", byteSize: 3, state: "ready" } });
    await expect(prepared).resolves.toMatchObject({ views: [{ id: "attachment-1" }], failures: [] });
    bridge.dispose();
  });

  it("prepares pasted images independently, transferring accepted bytes and retaining partial success", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const first = new Uint8Array([1]).buffer;
    const second = new Uint8Array([2]).buffer;
    const prepared = bridge.prepare_pasted_attachments([
      { bytes: first, name: "first.png", mediaType: "image/png" },
      { bytes: second, name: "second.png", mediaType: "image/png" },
    ]);

    expect(port.sent).toEqual([
      { id: 1, command: "prepare_attachment", args: { bytes: first, displayName: "first.png", mediaType: "image/png" } },
      { id: 2, command: "prepare_attachment", args: { bytes: second, displayName: "second.png", mediaType: "image/png" } },
    ]);
    expect(port.transfers).toEqual([[first], [second]]);
    port.reply({ id: 1, ok: true, value: { id: "attachment-1", name: "first.png", mediaType: "image/png", byteSize: 1, state: "ready" } });
    port.reply({ id: 2, ok: false, error: { code: "storage", message: "disk full" } });

    await expect(prepared).resolves.toMatchObject({
      views: [{ id: "attachment-1" }],
      failures: ["disk full"],
    });
    bridge.dispose();
  });

  it("rejects invalid pasted image types and sizes before posting to the worker", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);

    await expect(bridge.prepare_pasted_attachments([
      { bytes: new ArrayBuffer(1), name: "image.bmp", mediaType: "image/bmp" },
      { bytes: new ArrayBuffer(32 * 1024 * 1024 + 1), name: "large.png", mediaType: "image/png" },
    ])).resolves.toMatchObject({
      views: [],
      failures: ["Only PNG, JPEG, GIF, and WebP images can be pasted.", "Images must be 32 MiB or smaller."],
    });
    expect(port.sent).toEqual([]);
    bridge.dispose();
  });

  it("forwards conversation folder mutations and rejects unknown folders before the worker", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const folder = bridge.set_conversation_folder("conversation-1", "spam");

    expect(port.sent).toEqual([{ id: 1, command: "set_conversation_folder", args: { conversationId: "conversation-1", folder: "spam" } }]);
    port.reply({ id: 1, ok: true, value: {} });
    await expect(folder).resolves.toEqual({});
    await expect(bridge.set_conversation_folder("conversation-1", "trash" as never)).rejects.toMatchObject({ code: "invalid-request", message: "Invalid conversation folder." });
    expect(port.sent).toHaveLength(1);
    bridge.dispose();
  });

  it("forwards sender unblock requests", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const request = bridge.request_sender_unblock("conversation-1");
    expect(port.sent).toEqual([{ id: 1, command: "request_sender_unblock", args: { conversationId: "conversation-1" } }]);
    port.reply({ id: 1, ok: true, value: {} });
    await expect(request).resolves.toEqual({});
    bridge.dispose();
  });

  it("forwards the account-access notice request without arguments", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const access = bridge.account_access();

    expect(port.sent).toEqual([{ id: 1, command: "account_access", args: {} }]);
    port.reply({ id: 1, ok: true, value: { kind: "none" } });
    await expect(access).resolves.toEqual({ kind: "none" });
    bridge.dispose();
  });

  it("forwards tone reset with a JSON null palette index", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const updated = bridge.set_conversation_tone("contact:+15555550100", null);

    expect(port.sent).toEqual([{ id: 1, command: "set_conversation_tone", args: { seed: "contact:+15555550100", paletteIndex: null } }]);
    port.reply({ id: 1, ok: true, value: {} });
    await expect(updated).resolves.toEqual({});
    bridge.dispose();
  });

  it("sums frozen unread batches after each checkpointed batch acknowledgement", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const marked = bridge.mark_all_read();

    expect(port.sent).toEqual([{ id: 1, command: "unread_message_batches", args: {} }]);
    port.reply({ id: 1, ok: true, value: [["message-1"], ["message-2"]] });
    await vi.waitFor(() => expect(port.sent[1]).toEqual({ id: 2, command: "mark_read_batch", args: { messageIds: ["message-1"] } }));
    port.reply({ id: 2, ok: true, value: "1" });
    await vi.waitFor(() => expect(port.sent[2]).toEqual({ id: 3, command: "mark_read_batch", args: { messageIds: ["message-2"] } }));
    port.reply({ id: 3, ok: true, value: "2" });
    await expect(marked).resolves.toBe("3");
    bridge.dispose();
  });

  it("returns zero without a batch mutation when the frozen selection is empty", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const marked = bridge.mark_all_read();

    port.reply({ id: 1, ok: true, value: [] });
    await expect(marked).resolves.toBe("0");
    expect(port.sent).toEqual([{ id: 1, command: "unread_message_batches", args: {} }]);
    bridge.dispose();
  });

  it("stops after a failed batch without resending earlier batches", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const marked = bridge.mark_all_read();

    port.reply({ id: 1, ok: true, value: [["message-1"], ["message-2"]] });
    await vi.waitFor(() => expect(port.sent[1]).toEqual({ id: 2, command: "mark_read_batch", args: { messageIds: ["message-1"] } }));
    port.reply({ id: 2, ok: true, value: "1" });
    await vi.waitFor(() => expect(port.sent[2]).toEqual({ id: 3, command: "mark_read_batch", args: { messageIds: ["message-2"] } }));
    port.reply({ id: 3, ok: false, error: { code: "core", message: "failed" } });
    await expect(marked).rejects.toMatchObject({ code: "core" });
    expect(port.sent).toHaveLength(3);
    bridge.dispose();
  });

  it("rejects a malformed batch acknowledgement without repeating the batch", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const marked = bridge.mark_all_read();

    port.reply({ id: 1, ok: true, value: [["message-1"]] });
    await vi.waitFor(() => expect(port.sent[1]).toEqual({ id: 2, command: "mark_read_batch", args: { messageIds: ["message-1"] } }));
    port.reply({ id: 2, ok: true, value: "01" });
    await expect(marked).rejects.toMatchObject({ code: "unavailable" });
    expect(port.sent).toHaveLength(2);
    bridge.dispose();
  });

  it("forwards flat metadata and search/history bridge contracts", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const state = bridge.load_state("conversation-1", undefined, { metadataOnly: true });
    const singleConversation = bridge.load_state("conv-1", "msg-anchor-1", { conversationOnly: true });
    const explicitFull = bridge.load_state("conv-2", undefined, { conversationOnly: false });
    const search = bridge.search_local({ query: "hello", kind: "message", limit: 6 });
    const index = bridge.advance_search_index({ budgetRows: 100 });
    const window = bridge.load_message_window({ direction: "around", conversationId: "conversation-1", messageId: "message-1" });
    expect(port.sent).toEqual([
      { id: 1, command: "load_state", args: { conversationId: "conversation-1", metadataOnly: true } },
      { id: 2, command: "load_state", args: { conversationId: "conv-1", historyFromMessageId: "msg-anchor-1", conversationOnly: true } },
      { id: 3, command: "load_state", args: { conversationId: "conv-2", conversationOnly: false } },
      { id: 4, command: "search_local", args: { query: "hello", kind: "message", limit: 6 } },
      { id: 5, command: "advance_search_index", args: { budgetRows: 100 } },
      { id: 6, command: "load_message_window", args: { direction: "around", conversationId: "conversation-1", messageId: "message-1" } },
    ]);
    port.reply({ id: 1, ok: true, value: {} });
    port.reply({ id: 2, ok: true, value: {} });
    port.reply({ id: 3, ok: true, value: {} });
    port.reply({ id: 4, ok: true, value: { query: "hello", items: [], indexState: "indexing", hasMore: {} } });
    port.reply({ id: 5, ok: true, value: { indexState: "indexing", processed: 100, remaining: 1 } });
    port.reply({ id: 6, ok: true, value: { conversationId: "conversation-1", messages: [], hasOlder: false, hasNewer: false } });
    await expect(state).resolves.toEqual({});
    await expect(singleConversation).resolves.toEqual({});
    await expect(explicitFull).resolves.toEqual({});
    await expect(search).resolves.toMatchObject({ query: "hello" });
    await expect(index).resolves.toMatchObject({ processed: 100 });
    await expect(window).resolves.toMatchObject({ conversationId: "conversation-1" });
    bridge.dispose();
  });

  it("normalizes RCS attachment fields from a message-window response", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const window = bridge.load_message_window({ direction: "around", conversationId: "conversation-1", messageId: "message-1" });

    port.reply({
      id: 1,
      ok: true,
      value: {
        conversationId: "conversation-1",
        hasOlder: false,
        hasNewer: false,
        messages: [{
          id: "message-1",
          attachments: [
            { id: "attachment-valid", rcsState: "failed", rcsSendStatus: "not_sent", index: 0 },
            { id: "attachment-invalid", rcsState: "invalid", rcsSendStatus: "invalid", index: -1 },
          ],
        }],
      },
    });

    await expect(window).resolves.toEqual({
      conversationId: "conversation-1",
      hasOlder: false,
      hasNewer: false,
      messages: [{
        id: "message-1",
        attachments: [
          { id: "attachment-valid", rcsState: "failed", rcsSendStatus: "not_sent", index: 0 },
          { id: "attachment-invalid" },
        ],
      }],
    });
    bridge.dispose();
  });

  it("forwards history search commands with only the operation or attempt identity", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const operationId = "018f2c5e-6a3b-7c4d-8e5f-0123456789ab";
    const attemptId = "018f2c5e-6a3b-7c4d-8e5f-0123456789ac";
    const snapshot = { state: "idle", canSearchFurther: false, progressVersion: "0", indexVersion: "0" };
    const read = bridge.get_history_search();
    const started = bridge.start_history_search({ operationId, query: "private search text" } as StartHistorySearchInput);
    const cancelled = bridge.cancel_history_search({ attemptId, query: "private search text" } as HistorySearchAttemptInput);
    expect(port.sent).toEqual([
      { id: 1, command: "get_history_search", args: {} },
      { id: 2, command: "start_history_search", args: { operationId } },
      { id: 3, command: "cancel_history_search", args: { attemptId } },
    ]);
    port.reply({ id: 1, ok: true, value: snapshot });
    port.reply({ id: 2, ok: true, value: snapshot });
    port.reply({ id: 3, ok: true, value: snapshot });
    await expect(read).resolves.toEqual(snapshot);
    await expect(started).resolves.toEqual(snapshot);
    await expect(cancelled).resolves.toEqual(snapshot);
    bridge.dispose();
  });

  it.each([
    { code: "draft-send-unconfirmed", revision: "9", expected: "9" },
    { code: "draft-send-unconfirmed", revision: "0", expected: undefined },
    { code: "draft-send-unconfirmed", revision: "18446744073709551616", expected: undefined },
    { code: "draft-earlier-send-unconfirmed", revision: "9", expected: undefined },
  ])("sanitizes submitted revision for $code ($revision)", async ({ code, revision, expected }) => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const result = bridge.load_state();
    port.reply({ id: 1, ok: false, error: { code, message: "Unavailable", submittedRevision: revision } });
    await expect(result).rejects.toMatchObject({ code, submittedRevision: expected });
    bridge.dispose();
  });

  it("routes roster and revoke requests through the active browser worker", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const roster = bridge.list_devices();
    const revoked = bridge.revoke_device("device-id");
    const renamed = bridge.rename_device("device-id", "Phone");
    expect(port.sent).toEqual([
      { id: 1, command: "list_devices", args: {} },
      { id: 2, command: "revoke_device", args: { deviceId: "device-id" } },
      { id: 3, command: "rename_device", args: { deviceId: "device-id", name: "Phone" } },
    ]);
    port.reply({ id: 1, ok: true, value: { currentDeviceId: "device-id", devices: [] } });
    port.reply({ id: 2, ok: false, error: { code: "owner_required", message: "Denied" } });
    port.reply({ id: 3, ok: true, value: undefined });
    await expect(roster).resolves.toEqual({ currentDeviceId: "device-id", devices: [] });
    await expect(revoked).rejects.toMatchObject({ code: "owner_required" });
    await expect(renamed).resolves.toBeUndefined();
    bridge.dispose();
  });

  it("routes scan request and status through the active browser worker", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const request = bridge.request_contact_sync("book-id");
    const status = bridge.get_contact_sync_request("book-id");
    expect(port.sent).toEqual([
      { id: 1, command: "request_contact_sync", args: { bookId: "book-id" } },
      { id: 2, command: "get_contact_sync_request", args: { bookId: "book-id" } },
    ]);
    port.reply({ id: 1, ok: true, value: { requestId: "request", bookId: "book-id", state: "queued", expiresAt: 1 } });
    port.reply({ id: 2, ok: true, value: null });
    await expect(request).resolves.toMatchObject({ state: "queued" });
    await expect(status).resolves.toBeNull();
    bridge.dispose();
  });

  it("forwards management commands only to the browser worker", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const management = bridge.enrollment_management();
    expect(port.sent).toEqual([{ id: 1, command: "enrollment_management", args: {} }]);
    port.reply({ id: 1, ok: true, value: { vault_id: "vault", devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 } });
    await expect(management).resolves.toMatchObject({ vault_id: "vault" });
  });

  it("does not rotate after the worker observes a claimed phone", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const rotation = bridge.enrollment_rotate_phone("shared_secret");
    port.reply({ id: 1, ok: true, value: { mode: "community", stage: "waiting_phone" } });
    await vi.waitFor(() => expect(port.sent[1]).toEqual({ id: 2, command: "enrollment_cancel", args: { waitingOnly: true } }));
    port.reply({ id: 2, ok: true, value: { mode: "community", stage: "verify_phone", verificationCode: "123 456" } });

    await expect(rotation).resolves.toMatchObject({ stage: "verify_phone" });
    expect(port.sent).toHaveLength(2);
    bridge.dispose();
  });

  it("requires saving the generated community owner secret before forwarding it", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      expect(port.sent).toEqual([{ id: 1, command: "enrollment_discover", args: {} }]);
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup" } });
      await expect(discover).resolves.toMatchObject({ stage: "setup" });

      const createOwner = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-setupToken") as HTMLInputElement).value = "setup-token";
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "admin-password";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      expect(port.sent[1]).toEqual({ id: 2, command: "enrollment_generate_secret", args: {} });
      port.reply({ id: 2, ok: true, value: { passphrase: "generated-vault-secret" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());

      const secret = document.getElementById("browser-enrollment-owner-secret-passphrase") as HTMLInputElement;
      const acknowledgement = document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement;
      const submit = document.getElementById("browser-enrollment-owner-secret-submit") as HTMLButtonElement;
      expect(document.getElementById("browser-enrollment-owner-secret-heading")!.textContent).toBe("Save your Vault key phrase");
      expect(document.getElementById("browser-enrollment-owner-secret-description")!.textContent).toContain("usually have six words");
      expect(document.getElementById("browser-enrollment-owner-secret-description")!.textContent).toContain("not your account or admin password");
      expect(acknowledgement.parentElement!.textContent).toContain("I saved my Vault key phrase");
      expect(secret.value).toBe("generated-vault-secret");
      expect(secret.readOnly).toBe(true);
      expect(submit.disabled).toBe(true);
      document.getElementById("browser-enrollment-owner-secret-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      expect(port.sent).toHaveLength(2);

      acknowledgement.checked = true;
      acknowledgement.dispatchEvent(new Event("change"));
      expect(submit.disabled).toBe(false);
      document.getElementById("browser-enrollment-owner-secret-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      expect(port.sent[2]).toEqual({ id: 3, command: "enrollment_create_owner", args: { setupToken: "setup-token", adminPassword: "admin-password", passphrase: "generated-vault-secret" } });
      expect(secret.value).toBe("");
      expect(secret.isConnected).toBe(false);
      port.reply({ id: 3, ok: true, value: { mode: "community", stage: "ready", owner: true } });
      await expect(createOwner).resolves.toMatchObject({ stage: "ready" });
      expect(document.getElementById("browser-enrollment-owner")).toBeNull();
      expect(document.getElementById("browser-enrollment-owner-secret")).toBeNull();
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("copies only the generated secret without acknowledging or continuing", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const originalClipboard = navigator.clipboard;
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: false } });
      await discover;
      const createOwner = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "admin-password";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { passphrase: "synthetic generated secret" } });
      const copy = await vi.waitFor(() => {
        const button = document.getElementById("browser-enrollment-owner-secret-copy");
        expect(button).toBeInstanceOf(HTMLButtonElement);
        return button as HTMLButtonElement;
      });

      copy.click();

      await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith("synthetic generated secret"));
      expect(copy.textContent).toBe("Copied");
      expect((document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement).checked).toBe(false);
      expect((document.getElementById("browser-enrollment-owner-secret-submit") as HTMLButtonElement).disabled).toBe(true);
      expect(port.sent).toHaveLength(2);
      (document.getElementById("browser-enrollment-owner-secret-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      port.reply({ id: 3, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: false } });
      await createOwner;
    } finally {
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: originalClipboard });
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("reports missing and rejected clipboard writes and allows a retry", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const writeText = vi.fn().mockRejectedValueOnce(new Error("denied")).mockResolvedValueOnce(undefined);
    const originalClipboard = navigator.clipboard;
    const clipboard: { writeText?: typeof writeText } = {};
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: clipboard });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "hosted", stage: "setup" } });
      await discover;
      const createOwner = bridge.enrollment_create_owner();
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { passphrase: "synthetic generated secret" } });
      const copy = await vi.waitFor(() => {
        const button = document.getElementById("browser-enrollment-owner-secret-copy");
        expect(button).toBeInstanceOf(HTMLButtonElement);
        return button as HTMLButtonElement;
      });

      copy.click();
      await vi.waitFor(() => expect(copy.textContent).toBe("Could not copy. Try again."));
      clipboard.writeText = writeText;
      copy.click();
      await vi.waitFor(() => expect(copy.textContent).toBe("Could not copy. Try again."));
      copy.click();
      await vi.waitFor(() => expect(copy.textContent).toBe("Copied"));
      expect(writeText).toHaveBeenCalledTimes(2);
      expect(port.sent).toHaveLength(2);
      (document.getElementById("browser-enrollment-owner-secret-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      port.reply({ id: 3, ok: true, value: { mode: "hosted", stage: "setup" } });
      await createOwner;
    } finally {
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: originalClipboard });
      bridge.dispose();
      restoreShowModal();
    }
  });

  it.each(["resolve", "reject"])("does not restore copy feedback after close when the write settles with %s", async (outcome) => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    let settleCopy: (() => void) | undefined;
    const originalClipboard = navigator.clipboard;
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: vi.fn(() => new Promise<void>((resolve, reject) => {
      settleCopy = () => outcome === "resolve" ? resolve() : reject(new Error("Clipboard denied"));
    })) } });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "hosted", stage: "setup" } });
      await discover;
      const createOwner = bridge.enrollment_create_owner();
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { passphrase: "synthetic generated secret" } });
      const copy = await vi.waitFor(() => {
        const button = document.getElementById("browser-enrollment-owner-secret-copy");
        expect(button).toBeInstanceOf(HTMLButtonElement);
        return button as HTMLButtonElement;
      });
      const status = document.getElementById("browser-enrollment-owner-secret-copy-status")!;
      copy.click();
      (document.getElementById("browser-enrollment-owner-secret-cancel") as HTMLButtonElement).click();

      settleCopy?.();
      await Promise.resolve();
      expect(copy.textContent).toBe("Copy Vault key phrase");
      expect(status.textContent).toBe("");
      expect(document.getElementById("browser-enrollment-owner-secret")).toBeNull();
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      port.reply({ id: 3, ok: true, value: { mode: "hosted", stage: "setup" } });
      await createOwner;
    } finally {
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: originalClipboard });
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("omits the browser setup-code field for an explicitly open server", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: false } });
      await discover;

      const createOwner = bridge.enrollment_create_owner();
      expect(document.getElementById("browser-enrollment-owner-setupToken")).toBeNull();
      expect(document.getElementById("browser-enrollment-owner-form")?.getAttribute("data-setup-mode")).toBe("open");
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: false } });
      await createOwner;
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("cancels owner setup and generated-secret acknowledgement without creating an owner", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup" } });
      await discover;

      const cancelSetup = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      expect(port.sent[1]).toEqual({ id: 2, command: "enrollment_status", args: {} });
      port.reply({ id: 2, ok: true, value: { mode: "community", stage: "setup" } });
      await expect(cancelSetup).resolves.toMatchObject({ stage: "setup" });

      const cancelSecret = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-setupToken") as HTMLInputElement).value = "setup-token";
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "admin-password";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      port.reply({ id: 3, ok: true, value: { passphrase: "generated-vault-secret" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());
      (document.getElementById("browser-enrollment-owner-secret-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(4));
      expect(port.sent[3]).toEqual({ id: 4, command: "enrollment_status", args: {} });
      port.reply({ id: 4, ok: true, value: { mode: "community", stage: "setup" } });
      await expect(cancelSecret).resolves.toMatchObject({ stage: "setup" });
      expect(port.sent).not.toContainEqual(expect.objectContaining({ command: "enrollment_create_owner" }));
      expect(document.getElementById("browser-enrollment-owner-secret")).toBeNull();
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("creates a hosted owner only after acknowledging its generated secret", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "hosted", stage: "setup" } });
      await discover;

      const createOwner = bridge.enrollment_create_owner();
      expect(document.getElementById("browser-enrollment-owner")).toBeNull();
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      expect(port.sent[1]).toEqual({ id: 2, command: "enrollment_generate_secret", args: {} });
      port.reply({ id: 2, ok: true, value: { passphrase: "hosted-vault-secret" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());
      const acknowledgement = document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement;
      acknowledgement.checked = true;
      acknowledgement.dispatchEvent(new Event("change"));
      document.getElementById("browser-enrollment-owner-secret-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      expect(port.sent[2]).toEqual({ id: 3, command: "enrollment_create_owner", args: { passphrase: "hosted-vault-secret" } });
      port.reply({ id: 3, ok: true, value: { mode: "hosted", stage: "ready", owner: true } });
      await expect(createOwner).resolves.toMatchObject({ stage: "ready" });
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("retries a failed owner claim with the same private draft", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup" } });
      await discover;

      const firstAttempt = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-setupToken") as HTMLInputElement).value = "setup-token";
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "admin-password";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { passphrase: "generated-vault-secret" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());
      const acknowledgement = document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement;
      acknowledgement.checked = true;
      acknowledgement.dispatchEvent(new Event("change"));
      document.getElementById("browser-enrollment-owner-secret-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      const firstRequest = port.sent[2];
      port.reply({ id: 3, ok: true, value: { mode: "community", stage: "error", errorCode: "network-failed" } });
      await expect(firstAttempt).resolves.toMatchObject({ stage: "error" });

      const retry = bridge.enrollment_create_owner();
      expect(port.sent).toHaveLength(4);
      expect(firstRequest).toEqual({ id: 3, command: "enrollment_create_owner", args: { setupToken: "setup-token", adminPassword: "admin-password", passphrase: "generated-vault-secret" } });
      expect(port.sent[3]).toEqual({ id: 4, command: "enrollment_create_owner", args: { setupToken: "setup-token", adminPassword: "admin-password", passphrase: "generated-vault-secret" } });
      port.reply({ id: 4, ok: true, value: { mode: "community", stage: "ready", owner: true } });
      await expect(retry).resolves.toMatchObject({ stage: "ready" });
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("asks only for a corrected setup code after an invalid setup-token response", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: true } });
      await discover;

      const firstAttempt = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-setupToken") as HTMLInputElement).value = "wrong-code";
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "admin-password";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { passphrase: "generated-vault-secret" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());
      const acknowledgement = document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement;
      acknowledgement.checked = true;
      acknowledgement.dispatchEvent(new Event("change"));
      document.getElementById("browser-enrollment-owner-secret-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      port.reply({ id: 3, ok: true, value: { mode: "community", stage: "error", errorCode: "invalid_setup_token" } });
      await expect(firstAttempt).resolves.toMatchObject({ stage: "error" });

      const retry = bridge.enrollment_create_owner();
      expect(document.getElementById("browser-enrollment-owner-code")).not.toBeNull();
      expect(document.getElementById("browser-enrollment-owner-code-adminPassword")).toBeNull();
      (document.getElementById("browser-enrollment-owner-code-setupToken") as HTMLInputElement).value = "correct-code";
      document.getElementById("browser-enrollment-owner-code-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(4));
      expect(port.sent[3]).toEqual({ id: 4, command: "enrollment_create_owner", args: { setupToken: "correct-code", adminPassword: "admin-password", passphrase: "generated-vault-secret" } });
      port.reply({ id: 4, ok: true, value: { mode: "community", stage: "ready", owner: true } });
      await expect(retry).resolves.toMatchObject({ stage: "ready" });
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("keeps the owner draft when corrected setup-code entry is cancelled", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: true } });
      await discover;

      const firstAttempt = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-setupToken") as HTMLInputElement).value = "wrong-code";
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "admin-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "admin-password";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { passphrase: "generated-vault-secret" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());
      const acknowledgement = document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement;
      acknowledgement.checked = true;
      acknowledgement.dispatchEvent(new Event("change"));
      document.getElementById("browser-enrollment-owner-secret-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      port.reply({ id: 3, ok: true, value: { mode: "community", stage: "error", errorCode: "invalid_setup_token" } });
      await firstAttempt;

      const cancelledCorrection = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-code-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(4));
      expect(port.sent[3]).toEqual({ id: 4, command: "enrollment_status", args: {} });
      port.reply({ id: 4, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: true } });
      await cancelledCorrection;

      const secondCorrection = bridge.enrollment_create_owner();
      expect(document.getElementById("browser-enrollment-owner-code")).not.toBeNull();
      expect(document.getElementById("browser-enrollment-owner-code-adminPassword")).toBeNull();
      (document.getElementById("browser-enrollment-owner-code-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(5));
      port.reply({ id: 5, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: true } });
      await secondCorrection;
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("re-collects mismatched owner passwords without generating a secret and preserves the setup code", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: true } });
      await discover;

      const createOwner = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-setupToken") as HTMLInputElement).value = "setup-token";
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "matching-password";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "different-password";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));

      await vi.waitFor(() => expect(document.querySelector("#browser-enrollment-owner [role=alert]")?.textContent).toBeTruthy());
      expect(port.sent).toHaveLength(1);
      expect((document.getElementById("browser-enrollment-owner-setupToken") as HTMLInputElement).value).toBe("setup-token");
      expect((document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value).toBe("");
      expect((document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value).toBe("");

      (document.getElementById("browser-enrollment-owner-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      expect(port.sent[1]).toEqual({ id: 2, command: "enrollment_status", args: {} });
      port.reply({ id: 2, ok: true, value: { mode: "community", stage: "setup" } });
      await createOwner;
      expect(port.sent).not.toContainEqual(expect.objectContaining({ command: "enrollment_create_owner" }));
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("rejects invalid owner-password byte lengths before generating a secret", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const discover = bridge.enrollment_discover();
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: false } });
      await discover;

      const createOwner = bridge.enrollment_create_owner();
      (document.getElementById("browser-enrollment-owner-adminPassword") as HTMLInputElement).value = "short-pass";
      (document.getElementById("browser-enrollment-owner-adminPasswordConfirm") as HTMLInputElement).value = "short-pass";
      document.getElementById("browser-enrollment-owner-form")!.dispatchEvent(new Event("submit", { cancelable: true }));

      await vi.waitFor(() => expect(document.querySelector("#browser-enrollment-owner [role=alert]")?.textContent).toBeTruthy());
      expect(port.sent).toHaveLength(1);
      (document.getElementById("browser-enrollment-owner-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { mode: "community", stage: "setup", setupCodeRequired: false } });
      await createOwner;
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("confirms corrected vault passwords before retrying an invalid password", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const firstAttempt = bridge.enrollment_create_vault({ username: "taylor" });
      (document.getElementById("browser-enrollment-vault-adminPassword") as HTMLInputElement).value = "original-password";
      (document.getElementById("browser-enrollment-vault-adminPasswordConfirm") as HTMLInputElement).value = "original-password";
      document.getElementById("browser-enrollment-vault-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(1));
      expect(port.sent[0]).toEqual({ id: 1, command: "enrollment_generate_secret", args: {} });
      port.reply({ id: 1, ok: true, value: { passphrase: "generated-vault-secret" } });
      await vi.waitFor(() => expect(document.getElementById("browser-enrollment-owner-secret")).not.toBeNull());
      const acknowledgement = document.getElementById("browser-enrollment-owner-secret-acknowledged") as HTMLInputElement;
      acknowledgement.checked = true;
      acknowledgement.dispatchEvent(new Event("change"));
      document.getElementById("browser-enrollment-owner-secret-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(2));
      port.reply({ id: 2, ok: true, value: { mode: "community", stage: "error", errorCode: "invalid_admin_password" } });
      await expect(firstAttempt).resolves.toMatchObject({ stage: "error" });

      const cancelledCorrection = bridge.enrollment_create_vault({ username: "taylor" });
      (document.getElementById("browser-enrollment-vault-password-cancel") as HTMLButtonElement).click();
      await vi.waitFor(() => expect(port.sent).toHaveLength(3));
      expect(port.sent[2]).toEqual({ id: 3, command: "enrollment_status", args: {} });
      port.reply({ id: 3, ok: true, value: { mode: "community", stage: "invite_approved" } });
      await expect(cancelledCorrection).resolves.toMatchObject({ stage: "invite_approved" });

      const retry = bridge.enrollment_create_vault({ username: "taylor" });
      (document.getElementById("browser-enrollment-vault-password-adminPassword") as HTMLInputElement).value = "corrected-password";
      (document.getElementById("browser-enrollment-vault-password-adminPasswordConfirm") as HTMLInputElement).value = "different-password";
      document.getElementById("browser-enrollment-vault-password-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(document.querySelector("#browser-enrollment-vault-password [role=alert]")?.textContent).toBeTruthy());
      expect(port.sent).toHaveLength(3);

      (document.getElementById("browser-enrollment-vault-password-adminPassword") as HTMLInputElement).value = "corrected-password";
      (document.getElementById("browser-enrollment-vault-password-adminPasswordConfirm") as HTMLInputElement).value = "corrected-password";
      document.getElementById("browser-enrollment-vault-password-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(4));
      expect(port.sent[3]).toEqual({ id: 4, command: "enrollment_create_vault", args: { username: "taylor", adminPassword: "corrected-password", passphrase: "generated-vault-secret" } });
      port.reply({ id: 4, ok: true, value: { mode: "community", stage: "ready" } });
      await expect(retry).resolves.toMatchObject({ stage: "ready" });
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("keeps browser sign-in as a single password entry", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const signIn = bridge.enrollment_sign_in();
      expect(document.getElementById("browser-enrollment-signin-adminPasswordConfirm")).toBeNull();
      (document.getElementById("browser-enrollment-signin-adminPassword") as HTMLInputElement).value = "existing-password";
      document.getElementById("browser-enrollment-signin-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(1));
      expect(port.sent[0]).toEqual({ id: 1, command: "enrollment_sign_in", args: { adminPassword: "existing-password" } });
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "ready" } });
      await expect(signIn).resolves.toMatchObject({ stage: "ready" });
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("surfaces host denials instead of pretending native features succeeded", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const result = bridge.save_draft({ id: "draft", conversationId: "conversation", text: "hello", recipientIds: [], attachmentIds: [], expectedRevision: "1" });
    port.reply({ id: 1, ok: false, error: { code: "invalid-request", message: "Denied" } });
    await expect(result).rejects.toMatchObject({ code: "invalid-request", message: "Denied" });
    await expect(bridge.open_composer()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.get_app_lock_status()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.retry_app_lock_check()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.startup_status()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.hosted_sign_in("apple")).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.hosted_delete_account()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.store_products()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.store_purchase("product-id")).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.store_restore()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.open_store_subscriptions()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.open_play_subscriptions()).rejects.toMatchObject({ code: "unsupported" });
    await expect(bridge.purchase_options()).resolves.toEqual({ appStore: false, website: true });
  });

  it("reports a website-only default billing summary", async () => {
    const bridge = new BrowserBridge(new TestPort() as unknown as MessagePort);
    await expect(bridge.billing_summary()).resolves.toEqual({ provider: "none", manageableIn: "website", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false });
    bridge.dispose();
  });

  it("round-trips discard requests and moved-draft details", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const discarded = bridge.discard_draft({ id: "draft", conversationId: "conversation", expectedRevision: "1" });
    expect(port.sent).toEqual([{ id: 1, command: "discard_draft", args: { input: { id: "draft", conversationId: "conversation", expectedRevision: "1" } } }]);
    port.reply({ id: 1, ok: false, error: { code: "draft-moved", message: "Moved", conversationId: "conversation-2", currentRevision: "2", draftId: "draft-2" } });
    await expect(discarded).rejects.toMatchObject({ code: "draft-moved", conversationId: "conversation-2", currentRevision: "2", draftId: "draft-2" });
  });

  it("routes compose intent and group member change requests through the worker host", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const begun = bridge.begin_compose_intent({ conversationId: "conversation", recipientIds: ["+15551230001"] });
    expect(port.sent.at(-1)).toEqual({ id: 1, command: "begin_compose_intent", args: { input: { conversationId: "conversation", recipientIds: ["+15551230001"] } } });
    port.reply({ id: 1, ok: true, value: { id: "draft", conversationId: "conversation", revision: "2" } });
    await expect(begun).resolves.toMatchObject({ id: "draft", revision: "2" });

    const ended = bridge.end_compose_intent({ id: "draft", conversationId: "conversation", expectedRevision: "2", returnToConversationId: "origin" });
    expect(port.sent.at(-1)).toEqual({ id: 2, command: "end_compose_intent", args: { input: { id: "draft", conversationId: "conversation", expectedRevision: "2", returnToConversationId: "origin" } } });
    port.reply({ id: 2, ok: true, value: { id: "draft", conversationId: "origin", revision: "3" } });
    await expect(ended).resolves.toMatchObject({ conversationId: "origin" });

    const requested = bridge.request_group_member_change({ conversationId: "conversation", action: "add", member: "+15551230002" });
    expect(port.sent.at(-1)).toEqual({ id: 3, command: "request_group_member_change", args: { input: { conversationId: "conversation", action: "add", member: "+15551230002" } } });
    port.reply({ id: 3, ok: true, value: { accepted: true, requestId: "request-1" } });
    await expect(requested).resolves.toEqual({ accepted: true, requestId: "request-1" });

    const dismissed = bridge.dismiss_group_member_change("request-1");
    expect(port.sent.at(-1)).toEqual({ id: 4, command: "dismiss_group_member_change", args: { requestId: "request-1" } });
    port.reply({ id: 4, ok: true, value: {} });
    await expect(dismissed).resolves.toBeUndefined();
    bridge.dispose();
  });

  it("forwards group name change requests and dismissals with the canonical payloads", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);

    const requested = bridge.request_group_name_change({ conversationId: "conversation", name: "Team" });
    expect(port.sent.at(-1)).toEqual({ id: 1, command: "request_group_name_change", args: { input: { conversationId: "conversation", name: "Team" } } });
    port.reply({ id: 1, ok: true, value: { accepted: true, requestId: "request-1" } });
    await expect(requested).resolves.toEqual({ accepted: true, requestId: "request-1" });

    const refused = bridge.request_group_name_change({ conversationId: "conversation", name: "Team" });
    port.reply({ id: 2, ok: true, value: { accepted: false, reason: "link_unavailable" } });
    await expect(refused).resolves.toEqual({ accepted: false, reason: "link_unavailable" });

    const dismissed = bridge.dismiss_group_name_change("request-1");
    expect(port.sent.at(-1)).toEqual({ id: 3, command: "dismiss_group_name_change", args: { requestId: "request-1" } });
    port.reply({ id: 3, ok: true, value: {} });
    await expect(dismissed).resolves.toBeUndefined();
    bridge.dispose();
  });

  it("opens only a validated billing destination in a new tab", async () => {
    const bridge = new BrowserBridge(new TestPort() as unknown as MessagePort);
    const open = vi.spyOn(window, "open").mockReturnValue(null);

    bridge.setAccountUrl("https://account.example.com/account");
    await bridge.hosted_open_billing();
    expect(open).toHaveBeenCalledWith("https://account.example.com/account", "_blank", "noopener,noreferrer");

    bridge.setAccountUrl(`https://${location.hostname}/account`);
    await expect(bridge.hosted_open_billing()).rejects.toMatchObject({ code: "unsupported" });
    expect(open).toHaveBeenCalledOnce();
  });

  it("notifies all subscriptions when the shared worker changes", () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const listener = vi.fn();
    const unsubscribe = bridge.subscribe(listener);
    port.reply({ event: "changed" });
    unsubscribe();
    port.reply({ event: "changed" });
    expect(listener).toHaveBeenCalledOnce();
  });

  it("forwards each valid ready event to onReady listeners", () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const ready = vi.fn();
    bridge.onReady(ready);
    port.reply({ event: "ready", version: 1 });
    port.reply({ event: "ready", version: 1 });
    expect(ready).toHaveBeenCalledTimes(2);
  });

  it("delivers a valid typing event as a parsed signal and drops invalid payloads", () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const listener = vi.fn();
    const unsubscribe = bridge.subscribe_typing(listener);
    port.reply({ event: "typing", signal: { conversationId: "conversation-1", state: "started", expiresAtMs: "1000", extra: true } });
    port.reply({ event: "typing", signal: { conversationId: "conversation-1", state: "paused" } });
    port.reply({ event: "typing", signal: { conversationId: 7, state: "stopped" } });
    port.reply({ event: "typing" });
    expect(listener).toHaveBeenCalledOnce();
    expect(listener).toHaveBeenCalledWith({ conversationId: "conversation-1", state: "started", expiresAtMs: "1000" });
    unsubscribe();
  });

  it("stops typing delivery after unsubscribe and resolves the typing ready promise", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const listener = vi.fn();
    const unsubscribe = bridge.subscribe_typing(listener);
    await expect(unsubscribe.ready).resolves.toBeUndefined();
    port.reply({ event: "typing", signal: { conversationId: "conversation-1", state: "stopped" } });
    unsubscribe();
    port.reply({ event: "typing", signal: { conversationId: "conversation-1", state: "stopped" } });
    expect(listener).toHaveBeenCalledOnce();
  });

  it("drops typing events after the bridge stops, even for a listener that was never unsubscribed", () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const listener = vi.fn();
    bridge.subscribe_typing(listener);
    port.reply({ event: "typing", signal: { conversationId: "conversation-1", state: "started" } });
    port.reply({ event: "stopped", reason: "locked" });
    port.reply({ event: "typing", signal: { conversationId: "conversation-1", state: "stopped" } });
    expect(listener).toHaveBeenCalledOnce();
  });

  it("sends the typing and sharing commands with their exact argument shapes", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort, 60_000);
    const sending = bridge.send_typing({ conversationId: "conversation-1", state: "started" });
    const sharing = bridge.set_typing_sharing({ enabled: false });
    expect(port.sent).toEqual([
      { id: 1, command: "send_typing", args: { conversationId: "conversation-1", state: "started" } },
      { id: 2, command: "set_typing_sharing", args: { enabled: false } },
    ]);
    port.reply({ id: 1, ok: true, value: undefined });
    port.reply({ id: 2, ok: true, value: undefined });
    await expect(sending).resolves.toBeUndefined();
    await expect(sharing).resolves.toBeUndefined();
  });

  it("rejects requests when a worker response times out", async () => {
    vi.useFakeTimers();
    const bridge = new BrowserBridge(new TestPort() as unknown as MessagePort);
    const request = bridge.load_state();
    const rejection = expect(request).rejects.toMatchObject({ code: "timeout" });
    await vi.advanceTimersByTimeAsync(30_000);
    await rejection;
    vi.useRealTimers();
  });

  it("allows MCP enablement to exceed the default bridge timeout", async () => {
    vi.useFakeTimers();
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const request = bridge.mcp_enable();
    await vi.advanceTimersByTimeAsync(30_000);
    port.reply({ id: 1, ok: true, value: { available: true } });
    await expect(request).resolves.toMatchObject({ available: true });
    vi.useRealTimers();
  });

  it("uses a fresh timeout for each read batch and stops at a timed-out later batch", async () => {
    vi.useFakeTimers();
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort, 100);
    const marked = bridge.mark_all_read();

    port.reply({ id: 1, ok: true, value: [["message-1"], ["message-2"]] });
    await vi.advanceTimersByTimeAsync(0);
    expect(port.sent[1]).toMatchObject({ command: "mark_read_batch" });
    await vi.advanceTimersByTimeAsync(99);
    port.reply({ id: 2, ok: true, value: "1" });
    await vi.advanceTimersByTimeAsync(0);
    expect(port.sent[2]).toMatchObject({ command: "mark_read_batch", args: { messageIds: ["message-2"] } });
    const rejection = expect(marked).rejects.toMatchObject({ code: "timeout" });
    await vi.advanceTimersByTimeAsync(100);

    await rejection;
    expect(port.sent).toHaveLength(3);
    bridge.dispose();
    vi.useRealTimers();
  });

  it("clears pending work and notifies the UI when the worker stops", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const stopped = vi.fn();
    bridge.onStopped(stopped);
    const request = bridge.load_state();
    const rejection = expect(request).rejects.toMatchObject({ code: "locked" });
    port.reply({ event: "stopped", reason: "locked" });
    await rejection;
    expect(stopped).toHaveBeenCalledWith("locked");
    expect(port.close).toHaveBeenCalledOnce();
  });

  it("settles startup errors that have no request id", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const request = bridge.load_state();
    const rejection = expect(request).rejects.toMatchObject({ code: "already-open" });
    port.reply({ id: -1, ok: false, error: { code: "already-open", message: "Unavailable" } });
    await rejection;
  });

  it("treats a cancelled attachment picker as an empty selection", async () => {
    const click = vi.spyOn(HTMLInputElement.prototype, "click").mockImplementation(function (this: HTMLInputElement) {
      this.dispatchEvent(new Event("cancel"));
    });
    const bridge = new BrowserBridge(new TestPort() as unknown as MessagePort);
    await expect(bridge.pick_attachments()).resolves.toEqual([]);
    click.mockRestore();
  });

  it("uses the browser attachment command and never publishes without confirmation", async () => {
    const port = new TestPort();
    const click = vi.spyOn(HTMLInputElement.prototype, "click").mockImplementation(function (this: HTMLInputElement) {
      Object.defineProperty(this, "files", { configurable: true, value: [{ name: "photo.jpg", type: "image/jpeg", size: 1, arrayBuffer: async () => new ArrayBuffer(1) }] });
      this.dispatchEvent(new Event("change"));
    });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const prepared = bridge.pick_attachments();
    await vi.waitFor(() => expect(port.sent[0]).toMatchObject({ command: "prepare_attachment", args: { displayName: "photo.jpg", mediaType: "image/jpeg" } }));
    port.reply({ id: 1, ok: true, value: { id: "attachment", name: "photo.jpg", mediaType: "image/jpeg", byteSize: 1, state: "ready" } });
    await expect(prepared).resolves.toHaveLength(1);
    vi.spyOn(window, "confirm").mockReturnValue(false);
    await expect(bridge.publish_attachment("attachment")).resolves.toBeNull();
    expect(port.sent).toHaveLength(1);
    click.mockRestore();
  });

  it("rejects an oversized attachment before reading or sending it", async () => {
    const port = new TestPort();
    const click = vi.spyOn(HTMLInputElement.prototype, "click").mockImplementation(function (this: HTMLInputElement) {
      Object.defineProperty(this, "files", { configurable: true, value: [{ name: "large.bin", type: "application/octet-stream", size: 32 * 1024 * 1024 + 1, arrayBuffer: vi.fn() }] });
      this.dispatchEvent(new Event("change"));
    });
    await expect(new BrowserBridge(port as unknown as MessagePort).pick_attachments()).rejects.toMatchObject({ code: "attachment-too-large" });
    expect(port.sent).toEqual([]);
    click.mockRestore();
  });

  it("revokes downloaded attachment URLs when the shared session locks", async () => {
    vi.useFakeTimers();
    const port = new TestPort();
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    const create = vi.fn(() => "blob:attachment");
    const revoke = vi.fn();
    Object.assign(URL, { createObjectURL: create, revokeObjectURL: revoke });
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => undefined);
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const saved = bridge.save_attachment("attachment");
    port.reply({ id: 1, ok: true, value: { bytes: new ArrayBuffer(1), displayName: "file.txt", mediaType: "text/plain" } });
    await expect(saved).resolves.toBe(true);
    port.reply({ event: "stopped", reason: "locked" });
    expect(revoke).toHaveBeenCalledWith("blob:attachment");
    await vi.runAllTimersAsync();
    Object.assign(URL, { createObjectURL: originalCreate, revokeObjectURL: originalRevoke });
    click.mockRestore();
    vi.useRealTimers();
  });

  it("rejects diagnostics state from an older worker with a recording preference", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const state = bridge.get_diagnostics_state();
    port.reply({ id: 1, ok: true, value: { enabled: false } });
    await expect(state).rejects.toMatchObject({ code: "unavailable" });
  });

  it("sends each diagnostics RPC with its exact argument shape", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const stateValue = { retainedBytes: 0, limitBytes: 4194304, droppedEvents: 0, storageError: false, canSendReport: true, ingestHost: "ingest.example.test", canAutoShare: false, autoShareEnabled: false };
    const results = [
      bridge.get_diagnostics_state(),
      bridge.clear_diagnostics_log(),
      bridge.send_diagnostics_report({ category: "rcs_link" }),
      bridge.set_diagnostics_auto_share({ enabled: false }),
    ];

    expect(port.sent).toEqual([
      { id: 1, command: "get_diagnostics_state", args: {} },
      { id: 2, command: "clear_diagnostics_log", args: {} },
      { id: 3, command: "send_diagnostics_report", args: { category: "rcs_link" } },
      { id: 4, command: "set_diagnostics_auto_share", args: { enabled: false } },
    ]);
    const reportValue = { reportId: "PEPPY-23456789", receivedEvents: 2 };
    [stateValue, stateValue, reportValue, stateValue].forEach((value, index) => port.reply({ id: index + 1, ok: true, value }));
    await expect(Promise.all(results)).resolves.toEqual([stateValue, stateValue, reportValue, stateValue]);
  });

  it("rejects a diagnostics report upload with the bridge error code", async () => {
    const port = new TestPort();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const sent = bridge.send_diagnostics_report({ category: "sending" });
    port.reply({ id: 1, ok: false, error: { code: "diagnostics-upload", message: "Browser operation failed." } });
    await expect(sent).rejects.toMatchObject({ code: "diagnostics-upload" });
  });

  it("exports the diagnostics log as a UTC-dated text download", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-12-14T10:11:12.345Z"));
    const port = new TestPort();
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    const create = vi.fn((_blob: Blob) => "blob:diagnostics");
    const revoke = vi.fn();
    Object.assign(URL, { createObjectURL: create, revokeObjectURL: revoke });
    const downloads: string[] = [];
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) { downloads.push(this.download); });
    // Capture only the zero-delay revoke; the request timeout is never needed because the reply arrives first.
    const deferredRevokes: Array<() => void> = [];
    const timeout = vi.spyOn(window, "setTimeout").mockImplementation(((handler: () => void, delay?: number) => {
      if (delay === 0) deferredRevokes.push(handler);
      return 0;
    }) as unknown as typeof window.setTimeout);
    const bridge = new BrowserBridge(port as unknown as MessagePort);

    const exported = bridge.export_diagnostics_log();
    port.reply({ id: 1, ok: true, value: { content: "schema=1 platform=web\n" } });

    await expect(exported).resolves.toEqual({ outcome: "saved" });
    expect(port.sent).toEqual([{ id: 1, command: "export_diagnostics_log", args: {} }]);
    const blob = create.mock.calls[0][0];
    expect(blob.type).toBe("text/plain;charset=utf-8");
    const text = await new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result));
      reader.onerror = () => reject(reader.error);
      reader.readAsText(blob);
    });
    expect(text).toBe("schema=1 platform=web\n");
    expect(downloads).toEqual(["peppy-diagnostics-20261214T101112Z.log.txt"]);
    deferredRevokes.forEach(revokeLater => revokeLater());
    expect(revoke).toHaveBeenCalledWith("blob:diagnostics");
    timeout.mockRestore();
    click.mockRestore();
    Object.assign(URL, { createObjectURL: originalCreate, revokeObjectURL: originalRevoke });
    vi.useRealTimers();
  });

  it("does not create an inline URL for active document media", async () => {
    const port = new TestPort();
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    const create = vi.fn(() => "blob:image");
    const revoke = vi.fn();
    Object.assign(URL, { createObjectURL: create, revokeObjectURL: revoke });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const image = bridge.open_media("image");
    port.reply({ id: 1, ok: true, value: { state: "ready", bytes: new ArrayBuffer(1), mediaType: "image/png", byteSize: 1 } });
    await expect(image).resolves.toMatchObject({ url: "blob:image" });
    const opened = bridge.open_media("attachment");

    port.reply({ id: 2, ok: true, value: { state: "ready", bytes: new ArrayBuffer(1), mediaType: "image/svg+xml", byteSize: 1 } });
    await Promise.resolve();
    expect(port.sent.at(-1)).toMatchObject({ id: 3, command: "close_media", args: { id: "attachment" } });
    port.reply({ id: 3, ok: true, value: undefined });

    await expect(opened).rejects.toMatchObject({ code: "unsupported" });
    expect(create).toHaveBeenCalledTimes(1);
    expect(revoke).not.toHaveBeenCalled();
    Object.assign(URL, { createObjectURL: originalCreate, revokeObjectURL: originalRevoke });
  });

  it("uses a cleaned desktop-equivalent name for browser downloads", async () => {
    vi.useFakeTimers();
    const port = new TestPort();
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    Object.assign(URL, { createObjectURL: vi.fn(() => "blob:attachment"), revokeObjectURL: vi.fn() });
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
      expect(this.download).toBe("..invoicefdp.exe");
    });
    const saved = new BrowserBridge(port as unknown as MessagePort).save_attachment("attachment");
    port.reply({ id: 1, ok: true, value: { bytes: new ArrayBuffer(1), displayName: "../invoice\u202efdp.exe", mediaType: "application/pdf" } });
    await expect(saved).resolves.toBe(true);
    await vi.runAllTimersAsync();
    Object.assign(URL, { createObjectURL: originalCreate, revokeObjectURL: originalRevoke });
    click.mockRestore();
    vi.useRealTimers();
  });

  it("releases only the exact media URL so stale cleanup cannot revoke a newer open", async () => {
    const port = new TestPort();
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    const create = vi.fn().mockReturnValueOnce("blob:old").mockReturnValueOnce("blob:new");
    const revoke = vi.fn();
    Object.assign(URL, { createObjectURL: create, revokeObjectURL: revoke });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const oldOpen = bridge.open_media("attachment");
    port.reply({ id: 1, ok: true, value: { state: "ready", bytes: new ArrayBuffer(1), mediaType: "video/mp4", byteSize: 1 } });
    await expect(oldOpen).resolves.toMatchObject({ url: "blob:old" });
    const newOpen = bridge.open_media("attachment");
    port.reply({ id: 2, ok: true, value: { state: "ready", bytes: new ArrayBuffer(1), mediaType: "video/mp4", byteSize: 1 } });
    await expect(newOpen).resolves.toMatchObject({ url: "blob:new" });
    const close = bridge.close_media("attachment", "blob:old");
    expect(revoke).toHaveBeenCalledWith("blob:old");
    expect(revoke).not.toHaveBeenCalledWith("blob:new");
    expect(port.sent.at(-1)).toMatchObject({ command: "close_media", args: { id: "attachment", url: "blob:old" } });
    port.reply({ id: 3, ok: true, value: undefined });
    await expect(close).resolves.toBeUndefined();
    await expect(bridge.close_media("attachment", "blob:old")).resolves.toBeUndefined();
    const lastClose = bridge.close_media("attachment", "blob:new");
    expect(port.sent.at(-1)).toMatchObject({ command: "close_media", args: { id: "attachment", url: "blob:new" } });
    port.reply({ id: 4, ok: true, value: undefined });
    await expect(lastClose).resolves.toBeUndefined();
    Object.assign(URL, { createObjectURL: originalCreate, revokeObjectURL: originalRevoke });
  });

  it("approves a phone without a shared-secret dialog or passphrase payload", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const approval = bridge.enrollment_approve();
      expect(document.getElementById("browser-enrollment-approve")).toBeNull();
      expect(port.sent).toEqual([{ id: 1, command: "enrollment_approve", args: {} }]);
      port.reply({ id: 1, ok: true, value: { mode: "community", stage: "phone_connected" } });
      await expect(approval).resolves.toMatchObject({ stage: "phone_connected" });
      expect(document.getElementById("browser-enrollment-approve")).toBeNull();
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("submits the browser unlock dialog without remembering and without a remember checkbox", async () => {
    const port = new TestPort();
    const showModal = vi.fn();
    const restoreShowModal = stubShowModal(showModal);
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const unlock = bridge.unlock_sync();
      const input = document.getElementById("browser-unlock-passphrase") as HTMLInputElement;
      input.value = "synthetic-passphrase";

      expect(showModal).toHaveBeenCalledOnce();
      expect(document.getElementById("browser-unlock-remember")).toBeNull();
      expect(document.getElementById("browser-unlock-remember-group")).toBeNull();
      expect(document.querySelector("#browser-unlock input[type=checkbox]")).toBeNull();
      document.getElementById("browser-unlock-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(1));
      expect(port.sent).toEqual([{ id: 1, command: "unlock", args: { passphrase: "synthetic-passphrase", remember: false } }]);
      port.reply({ id: 1, ok: true, value: undefined });
      await expect(unlock).resolves.toBeUndefined();
      expect(input.value).toBe("");
      expect(input.isConnected).toBe(false);
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("cancels the browser unlock dialog without sending an RPC", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const unlock = bridge.unlock_sync();
      const input = document.getElementById("browser-unlock-passphrase") as HTMLInputElement;
      input.value = "synthetic-passphrase";
      (document.getElementById("browser-unlock-cancel") as HTMLButtonElement).click();

      await expect(unlock).resolves.toBeUndefined();
      expect(port.sent).toEqual([]);
      expect(input.value).toBe("");
      expect(input.isConnected).toBe(false);
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("propagates a rejected browser unlock RPC", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const unlock = bridge.unlock_sync();
      const input = document.getElementById("browser-unlock-passphrase") as HTMLInputElement;
      input.value = "synthetic-passphrase";
      document.getElementById("browser-unlock-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
      await vi.waitFor(() => expect(port.sent).toHaveLength(1));
      port.reply({ id: 1, ok: false, error: { code: "invalid-passphrase", message: "Rejected" } });

      await expect(unlock).rejects.toMatchObject({ code: "invalid-passphrase", message: "Rejected" });
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("cancels the browser unlock dialog on Escape without sending an RPC", async () => {
    const port = new TestPort();
    const restoreShowModal = stubShowModal();
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const unlock = bridge.unlock_sync();
      const dialog = document.getElementById("browser-unlock") as HTMLDialogElement;
      const input = document.getElementById("browser-unlock-passphrase") as HTMLInputElement;
      input.value = "synthetic-passphrase";
      dialog.dispatchEvent(new Event("cancel", { cancelable: true }));

      await expect(unlock).resolves.toBeUndefined();
      expect(port.sent).toEqual([]);
      expect(input.value).toBe("");
      expect(input.isConnected).toBe(false);
    } finally {
      bridge.dispose();
      restoreShowModal();
    }
  });

  it("posts one granted browser banner and acknowledges only after the post succeeds", () => {
    const port = new TestPort();
    const original = globalThis.Notification;
    const posted = vi.fn();
    class TestNotification {
      public static permission: NotificationPermission = "granted";
      public onclose: (() => void) | null = null;
      public constructor(title: string, options: NotificationOptions) { posted(title, options); }
      public close(): void { this.onclose?.(); }
    }
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: TestNotification });
    new BrowserBridge(port as unknown as MessagePort);
    port.reply({ event: "banner", candidate: { id: "candidate-1", title: "Private", body: "Body" } });
    expect(posted).toHaveBeenCalledWith("Private", { body: "Body", tag: "peppy-candidate-1" });
    expect(port.sent).toEqual([{ id: 1, command: "display_ack", args: { ids: ["candidate-1"] } }]);
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
  });

  it("does not acknowledge denied or failed banner posts and closes live banners on stop", () => {
    const port = new TestPort();
    const original = globalThis.Notification;
    const close = vi.fn();
    class TestNotification {
      public static permission: NotificationPermission = "granted";
      public onclose: (() => void) | null = null;
      public constructor() {}
      public close(): void { close(); this.onclose?.(); }
    }
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: TestNotification });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    port.reply({ event: "banner", candidate: { id: "candidate-1", title: "Private", body: "Body" } });
    port.reply({ event: "stopped", reason: "locked" });
    expect(close).toHaveBeenCalledOnce();
    TestNotification.permission = "denied";
    const denied = new TestPort();
    new BrowserBridge(denied as unknown as MessagePort);
    denied.reply({ event: "banner", candidate: { id: "candidate-2", title: "Private", body: "Body" } });
    expect(denied.sent).toEqual([]);
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
    bridge.dispose();
  });

  it("reports an explicit display failure when constructing a granted banner throws", () => {
    const port = new TestPort();
    const original = globalThis.Notification;
    class FailingNotification {
      public static permission: NotificationPermission = "granted";
      public constructor() { throw new Error("blocked"); }
    }
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: FailingNotification });
    try {
      new BrowserBridge(port as unknown as MessagePort);
      port.reply({ event: "banner", candidate: { id: "candidate-1", title: "Private", body: "Body" } });
      expect(port.sent).toEqual([{ id: 1, command: "display_failed", args: { ids: ["candidate-1"] } }]);
    } finally {
      Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
    }
  });

  it("sends a content-free browser test notification only when granted", async () => {
    const original = globalThis.Notification;
    const posted = vi.fn();
    class TestNotification {
      public static permission: NotificationPermission = "granted";
      public static failToConstruct = false;
      public static async requestPermission(): Promise<NotificationPermission> { return TestNotification.permission; }
      public constructor(title: string, options: NotificationOptions) {
        if (TestNotification.failToConstruct) throw new Error("blocked");
        posted(title, options);
      }
    }
    Object.defineProperty(globalThis, "Notification", { configurable: true, value: TestNotification });
    try {
      const bridge = new BrowserBridge(new TestPort() as unknown as MessagePort);
      await expect(bridge.request_notification_permission()).resolves.toEqual({ status: "granted", testSent: true, canOpenSettings: false });
      expect(posted).toHaveBeenCalledWith("New notification", { body: "" });

      TestNotification.permission = "denied";
      await expect(bridge.request_notification_permission()).resolves.toEqual({ status: "denied", testSent: false, canOpenSettings: false });
      expect(posted).toHaveBeenCalledTimes(1);

      TestNotification.permission = "granted";
      TestNotification.failToConstruct = true;
      await expect(bridge.request_notification_permission()).resolves.toEqual({ status: "granted", testSent: false, canOpenSettings: false });
      expect(posted).toHaveBeenCalledTimes(1);
      bridge.dispose();
    } finally {
      Object.defineProperty(globalThis, "Notification", { configurable: true, value: original });
    }
  });
});

describe("BrowserBridge one-time code copy", () => {
  const replaceClipboard = (value: unknown) => {
    const original = navigator.clipboard;
    Object.defineProperty(navigator, "clipboard", { configurable: true, value });
    return () => Object.defineProperty(navigator, "clipboard", { configurable: true, value: original });
  };

  it("writes the code to the clipboard before marking the message read", async () => {
    const port = new TestPort();
    let finishWrite: () => void = () => undefined;
    const writeText = vi.fn(() => new Promise<void>(resolve => { finishWrite = resolve; }));
    const restoreClipboard = replaceClipboard({ writeText });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const copy = bridge.copy_one_time_code({ kind: "message", messageId: "message-1" }, "482913");

      expect(writeText).toHaveBeenCalledWith("482913");
      expect(port.sent).toHaveLength(0);
      finishWrite();
      await vi.waitFor(() => expect(port.sent).toHaveLength(1));
      expect(port.sent[0]).toMatchObject({ command: "mark_seen", args: { visibleMessageIds: ["message-1"] } });
      port.reply({ id: 1, ok: true, value: undefined });
      await copy;
    } finally {
      restoreClipboard();
      bridge.dispose();
    }
  });

  it("marks the notification read through the existing command after copying", async () => {
    const port = new TestPort();
    const restoreClipboard = replaceClipboard({ writeText: vi.fn().mockResolvedValue(undefined) });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    const target = { sourceDeviceId: "phone-a", notificationKey: "chat-1", lifetime: "one" };
    try {
      const copy = bridge.copy_one_time_code({ kind: "notification", target }, "839201");
      await vi.waitFor(() => expect(port.sent).toHaveLength(1));
      expect(port.sent[0]).toMatchObject({ command: "mark_notifications_seen", args: { targets: [target] } });
      port.reply({ id: 1, ok: true, value: undefined });
      await copy;
    } finally {
      restoreClipboard();
      bridge.dispose();
    }
  });

  it("resolves when the code was copied even if marking it read fails", async () => {
    const port = new TestPort();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const restoreClipboard = replaceClipboard({ writeText });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      const copy = bridge.copy_one_time_code({ kind: "message", messageId: "message-1" }, "482913");
      await vi.waitFor(() => expect(port.sent).toHaveLength(1));
      port.reply({ id: 1, ok: false, error: { code: "unavailable", message: "The browser worker failed." } });

      await expect(copy).resolves.toBeUndefined();
      expect(writeText).toHaveBeenCalledWith("482913");
    } finally {
      restoreClipboard();
      bridge.dispose();
    }
  });

  it("rejects without marking read when the clipboard write fails", async () => {
    const port = new TestPort();
    const restoreClipboard = replaceClipboard({ writeText: vi.fn().mockRejectedValue(new Error("denied 482913")) });
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      await expect(bridge.copy_one_time_code({ kind: "message", messageId: "message-1" }, "482913")).rejects.toMatchObject({ code: "clipboard-unavailable" });
      expect(port.sent).toHaveLength(0);
    } finally {
      restoreClipboard();
      bridge.dispose();
    }
  });

  it("rejects without marking read when the clipboard is unavailable", async () => {
    const port = new TestPort();
    const restoreClipboard = replaceClipboard(undefined);
    const bridge = new BrowserBridge(port as unknown as MessagePort);
    try {
      await expect(bridge.copy_one_time_code({ kind: "notification", target: { sourceDeviceId: "phone-a", notificationKey: "chat-1", lifetime: "one" } }, "839201")).rejects.toMatchObject({ code: "clipboard-unavailable" });
      expect(port.sent).toHaveLength(0);
    } finally {
      restoreClipboard();
      bridge.dispose();
    }
  });
});
