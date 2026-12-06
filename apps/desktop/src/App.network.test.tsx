import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { bridge, fixtureBridge, type DesktopSnapshot } from "./bridge/bridge";
import { fixtureWhatsAppConversations } from "./bridge/fixtureBridge";
import type { MessageView } from "@peppy/generated/message";
import type { ConversationView } from "@peppy/generated/conversation";

vi.mock("./updates/updates", async importOriginal => ({
  ...await importOriginal<typeof import("./updates/updates")>(),
  isTauriUpdateHost: () => true,
  useUpdateDistribution: () => "direct",
}));

let snapshot: DesktopSnapshot;

async function openNetworkConversation(conversationId: string, hostKind: "native" | "browser" = "native", options: { hasOlderMessages?: boolean; transform?: (conversation: ConversationView) => ConversationView } = {}) {
  // The WhatsApp fixtures are exported but not yet merged into load_state, so the test adds them.
  let conversation = { ...(fixtureWhatsAppConversations.find((candidate) => candidate.id === conversationId) ?? snapshot.conversations.find((candidate) => candidate.id === conversationId)!) };
  if (options.transform) conversation = options.transform(conversation);
  if (options.hasOlderMessages !== undefined) conversation.hasOlderMessages = options.hasOlderMessages;
  snapshot.conversations = [structuredClone(conversation)];
  snapshot.activeConversationId = conversationId;
  vi.mocked(bridge.load_message_window).mockImplementation(async (input) => ({
    conversationId: input.conversationId,
    messages: snapshot.conversations.find((candidate) => candidate.id === input.conversationId)?.messages ?? [],
    hasOlder: options.hasOlderMessages ?? false,
    hasNewer: false,
  }));
  render(<App hostKind={hostKind} />);
  await waitFor(() => expect(document.querySelector(`article[data-message-id]`)).not.toBeNull());
}

beforeEach(async () => {
  vi.restoreAllMocks();
  snapshot = structuredClone(await fixtureBridge.load_state());
  snapshot.encryption.profileFingerprint = "profile-a";
  vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId) => ({ ...structuredClone(snapshot), activeConversationId: conversationId ?? snapshot.activeConversationId }));
  vi.spyOn(bridge, "search_local").mockImplementation(fixtureBridge.search_local);
  vi.spyOn(bridge, "load_message_window").mockImplementation(fixtureBridge.load_message_window);
  vi.spyOn(bridge, "subscribe").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  Object.defineProperty(Element.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
});

afterEach(() => {
  cleanup();
  window.localStorage.removeItem("peppy.setup.mode");
});

describe("network placeholders in the fixture", () => {
  it("renders the disappearing and view-once placeholders with their copy and no content", async () => {
    await openNetworkConversation("conv-wa-weekend");
    const disappearing = document.querySelector<HTMLElement>('article[data-message-id="message-wa-group-2"]')!;
    expect(disappearing).toHaveAttribute("data-network-placeholder", "disappearing");
    expect(disappearing).toHaveTextContent("Disappearing message");
    expect(disappearing).toHaveTextContent("Open WhatsApp on your phone to see it.");
    expect(disappearing).not.toHaveTextContent("Who has the folding chairs");
    const viewOnce = document.querySelector<HTMLElement>('article[data-message-id="message-wa-group-3"]')!;
    expect(viewOnce).toHaveAttribute("data-network-placeholder", "view_once");
    expect(viewOnce).toHaveTextContent("View-once photo");
  });
});

describe("network senders offer no contacts action", () => {
  it("renders the group sender as plain attribution, with no Contacts button", async () => {
    await openNetworkConversation("conv-wa-weekend");
    const label = document.querySelector<HTMLElement>('[data-sender-label="wa-ben"]')!;
    expect(label).toHaveTextContent("Ben Okafor");
    expect(label.closest("button")).toBeNull();
    expect(label).not.toHaveAttribute("aria-label");
    expect(screen.queryByRole("button", { name: /Add Ben Okafor to contacts|Open Ben Okafor in Contacts/ })).toBeNull();
  });

  it("does not make the sender avatar clickable", async () => {
    await openNetworkConversation("conv-wa-weekend");
    const avatars = Array.from(document.querySelectorAll<HTMLElement>('[data-sender-avatar="wa-ben"]'));
    expect(avatars.length).toBeGreaterThan(0);
    for (const avatar of avatars) expect(avatar).not.toHaveAttribute("data-clickable");
  });

  it("offers no header contacts action or name chooser for a network conversation", async () => {
    await openNetworkConversation("conv-wa-ana");
    expect(document.getElementById("add-conversation-contact")).toBeNull();
    expect(document.getElementById("conversation-contact-chooser")).toBeNull();
  });
});

describe("carrier group senders keep their contacts action", () => {
  it("still offers Add to contacts on an unknown carrier group sender", async () => {
    await openNetworkConversation("conv-aurora", "native", {
      transform: (conversation) => ({
        ...conversation,
        participants: ["+18015551234", "+15555550199"],
        messages: conversation.messages.map((message) => message.sender === "other" ? { ...message, senderAddress: "+18015551234" } : message),
      }),
    });
    const button = document.querySelector<HTMLElement>('button.message-sender-label[data-sender-label="+18015551234"]');
    expect(button).not.toBeNull();
    expect(button).toHaveAttribute("aria-label", "Add (801) 555-1234 to contacts");
  });
});

describe("network group senders in the fixture", () => {
  it("labels each group sender with the connector's name, not the raw reference", async () => {
    await openNetworkConversation("conv-wa-weekend");
    const senders = Array.from(document.querySelectorAll<HTMLElement>('[data-sender-label="wa-ben"], [data-sender-label="wa-mina"]'));
    expect(senders.length).toBeGreaterThan(0);
    expect(senders.map((element) => element.textContent)).not.toContain("wa-ben");
    expect(senders.map((element) => element.textContent)).toContain("Ben Okafor");
    expect(senders.map((element) => element.textContent)).toContain("Mina Torres");
  });

  it("quotes a reply with the original sender's name", async () => {
    await openNetworkConversation("conv-wa-weekend");
    const reply = document.querySelector<HTMLElement>('.message-reply-context[data-reply-source="message-wa-group-4"] .message-reply-who')!;
    expect(reply).toHaveTextContent("Replying to Ben Okafor");
    expect(reply.textContent).not.toContain("Unknown sender");
  });
});

describe("signed-out network conversation in the fixture", () => {
  it.each(["connecting", "paused"] as const)("does not offer sign-in while %s", async (state) => {
    await openNetworkConversation("conv-wa-ana", "native", {
      transform: conversation => ({ ...conversation, source: { ...conversation.source!, accountState: state } }),
    });
    const notice = document.getElementById("composer-status-network-account")!;
    fireEvent.click(notice.querySelector<HTMLElement>("[data-inline-status-trigger]")!);
    expect(document.getElementById("network-sign-in-again")).toBeNull();
    expect(document.getElementById("composer-status-popover")).toHaveTextContent(state === "paused" ? "Paused while this account is read-only." : "Replies send once it's connected.");
  });
  it("shows the signed-out notice with Sign in again, and blocks send", async () => {
    await openNetworkConversation("conv-wa-bakery");
    expect(document.getElementById("network-route")).toHaveAttribute("data-account-state", "bad_credentials");
    const notice = document.getElementById("composer-status-network-account")!;
    expect(notice).toHaveTextContent("WhatsApp needs sign-in");
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.click(notice.querySelector<HTMLElement>("[data-inline-status-trigger]")!);
    expect(document.getElementById("composer-status-popover")).toHaveTextContent("Sign in again in Settings, Connected apps, to reply here.");
  });

  it("opens that account's sign-in in Connected apps from the notice (UX §9)", async () => {
    // Connected apps is offered only to a self-hosted native app (ux.md §7.1).
    window.localStorage.setItem("peppy.setup.mode", "self-hosted");
    await openNetworkConversation("conv-wa-bakery");
    fireEvent.click(document.querySelector<HTMLElement>("#composer-status-network-account [data-inline-status-trigger]")!);
    fireEvent.click(within(document.getElementById("composer-status-popover")!).getByRole("button", { name: "Sign in again" }));

    await waitFor(() => expect(document.getElementById("connector-signin")).not.toBeNull());
    expect(document.getElementById("settings-connected-apps")).not.toBeNull();
    expect(document.getElementById("connector-signin-title")).toHaveTextContent("Sign in to Rivera Bakery again");
  });

  it("does not replay a pending sign-in after Settings unmounts and the session changes", async () => {
    window.localStorage.setItem("peppy.setup.mode", "self-hosted");
    let refresh = () => {};
    vi.mocked(bridge.subscribe).mockImplementation(callback => { refresh = callback as () => void; return () => {}; });
    let release!: (value: Awaited<ReturnType<NonNullable<typeof bridge.connector_accounts>>>) => void;
    const originalAccounts = await fixtureBridge.connector_accounts!();
    vi.spyOn(bridge, "connector_accounts")
      .mockImplementationOnce(() => new Promise(resolve => { release = resolve; }))
      .mockResolvedValue(originalAccounts);
    snapshot.sessionScopeId = "old";
    await openNetworkConversation("conv-wa-bakery");
    fireEvent.click(document.querySelector<HTMLElement>("#composer-status-network-account [data-inline-status-trigger]")!);
    fireEvent.click(within(document.getElementById("composer-status-popover")!).getByRole("button", { name: "Sign in again" }));
    await waitFor(() => expect(release).toBeDefined());
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-rail-item="conversations"]')!);
    snapshot.sessionScopeId = "new";
    await act(async () => { refresh(); });
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-rail-item="settings"]')!);
    await waitFor(() => expect(document.getElementById("settings-connected-apps")).toHaveAttribute("data-connector-state", "ready"));
    await act(async () => { release(originalAccounts); });
    expect(document.getElementById("connector-signin")).toBeNull();
  });

  it("opens Connected apps without a sign-in when the person cannot manage accounts", async () => {
    window.localStorage.setItem("peppy.setup.mode", "self-hosted");
    const roster = await fixtureBridge.list_devices();
    vi.spyOn(bridge, "list_devices").mockResolvedValue({ ...roster, devices: roster.devices.map(device => device.id === roster.currentDeviceId ? { ...device, role: "device" } : device) });
    await openNetworkConversation("conv-wa-bakery");
    fireEvent.click(document.querySelector<HTMLElement>("#composer-status-network-account [data-inline-status-trigger]")!);
    fireEvent.click(within(document.getElementById("composer-status-popover")!).getByRole("button", { name: "Sign in again" }));

    await waitFor(() => expect(document.getElementById("settings-connected-apps")).toHaveAttribute("data-connector-state", "not-owner"));
    expect(document.getElementById("connector-signin")).toBeNull();
  });
});

describe("connected network conversation in the fixture", () => {
  it("shows no notice and keeps send available", async () => {
    await openNetworkConversation("conv-wa-ana");
    expect(document.getElementById("composer-status-network-account")).toBeNull();
    expect(document.getElementById("network-route")).toHaveAttribute("data-account-state", "connected");
    expect(document.querySelector('#network-route [data-route-status-dot]')).toHaveAttribute("data-account-state", "connected");
  });
});

describe("network provenance notice", () => {
  const notice = () => document.querySelectorAll("#network-timeline-notice");

  it("shows once at the start of a network conversation with full history", async () => {
    await openNetworkConversation("conv-wa-ana");
    expect(notice()).toHaveLength(1);
    expect(notice()[0]).toHaveTextContent("Messages from WhatsApp, synced by your Peppy connector");
    const list = document.getElementById("message-list-content")!;
    expect(list.firstElementChild).toBe(notice()[0]);
  });

  it("is absent while older pages remain", async () => {
    await openNetworkConversation("conv-wa-ana", "native", { hasOlderMessages: true });
    expect(notice()).toHaveLength(0);
  });

  it("is absent in carrier conversations", async () => {
    await openNetworkConversation("conv-aurora");
    expect(notice()).toHaveLength(0);
  });

  it("is not repeated after an older page loads", async () => {
    await openNetworkConversation("conv-wa-ana", "native", { hasOlderMessages: true });
    expect(notice()).toHaveLength(0);
    const older: MessageView = { id: "message-wa-ana-0", revision: "1", sender: "other", body: "Older message", timestamp: "1", attachments: [], network: "whatsapp" };
    vi.spyOn(bridge, "load_history").mockResolvedValue({ conversationId: "conv-wa-ana", messages: [older], hasMore: false });
    vi.mocked(bridge.load_message_window).mockImplementation(async (input) => ({ conversationId: input.conversationId, messages: [older], hasOlder: false, hasNewer: false }));
    fireEvent.click(document.getElementById("history-load-button")!);
    await waitFor(() => expect(document.querySelector('article[data-message-id="message-wa-ana-0"]')).not.toBeNull());
    expect(notice()).toHaveLength(1);
    expect(document.getElementById("message-list-content")!.firstElementChild).toBe(notice()[0]);
  });
});
