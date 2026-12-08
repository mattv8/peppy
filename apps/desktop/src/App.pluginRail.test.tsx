import "@testing-library/jest-dom/vitest";
import { resetAppStorage } from "./test-support/appSetup";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PluginSummary } from "@peppy/generated/plugins";
import { App } from "./App";
import { bridge, fixtureBridge, type DesktopSnapshot } from "./bridge/bridge";
import { fixtureWhatsAppConversations } from "./bridge/fixtureBridge";
import { rowMenuItem } from "./test-support/rowMenu";

const VIEW = "plugin:com.example.notes:inbox";

const notes = (state: PluginSummary["state"]): PluginSummary => ({
  id: "com.example.notes",
  name: "Notes",
  version: "1.0.0",
  state,
  permissions: [],
  origins: [],
  contributes: { views: [{ id: "inbox", title: "Inbox" }], settings: { title: "Notes settings" } },
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "d".repeat(64),
  source: { kind: "file" },
});

let snapshot: DesktopSnapshot;

beforeEach(async () => {
  vi.restoreAllMocks();
  resetAppStorage();
  snapshot = { ...structuredClone(await fixtureBridge.load_state()), sessionScopeId: "scope-1" };
  vi.spyOn(bridge, "load_state").mockImplementation(async () => structuredClone(snapshot));
  vi.spyOn(bridge, "subscribe").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  vi.spyOn(bridge, "plugin_render").mockResolvedValue({ status: "ok", tree: { version: 1, root: { type: "text", text: "Inbox body" } } });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const openSettings = () => fireEvent.click(document.querySelector<HTMLButtonElement>('[data-rail-item="settings"]')!);

describe("plugin store shared by App and Settings", () => {
  it("a plugin enabled in Settings appears in the rail without a refresh", async () => {
    let current = notes("disabled");
    const plugins_list = vi.spyOn(bridge, "plugins_list").mockImplementation(async () => [current]);
    vi.spyOn(bridge, "plugin_set_enabled").mockImplementation(async (_id, enabled) => {
      current = notes(enabled ? "enabled" : "disabled");
      return current;
    });
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    await waitFor(() => expect(plugins_list).toHaveBeenCalled());
    expect(document.querySelector(`[data-rail-item="${VIEW}"]`)).toBeNull();
    const listCalls = plugins_list.mock.calls.length;

    openSettings();
    fireEvent.click(document.getElementById("plugin-enabled-com_example_notes")!);

    await waitFor(() => expect(document.querySelector(`[data-rail-item="${VIEW}"]`)).not.toBeNull());
    expect(plugins_list.mock.calls.length).toBe(listCalls);
  });

  it("the frame's Settings action opens the plugin's section and focuses its frame", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([notes("enabled")]);
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    fireEvent.click(await waitFor(() => {
      const rail = document.querySelector<HTMLButtonElement>(`[data-rail-item="${VIEW}"]`);
      expect(rail).not.toBeNull();
      return rail!;
    }));
    fireEvent.click(await screen.findByRole("button", { name: "Notes options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Plugin settings" }));

    const section = await waitFor(() => {
      const found = document.getElementById("settings-plugin-com_example_notes");
      expect(found).not.toBeNull();
      return found!;
    });
    await waitFor(() => expect(section.querySelector("[data-plugin-frame-title]")).toHaveFocus());
  });

  it("moves views beyond six under a More button that opens a menu and returns focus on Escape", async () => {
    const view = (id: string) => ({ id, title: id.toUpperCase() });
    const many = (pluginId: string, views: string[]): PluginSummary => ({ ...notes("enabled"), id: pluginId, name: pluginId, contributes: { views: views.map(view) } });
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([
      many("org.a.one", ["a1", "a2", "a3"]),
      many("org.b.two", ["b1", "b2", "b3"]),
      many("org.c.three", ["c1"]),
    ]);
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    const more = await waitFor(() => {
      const found = document.querySelector<HTMLButtonElement>('[data-rail-item="plugin-overflow"]');
      expect(found).not.toBeNull();
      return found!;
    });
    expect(more).toHaveAttribute("aria-label", "More plugin views");
    expect(document.querySelectorAll('#desktop-rail [data-rail-item^="plugin:org"]')).toHaveLength(6);
    expect(document.querySelector('[data-rail-item="plugin:org.c.three:c1"]')).toBeNull();

    fireEvent.click(more);
    const menu = screen.getByRole("menu", { name: "More plugin views" });
    expect(screen.getByRole("menuitem", { name: "C1 (org.c.three)" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "Escape" });
    expect(screen.queryByRole("menu", { name: "More plugin views" })).toBeNull();
    expect(more).toHaveFocus();

    fireEvent.click(more);
    fireEvent.click(screen.getByRole("menuitem", { name: "C1 (org.c.three)" }));
    await waitFor(() => expect(document.getElementById("plugin-view")).toHaveAttribute("data-plugin-view", "c1"));
  });

  it("inserts a plugin's text at the caret and restores the caret after it", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { composerActions: [{ id: "tpl", title: "Template" }] } }]);
    vi.spyOn(bridge, "plugin_render").mockResolvedValue({ status: "ok", tree: { version: 1, root: { type: "button", id: "insert", label: "Insert" } } });
    vi.spyOn(bridge, "plugin_action").mockResolvedValue({ status: "ok", result: { kind: "insert", text: "Hi " } });
    render(<App />);
    const textarea = await screen.findByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    fireEvent.click(await waitFor(() => {
      const trigger = document.querySelector<HTMLButtonElement>('[data-composer-action="com.example.notes/tpl"]');
      expect(trigger).not.toBeNull();
      return trigger!;
    }));
    fireEvent.click(await screen.findByRole("button", { name: "Insert" }));
    await waitFor(() => expect(textarea.value).toContain("Hi "));
    expect(textarea.selectionStart).toBe(3);
    expect(textarea.selectionEnd).toBe(3);
    expect(document.getElementById("composer-action-announcer")).toHaveTextContent("Added text from Template.");
  });

  it("keeps the selected plugin tab across a conversation switch while the plugin still contributes it", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { conversationTabs: [{ id: "notes", title: "Notes" }] } }]);
    vi.spyOn(bridge, "load_state").mockImplementation(async id => ({ ...structuredClone(snapshot), activeConversationId: id ?? snapshot.activeConversationId }));
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    fireEvent.click(await screen.findByRole("tab", { name: "Notes (Notes)" }));
    expect(screen.getByRole("tab", { name: "Notes (Notes)" })).toHaveAttribute("aria-selected", "true");

    const other = [...document.querySelectorAll<HTMLElement>("[data-conversation-id]")].find(row => row.getAttribute("data-conversation-id") !== snapshot.activeConversationId);
    expect(other).toBeDefined();
    fireEvent.click(other!);
    // The tab strip is hidden while the new conversation loads, then comes back with the same tab selected.
    await waitFor(() => expect(document.querySelector("[data-conversation-id][aria-current]")?.getAttribute("data-conversation-id")).toBe(other!.getAttribute("data-conversation-id")));
    expect(await screen.findByRole("tab", { name: "Notes (Notes)" })).toHaveAttribute("aria-selected", "true");
    expect(document.getElementById("tabpanel-plugin-com_example_notes__notes")).not.toBeNull();
  });

  it("shows WhatsApp-only tabs on WhatsApp and returns to Messages on a carrier conversation", async () => {
    const whatsapp = structuredClone(fixtureWhatsAppConversations.find(conversation => conversation.id === "conv-wa-ana")!);
    snapshot.conversations.unshift(whatsapp);
    snapshot.activeConversationId = whatsapp.id;
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), name: "Chats from WhatsApp", contributes: { conversationTabs: [{ id: "chat-info", title: "Chat info", networks: ["whatsapp"] }] } }]);
    vi.spyOn(bridge, "load_state").mockImplementation(async id => ({ ...structuredClone(snapshot), activeConversationId: id ?? snapshot.activeConversationId }));
    render(<App />);
    fireEvent.click(await screen.findByRole("tab", { name: "Chat info (Chats from WhatsApp)" }));
    expect(screen.getByRole("tab", { name: "Chat info (Chats from WhatsApp)" })).toHaveAttribute("aria-selected", "true");

    fireEvent.click(document.querySelector<HTMLElement>('[data-conversation-id="conv-aurora"]')!);
    await waitFor(() => expect(screen.getByRole("tab", { name: "Messages" })).toHaveAttribute("aria-selected", "true"));
    expect(screen.queryByRole("tab", { name: "Chat info (Chats from WhatsApp)" })).toBeNull();

    fireEvent.click(document.querySelector<HTMLElement>('[data-conversation-id="conv-wa-ana"]')!);
    expect(await screen.findByRole("tab", { name: "Chat info (Chats from WhatsApp)" })).toBeVisible();
  });

  it("clears a phone-only tab when archiving the selected conversation", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { conversationTabs: [{ id: "phone", title: "Phone", networks: ["phone"] }] } }]);
    vi.spyOn(bridge, "load_state").mockImplementation(async id => ({ ...structuredClone(snapshot), activeConversationId: id ?? snapshot.activeConversationId }));
    vi.spyOn(bridge, "set_conversation_folder").mockImplementation(async (id, folder) => {
      snapshot.conversations = snapshot.conversations.map(conversation => conversation.id === id ? { ...conversation, folder } : conversation);
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("tab", { name: "Phone (Notes)" }));
    fireEvent.click(await rowMenuItem("conv-aurora", "Archive…"));
    const confirmation = await screen.findByRole("dialog", { name: /^Archive the conversation with/ });
    fireEvent.click(within(confirmation).getByRole("button", { name: "Archive" }));
    await waitFor(() => expect(document.getElementById("tabpanel-plugin-com_example_notes__phone")).toBeNull());
    fireEvent.click(document.querySelector<HTMLElement>('[data-conversation-id="conv-river"]')!);
    expect(await screen.findByRole("tab", { name: "Messages" })).toHaveAttribute("aria-selected", "true");
  });

  it("shows a restricted tab once the selected conversation arrives in a later snapshot", async () => {
    const whatsapp = structuredClone(fixtureWhatsAppConversations.find(conversation => conversation.id === "conv-wa-ana")!);
    snapshot.conversations = snapshot.conversations.filter(conversation => conversation.id !== whatsapp.id);
    snapshot.activeConversationId = whatsapp.id;
    let refresh = () => {};
    vi.spyOn(bridge, "subscribe").mockImplementation(callback => { refresh = callback as () => void; return () => {}; });
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { conversationTabs: [{ id: "info", title: "Info", networks: ["whatsapp"] }] } }]);
    vi.spyOn(bridge, "load_state").mockImplementation(async id => ({ ...structuredClone(snapshot), activeConversationId: id ?? snapshot.activeConversationId }));
    render(<App />);
    await waitFor(() => expect(bridge.plugins_list).toHaveBeenCalled());
    expect(screen.queryByRole("tab", { name: "Info (Notes)" })).toBeNull();
    snapshot.conversations.unshift(whatsapp);
    await act(async () => refresh());
    expect(await screen.findByRole("tab", { name: "Info (Notes)" })).toBeVisible();
  });

  it("falls back to Messages when the plugin no longer contributes the selected tab after a switch", async () => {
    let scope = "scope-1";
    let contributed = true;
    vi.spyOn(bridge, "plugins_list").mockImplementation(async () => [{ ...notes("enabled"), contributes: contributed ? { conversationTabs: [{ id: "notes", title: "Notes" }] } : {} }]);
    vi.spyOn(bridge, "load_state").mockImplementation(async id => ({ ...structuredClone(snapshot), sessionScopeId: scope, activeConversationId: id ?? snapshot.activeConversationId }));
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    fireEvent.click(await screen.findByRole("tab", { name: "Notes (Notes)" }));

    contributed = false;
    scope = "scope-2";
    const other = [...document.querySelectorAll<HTMLElement>("[data-conversation-id]")].find(row => row.getAttribute("data-conversation-id") !== snapshot.activeConversationId);
    fireEvent.click(other!);
    await waitFor(() => expect(screen.queryByRole("tab", { name: "Notes (Notes)" })).toBeNull());
    expect(screen.getByRole("tab", { name: "Messages" })).toHaveAttribute("aria-selected", "true");
  });

  it("places title-bar navigation with 16px icons and a More menu below the title bar", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ navigationPosition: "title-bar" }));
    const view = (id: string) => ({ id, title: id.toUpperCase() });
    const many = (pluginId: string, views: string[]): PluginSummary => ({ ...notes("enabled"), id: pluginId, name: pluginId, contributes: { views: views.map(view) } });
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([
      many("org.a.one", ["a1", "a2", "a3"]),
      many("org.b.two", ["b1", "b2", "b3"]),
      many("org.c.three", ["c1"]),
    ]);
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    const navigation = document.getElementById("titlebar-navigation")!;
    expect(navigation).toBeInTheDocument();
    expect(document.getElementById("desktop-rail")).toBeNull();
    const more = await waitFor(() => {
      const found = navigation.querySelector<HTMLButtonElement>('[data-rail-item="plugin-overflow"]');
      expect(found).not.toBeNull();
      return found!;
    });
    expect(navigation.querySelectorAll('[data-rail-item^="plugin:org"]')).toHaveLength(6);
    for (const item of navigation.querySelectorAll('[data-rail-item^="plugin:org"] svg')) expect(item).toHaveAttribute("width", "16");

    fireEvent.click(more);
    const menu = document.getElementById("rail-plugin-overflow-menu")!;
    expect(menu).toBeInTheDocument();
    expect(menu.style.top).toBe("6px");
    expect(menu.style.left).toBe("0px");
    fireEvent.click(screen.getByRole("menuitem", { name: "C1 (org.c.three)" }));
    await waitFor(() => expect(document.getElementById("plugin-view")).toHaveAttribute("data-plugin-view", "c1"));
  });

  it("never loads plugins or shows contributions in detached composer and head windows", async () => {
    const plugins_list = vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { views: [{ id: "inbox", title: "Inbox" }], composerActions: [{ id: "tpl", title: "Template" }], conversationTabs: [{ id: "notes", title: "Notes" }] } }]);
    for (const search of ["?window=composer&conversationId=conv-aurora", "?window=composer&conversationId=conv-aurora&head=1"]) {
      window.history.replaceState({}, "", `/${search}`);
      const { unmount } = render(<App />);
      await screen.findByRole("textbox", { name: "Message" });
      expect(plugins_list).not.toHaveBeenCalled();
      expect(document.querySelector("[data-composer-action]")).toBeNull();
      expect(document.querySelector("[data-plugin-tab]")).toBeNull();
      unmount();
    }
    window.history.replaceState({}, "", "/");
  });

  it("applies a pending composer insert to the latest draft, keeping text typed meanwhile", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { composerActions: [{ id: "tpl", title: "Template" }] } }]);
    vi.spyOn(bridge, "plugin_render").mockResolvedValue({ status: "ok", tree: { version: 1, root: { type: "button", id: "insert", label: "Insert" } } });
    let finish: (value: { status: "ok"; result: { kind: "insert"; text: string } }) => void = () => undefined;
    vi.spyOn(bridge, "plugin_action").mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    render(<App />);
    const textarea = await screen.findByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    fireEvent.click(await waitFor(() => {
      const trigger = document.querySelector<HTMLButtonElement>('[data-composer-action="com.example.notes/tpl"]');
      expect(trigger).not.toBeNull();
      return trigger!;
    }));
    fireEvent.click(await screen.findByRole("button", { name: "Insert" }));
    await waitFor(() => expect(bridge.plugin_action).toHaveBeenCalled());

    fireEvent.change(textarea, { target: { value: "later" } });
    await waitFor(() => expect(textarea.value).toBe("later"));
    await act(async () => finish({ status: "ok", result: { kind: "insert", text: "Hi " } }));

    await waitFor(() => expect(textarea.value).toContain("Hi "));
    expect(textarea.value).toContain("later");
    expect(textarea.value).toHaveLength("later".length + "Hi ".length);
  });

  it("selects a conversation only for an open result the native side returned", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { composerActions: [{ id: "tpl", title: "Template" }] } }]);
    vi.spyOn(bridge, "plugin_render").mockResolvedValue({ status: "ok", tree: { version: 1, root: { type: "button", id: "insert", label: "Insert" } } });
    const action = vi.spyOn(bridge, "plugin_action");
    const runInsert = async () => {
      render(<App />);
      await screen.findByRole("textbox", { name: "Message" });
      fireEvent.click(await waitFor(() => {
        const trigger = document.querySelector<HTMLButtonElement>('[data-composer-action="com.example.notes/tpl"]');
        expect(trigger).not.toBeNull();
        return trigger!;
      }));
      fireEvent.click(await screen.findByRole("button", { name: "Insert" }));
      await waitFor(() => expect(action).toHaveBeenCalled());
      await act(async () => undefined);
    };
    const selected = () => document.querySelector("[data-conversation-id][aria-current]")?.getAttribute("data-conversation-id");

    action.mockResolvedValue({ status: "stopped", reason: "trap" });
    await runInsert();
    expect(selected()).toBe("conv-aurora");
    cleanup();

    action.mockReset();
    action.mockResolvedValue({ status: "ok", result: { kind: "open", conversationId: "conv-river" } });
    await runInsert();
    await waitFor(() => expect(selected()).toBe("conv-river"));
  });

  it("the frame's Remove action opens the Plugins details in remove mode, and Plugin settings without a section opens details", async () => {
    const noSettings = { ...notes("enabled"), contributes: { views: [{ id: "inbox", title: "Inbox" }] } };
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([noSettings]);
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    fireEvent.click(await waitFor(() => {
      const rail = document.querySelector<HTMLButtonElement>(`[data-rail-item="${VIEW}"]`);
      expect(rail).not.toBeNull();
      return rail!;
    }));
    fireEvent.click(await screen.findByRole("button", { name: "Notes options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Plugin settings" }));
    await waitFor(() => expect(document.querySelector('[data-details-mode="view"]')).not.toBeNull());

    cleanup();
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    fireEvent.click(await waitFor(() => {
      const rail = document.querySelector<HTMLButtonElement>(`[data-rail-item="${VIEW}"]`);
      expect(rail).not.toBeNull();
      return rail!;
    }));
    fireEvent.click(await screen.findByRole("button", { name: "Notes options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove plugin…" }));
    await waitFor(() => expect(document.querySelector('[data-details-mode="remove"]')).not.toBeNull());
  });

  it("drops a pending composer insert when the same slot takes a different draft", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([{ ...notes("enabled"), contributes: { composerActions: [{ id: "tpl", title: "Template" }] } }]);
    vi.spyOn(bridge, "plugin_render").mockResolvedValue({ status: "ok", tree: { version: 1, root: { type: "button", id: "insert", label: "Insert" } } });
    let finish: (value: { status: "ok"; result: { kind: "insert"; text: string } }) => void = () => undefined;
    vi.spyOn(bridge, "plugin_action").mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    let refreshSession: () => void = () => undefined;
    vi.spyOn(bridge, "subscribe").mockImplementation((onChange) => { refreshSession = onChange as () => void; return () => undefined; });
    const aurora = snapshot.activeConversationId!;
    const base = { conversationId: aurora, recipientIds: [], attachmentIds: [], gatewayId: snapshot.gateways[0].id, simId: "sim-1", revision: "1" };
    let draft = { ...base, id: "draft-a", text: "" };
    vi.spyOn(bridge, "load_state").mockImplementation(async id => ({ ...structuredClone(snapshot), activeConversationId: id ?? snapshot.activeConversationId, draft }));

    render(<App />);
    const textarea = await screen.findByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    fireEvent.click(await waitFor(() => {
      const trigger = document.querySelector<HTMLButtonElement>('[data-composer-action="com.example.notes/tpl"]');
      expect(trigger).not.toBeNull();
      return trigger!;
    }));
    fireEvent.click(await screen.findByRole("button", { name: "Insert" }));
    await waitFor(() => expect(bridge.plugin_action).toHaveBeenCalled());

    draft = { ...base, id: "draft-b", text: "Replacement" };
    await act(async () => refreshSession());
    await waitFor(() => expect(textarea.value).toBe("Replacement"));
    await act(async () => finish({ status: "ok", result: { kind: "insert", text: "Hi " } }));
    await act(async () => undefined);
    expect(textarea.value).toBe("Replacement");
  });

  it("does not reopen remove mode when Settings is left and reopened after the request was delivered", async () => {
    vi.spyOn(bridge, "plugins_list").mockResolvedValue([notes("enabled")]);
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    fireEvent.click(await waitFor(() => {
      const rail = document.querySelector<HTMLButtonElement>(`[data-rail-item="${VIEW}"]`);
      expect(rail).not.toBeNull();
      return rail!;
    }));
    fireEvent.click(await screen.findByRole("button", { name: "Notes options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove plugin…" }));
    await waitFor(() => expect(document.querySelector('[data-details-mode="remove"]')).not.toBeNull());

    fireEvent.click(document.getElementById("plugin-remove-cancel")!);
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-rail-item="conversations"]')!);
    await waitFor(() => expect(document.getElementById("settings-plugins")).toBeNull());
    openSettings();
    await screen.findByRole("switch", { name: "Notes on" });
    await act(async () => undefined);
    expect(document.querySelector('[data-details-mode="remove"]')).toBeNull();
  });
});
