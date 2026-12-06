import { afterEach, describe, expect, it, vi } from "vitest";

type FixtureModule = typeof import("./fixtureBridge");

/** Loads a fresh fixture whose startup read sees `search`, as the dev server does with the page URL. */
async function fixtureAt(search: string): Promise<FixtureModule["fixtureBridge"]> {
  window.history.replaceState(null, "", `/${search}`);
  vi.resetModules();
  return (await import("./fixtureBridge")).fixtureBridge;
}

const PNG_DATA_URL = /^data:image\/png;base64,[A-Za-z0-9+/=]+$/;
const notesTab = { pluginId: "com.example.notes", surface: { kind: "conversationTab", id: "notes" }, locale: "en-US", theme: "light" } as const;
const translateMessage = { pluginId: "com.example.translate", surface: { kind: "messageAction", id: "translate" }, messageId: "reaction-own-sent", locale: "en-US", theme: "light" } as const;

afterEach(() => {
  window.history.replaceState(null, "", "/");
});

describe("fixture plugins", () => {
  it("gives the snapshot a session scope so plugin surfaces load in vite dev", async () => {
    const snapshot = await fixtureAt("").then(bridge => bridge.load_state());
    expect(snapshot.sessionScopeId).toEqual(expect.any(String));
  });

  it("lists a stopped, an off and an approval-pending plugin next to the enabled ones", async () => {
    const plugins = await (await fixtureAt("")).plugins_list!();
    const states = Object.fromEntries(plugins.map(plugin => [plugin.id, plugin.state]));
    expect(states).toMatchObject({
      "com.example.notes": "enabled",
      "org.sample.digest": "stopped",
      "org.sample.quickreplies": "disabled",
      "org.sample.contacts": "needs_approval",
    });
  });

  it("gives every sample plugin a PNG icon, so none draws the puzzle fallback", async () => {
    const plugins = await (await fixtureAt("")).plugins_list!();
    for (const plugin of plugins) expect(plugin.iconDataUrl, plugin.id).toMatch(PNG_DATA_URL);
  });

  it("renders a tree for every surface a sample plugin contributes", async () => {
    const bridge = await fixtureAt("");
    const surfaces = [
      ["com.example.notes", "view", "inbox"],
      ["com.example.notes", "conversationTab", "notes"],
      ["com.example.notes", "composerAction", "templates"],
      ["com.example.notes", "settings", "settings"],
    ] as const;
    for (const [pluginId, kind, id] of surfaces) {
      const result = await bridge.plugin_render!({ pluginId, surface: { kind, id }, locale: "en-US", theme: "light" });
      expect(result).toMatchObject({ status: "ok", tree: { version: 1 } });
    }
  });

  it("reports the stopped plugin as stopped, with its reason", async () => {
    const result = await (await fixtureAt("")).plugin_render!({ pluginId: "org.sample.digest", surface: { kind: "view", id: "digest" }, locale: "en-US", theme: "light" });
    expect(result).toEqual({ status: "stopped", reason: "timeout" });
  });

  it("inserts text from a composer action without sending", async () => {
    const result = await (await fixtureAt("")).plugin_action!({
      pluginId: "com.example.notes",
      surface: { kind: "composerAction", id: "templates" },
      event: { type: "click", id: "templates", itemId: "template-running-late" },
      locale: "en-US",
      theme: "light",
    });
    expect(result).toEqual({ status: "ok", result: { kind: "insert", text: "I'm running about 10 minutes late, sorry!" } });
  });

  it("previews, installs and removes a new plugin", async () => {
    const bridge = await fixtureAt("");
    const preview = await bridge.plugin_pick_package!("folder");
    expect(preview).toMatchObject({ kind: "new", requiresApproval: true, manifest: { name: "Table tools" } });
    const installed = await bridge.plugin_install!(preview!.previewId);
    expect(installed).toMatchObject({ id: "org.sample.tables", state: "enabled" });
    expect((await bridge.plugins_list!()).some(plugin => plugin.id === "org.sample.tables")).toBe(true);
    await bridge.plugin_remove!("org.sample.tables");
    expect((await bridge.plugins_list!()).some(plugin => plugin.id === "org.sample.tables")).toBe(false);
  });

  it("previews a ZIP package separately from folder packages", async () => {
    const bridge = await fixtureAt("");
    const zip = await bridge.plugin_pick_package!("zip");
    expect(zip).toMatchObject({ kind: "new", requiresApproval: true, manifest: { name: "Archive tools" } });
    const folder = await bridge.plugin_pick_package!("folder");
    expect(folder?.manifest.name).not.toBe("Archive tools");
  });

  it("refuses to install a preview it does not know", async () => {
    await expect((await fixtureAt("")).plugin_install!("no-such-preview")).rejects.toMatchObject({ code: "plugin-preview-expired" });
  });
});

describe("fixture WhatsApp plugin", () => {
  it("mirrors the companion manifest: version, permissions, view and Chat info tab", async () => {
    const plugins = await (await fixtureAt("")).plugins_list!();
    const whatsapp = plugins.find(plugin => plugin.id === "pro.peppy.whatsapp");
    expect(whatsapp).toMatchObject({
      name: "Chats from WhatsApp",
      version: "0.1.0",
      author: "Peppy",
      description: "Lists your WhatsApp conversations and shows chat info for them.",
      permissions: ["conversations:list", "messages:read:open"],
      contributes: {
        views: [{ id: "whatsapp", title: "WhatsApp", icon: "message-circle" }],
        conversationTabs: [{ id: "chat-info", title: "Chat info", networks: ["whatsapp"] }],
      },
    });
  });

  it("lists the WhatsApp conversations in its view, with the group marked", async () => {
    const result = await (await fixtureAt("")).plugin_render!({ pluginId: "pro.peppy.whatsapp", surface: { kind: "view", id: "whatsapp" }, locale: "en-US", theme: "light" });
    expect(result).toMatchObject({ status: "ok", tree: { root: { type: "stack" } } });
    const json = JSON.stringify(result);
    expect(json).toContain('"id":"conv-wa-ana"');
    expect(json).toContain('"id":"conv-wa-weekend"');
    expect(json).toContain('"subtitle":"Group"');
    expect(json).toContain('"id":"conv-wa-bakery"');
  });

  it("opens a WhatsApp conversation from its view, and refuses one it no longer lists", async () => {
    const bridge = await fixtureAt("");
    const view = { pluginId: "pro.peppy.whatsapp", surface: { kind: "view", id: "whatsapp" }, locale: "en-US", theme: "light" } as const;
    const open = await bridge.plugin_action!({ ...view, event: { type: "click", id: "open-conversation", itemId: "conv-wa-ana" } });
    expect(open).toEqual({ status: "ok", result: { kind: "open", conversationId: "conv-wa-ana" } });
    const stale = await bridge.plugin_action!({ ...view, event: { type: "click", id: "open-conversation", itemId: "conv-gone" } });
    expect(stale).toEqual({ status: "ok", result: { kind: "notice", tone: "warning", text: "That WhatsApp conversation is no longer available." } });
  });

  it("draws Chat info for a WhatsApp conversation, and says when none is open", async () => {
    const bridge = await fixtureAt("");
    const tab = { pluginId: "pro.peppy.whatsapp", surface: { kind: "conversationTab", id: "chat-info" }, locale: "en-US", theme: "light" } as const;
    const weekend = await bridge.plugin_render!({ ...tab, conversationId: "conv-wa-weekend" });
    expect(JSON.stringify(weekend)).toContain("Ben Okafor, Mina Torres");
    const none = await bridge.plugin_render!(tab);
    expect(none).toEqual({ status: "ok", tree: { version: 1, root: { type: "empty", title: "No conversation open" } } });
  });
});

describe("fixture translate action", () => {
  it("shows the message it was opened on: its body, language pair and translation", async () => {
    const result = await (await fixtureAt("")).plugin_action!({ ...translateMessage });
    const json = JSON.stringify(result);
    expect(result).toMatchObject({ status: "ok", result: { kind: "render" } });
    expect(json).toContain("English to Spanish");
    expect(json).toContain("Yes, see you there!");
    expect(json).toContain("¡Sí, nos vemos allí!");
    expect(json).not.toContain("restaurant");
  });

  it("copies the translation of the message it was opened on", async () => {
    const result = await (await fixtureAt("")).plugin_action!({ ...translateMessage, event: { type: "click", id: "copy" } });
    expect(result).toEqual({ status: "ok", result: { kind: "copy", text: "¡Sí, nos vemos allí!" } });
  });

  it("says a message without a fixture translation can't be translated", async () => {
    const result = await (await fixtureAt("")).plugin_action!({ ...translateMessage, messageId: "message-wa-ana-1" });
    expect(result).toEqual({ status: "ok", result: { kind: "notice", tone: "info", text: "This message can't be translated in the fixture." } });
  });
});

describe("fixture plugins with ?plugins=stopped", () => {
  it("stops the notes and translate surfaces, and leaves the others running", async () => {
    const bridge = await fixtureAt("?plugins=stopped");
    expect(await bridge.plugin_render!(notesTab)).toEqual({ status: "stopped", reason: "timeout" });
    expect(await bridge.plugin_action!({ ...translateMessage })).toEqual({ status: "stopped", reason: "timeout" });
    const chat = await bridge.plugin_render!({ pluginId: "pro.peppy.whatsapp", surface: { kind: "view", id: "whatsapp" }, locale: "en-US", theme: "light" });
    expect(chat).toMatchObject({ status: "ok" });
  });

  it("keeps the plugin list as it is, so the stopped surfaces still show", async () => {
    const plugins = await (await fixtureAt("?plugins=stopped")).plugins_list!();
    expect(plugins.find(plugin => plugin.id === "com.example.notes")?.state).toBe("enabled");
  });
});

describe("fixture plugins with ?plugins=errors", () => {
  it("fails the render and action calls of the notes and translate plugins", async () => {
    const bridge = await fixtureAt("?plugins=errors");
    const failed = { status: "error", code: "handler_threw", message: "The plugin stopped with an error." };
    expect(await bridge.plugin_render!(notesTab)).toEqual(failed);
    expect(await bridge.plugin_action!({ ...translateMessage })).toEqual(failed);
    expect(await bridge.plugin_action!({ ...notesTab, event: { type: "click", id: "save-note" } })).toEqual(failed);
  });
});

describe("fixture plugins without a ?plugins= scenario", () => {
  it("renders the notes tab and runs the translate message action as before", async () => {
    const bridge = await fixtureAt("?plugins=bogus");
    expect(await bridge.plugin_render!(notesTab)).toMatchObject({ status: "ok", tree: { version: 1 } });
    expect(await bridge.plugin_action!({ ...translateMessage })).toMatchObject({ status: "ok", result: { kind: "render" } });
  });
});
