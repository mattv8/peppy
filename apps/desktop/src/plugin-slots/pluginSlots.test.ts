import { describe, expect, it } from "vitest";
import { domId } from "@peppy/desktop-ui/plugin-ui";
import type { ActionResult, PluginSummary } from "@peppy/generated/plugins";
import {
  actionEffect,
  composerActionEntries,
  messageActionGroups,
  PLUGIN_VIEW_LIMIT,
  pluginNavigation,
  pluginTabEntries,
  insertAtSelection,
  messageActionView,
  pluginViewTarget,
  nextConversationTab,
  sameDraftIdentity,
  settingsSectionForPlugin,
} from "./pluginSlots";

function plugin(overrides: Partial<PluginSummary> & Pick<PluginSummary, "id">): PluginSummary {
  return {
    name: overrides.id,
    version: "1.0.0",
    state: "enabled",
    permissions: [],
    origins: [],
    contributes: {},
    installedAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-01T00:00:00Z",
    treeHash: "a".repeat(64),
    source: { kind: "file" },
    ...overrides,
  };
}

const notes = plugin({
  id: "com.example.notes",
  name: "Notes",
  contributes: {
    views: [{ id: "inbox", title: "Inbox", icon: "inbox" }, { id: "tags", title: "Tags" }],
    conversationTabs: [{ id: "notes", title: "Notes" }],
    messageActions: [{ id: "save", title: "Save note", icon: "bookmark" }],
    composerActions: [{ id: "template", title: "Template" }],
  },
});

describe("plugin navigation", () => {
  it("builds the view target from plugin and view ids", () => {
    expect(pluginViewTarget("com.example.notes", "inbox")).toBe("plugin:com.example.notes:inbox");
  });

  it("lists views of turned-on plugins in install order, then manifest order", () => {
    const other = plugin({ id: "org.other.tool", name: "Tool", contributes: { views: [{ id: "home", title: "Home" }] } });
    const { items } = pluginNavigation([notes, other]);
    expect(items.map(item => item.target)).toEqual([
      "plugin:com.example.notes:inbox",
      "plugin:com.example.notes:tags",
      "plugin:org.other.tool:home",
    ]);
    expect(items[0]).toMatchObject({ title: "Inbox", pluginName: "Notes", icon: "inbox" });
  });

  it("hides views of turned-off or unapproved plugins", () => {
    const off = { ...notes, state: "disabled" as const };
    const pending = { ...notes, state: "needs_approval" as const };
    expect(pluginNavigation([off, pending]).items).toEqual([]);
  });

  it("keeps stopped plugins visible so their frame can show the stopped state", () => {
    expect(pluginNavigation([{ ...notes, state: "stopped", stopReason: "timeout" }]).items).toHaveLength(2);
  });

  it("moves views beyond the limit into overflow", () => {
    const views = (prefix: string) => Array.from({ length: 3 }, (_, index) => ({ id: `${prefix}-${index}`, title: `${prefix} ${index}` }));
    const many = plugin({ id: "org.many.views", name: "Many", contributes: { views: views("many") } });
    const more = plugin({ id: "org.more.views", name: "More", contributes: { views: views("more") } });
    const { items, overflow } = pluginNavigation([notes, many, more]);
    expect(PLUGIN_VIEW_LIMIT).toBe(6);
    expect(items).toHaveLength(6);
    expect(overflow.map(entry => entry.target)).toEqual(["plugin:org.more.views:more-1", "plugin:org.more.views:more-2"]);
  });
});

describe("conversation tabs and message and composer actions", () => {
  it("limits tabs to their conversation network while unrestricted tabs remain visible", () => {
    const whatsapp = plugin({ id: "org.example.whatsapp", contributes: { conversationTabs: [{ id: "info", title: "Info", networks: ["whatsapp"] }] } });
    const phone = plugin({ id: "org.example.phone", contributes: { conversationTabs: [{ id: "phone", title: "Phone", networks: ["phone"] }] } });
    expect(pluginTabEntries([notes, phone], undefined).map(tab => tab.tabId)).toEqual(["notes"]);
    expect(pluginTabEntries([notes, whatsapp], "phone").map(tab => tab.tabId)).toEqual(["notes"]);
    const tabs = pluginTabEntries([notes, whatsapp], "whatsapp");
    expect(tabs.map(tab => tab.tabId)).toEqual(["notes", "info"]);
    expect(nextConversationTab(tabs[1].id, pluginTabEntries([notes, whatsapp], "phone"))).toBe("messages");
  });
  it("lists turned-on conversation tabs with their plugin name", () => {
    expect(pluginTabEntries([notes], "phone")).toEqual([
      expect.objectContaining({ id: "plugin:com.example.notes:notes", title: "Notes", pluginName: "Notes", pluginId: "com.example.notes" }),
    ]);
  });

  it("groups message actions by plugin", () => {
    expect(messageActionGroups([notes])).toEqual([
      { pluginId: "com.example.notes", pluginName: "Notes", actions: [expect.objectContaining({ actionId: "save", title: "Save note" })] },
    ]);
  });

  it("lists composer actions with stable keys", () => {
    expect(composerActionEntries([notes])).toEqual([
      expect.objectContaining({ key: "com.example.notes/template", title: "Template" }),
    ]);
  });

  it("offers no entries for plugins that are off", () => {
    const off = { ...notes, state: "disabled" as const };
    expect(messageActionGroups([off])).toEqual([]);
    expect(composerActionEntries([off])).toEqual([]);
    expect(pluginTabEntries([off], "phone")).toEqual([]);
  });
});

describe("action results", () => {
  const insert: ActionResult = { kind: "insert", text: "Hello" };
  const attach: ActionResult = { kind: "attach", name: "a.png", mediaType: "image/png", bytesBase64: "AA==" };
  const open: ActionResult = { kind: "open", conversationId: "conv-1" };

  it("selects the conversation for open results on any surface", () => {
    expect(actionEffect("messageAction", open)).toEqual({ kind: "select-conversation", conversationId: "conv-1" });
    expect(actionEffect("composerAction", open)).toEqual({ kind: "select-conversation", conversationId: "conv-1" });
  });

  it("applies insert and attach only for composer actions", () => {
    expect(actionEffect("composerAction", insert)).toEqual({ kind: "insert", text: "Hello" });
    expect(actionEffect("composerAction", attach)).toMatchObject({ kind: "attach", name: "a.png" });
    expect(actionEffect("messageAction", insert)).toEqual({ kind: "rejected" });
    expect(actionEffect("messageAction", attach)).toEqual({ kind: "rejected" });
  });

  it("leaves display results to the surface", () => {
    expect(actionEffect("messageAction", { kind: "copy", text: "x" })).toEqual({ kind: "display" });
    expect(actionEffect("view", { kind: "none" })).toEqual({ kind: "display" });
  });
});

describe("DOM ids and text insertion", () => {
  it("derives stable DOM ids from plugin and contribution ids", () => {
    expect(domId("com.example.notes")).toBe("com_example_notes");
    expect(domId("com.example.notes", "notes")).toBe("com_example_notes__notes");
  });

  it("inserts at the caret and replaces a selection", () => {
    expect(insertAtSelection("Hello world", { start: 5, end: 5 }, ",")).toEqual({ text: "Hello, world", caret: 6 });
    expect(insertAtSelection("Hello world", { start: 6, end: 11 }, "there")).toEqual({ text: "Hello there", caret: 11 });
  });

  it("clamps selections that fall outside the draft", () => {
    expect(insertAtSelection("abc", { start: 10, end: 20 }, "!")).toEqual({ text: "abc!", caret: 4 });
  });
});

describe("message action results", () => {
  const tree = { version: 1 as const, root: { type: "text" as const, text: "Saved" } };

  it("maps each result kind to a panel view", () => {
    expect(messageActionView({ status: "ok", result: { kind: "render", tree } })).toEqual({ kind: "tree", tree });
    expect(messageActionView({ status: "ok", result: { kind: "notice", tone: "info", text: "Done" } })).toEqual({ kind: "notice", tone: "info", text: "Done" });
    expect(messageActionView({ status: "ok", result: { kind: "copy", text: "x" } })).toEqual({ kind: "copied", text: "x" });
    expect(messageActionView({ status: "ok", result: { kind: "open", conversationId: "c1" } })).toEqual({ kind: "selected", conversationId: "c1" });
    expect(messageActionView({ status: "ok", result: { kind: "none" } })).toEqual({ kind: "closed" });
  });

  it("refuses insert and attach outside composer actions", () => {
    expect(messageActionView({ status: "ok", result: { kind: "insert", text: "x" } })).toEqual({ kind: "error", code: "invalid_output" });
    expect(messageActionView({ status: "ok", result: { kind: "attach", name: "a.png", mediaType: "image/png", bytesBase64: "AA==" } })).toEqual({ kind: "error", code: "invalid_output" });
  });

  it("maps stopped, error and stale outcomes", () => {
    expect(messageActionView({ status: "stopped", reason: "timeout" })).toEqual({ kind: "stopped", reason: "timeout" });
    expect(messageActionView({ status: "error", code: "handler_threw", message: "" })).toEqual({ kind: "error", code: "handler_threw" });
    expect(messageActionView({ status: "stale" })).toEqual({ kind: "error", code: "stale" });
  });
});

describe("settings requests from a plugin surface", () => {
  it("asks for the plugin's own section when it has settings, and for Plugins otherwise", () => {
    const withSettings = plugin({ id: "com.example.notes", contributes: { settings: { title: "Notes" } } });
    expect(settingsSectionForPlugin(withSettings)).toBe("plugin-com_example_notes");
    expect(settingsSectionForPlugin(plugin({ id: "org.other.tool" }))).toBe("plugins");
  });
});

describe("conversation tab memory", () => {
  const tabs = pluginTabEntries([notes], "phone");

  it("keeps the selected plugin tab while the same plugin still contributes it", () => {
    expect(nextConversationTab("plugin:com.example.notes:notes", tabs)).toBe("plugin:com.example.notes:notes");
  });

  it("falls back to Messages when the tab is no longer contributed", () => {
    expect(nextConversationTab("plugin:com.example.notes:gone", tabs)).toBe("messages");
    expect(nextConversationTab("plugin:org.other.tool:notes", tabs)).toBe("messages");
    expect(nextConversationTab("media", tabs)).toBe("messages");
  });
});

describe("draft identity", () => {
  it("matches only the same slot and the same draft", () => {
    const captured = { slot: "slot-1", draftId: "draft-a" };
    expect(sameDraftIdentity(captured, { slot: "slot-1", draftId: "draft-a" })).toBe(true);
    expect(sameDraftIdentity(captured, { slot: "slot-1", draftId: "draft-b" })).toBe(false);
    expect(sameDraftIdentity(captured, { slot: "slot-2", draftId: "draft-a" })).toBe(false);
    expect(sameDraftIdentity(captured, undefined)).toBe(false);
  });
});
