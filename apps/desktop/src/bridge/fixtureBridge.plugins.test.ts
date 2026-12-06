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

/** Loads a fresh fixture module, so a test can reach its test-only helpers with the same instance. */
async function fixtureModuleAt(search: string): Promise<FixtureModule> {
  window.history.replaceState(null, "", `/${search}`);
  vi.resetModules();
  return import("./fixtureBridge");
}

const LINK = (name: string) => `https://github.com/mattv8/peppy-plugins#${name}`;
const WHATSAPP_LINK = LINK("whatsapp");

describe("fixture plugin links and updates", () => {
  it.each([
    ["missing", "plugin-release-not-found"],
    ["noasset", "plugin-release-asset-missing"],
    ["badsum", "plugin-checksum-mismatch"],
    ["huge", "plugin-limit"],
    ["offline", "plugin-download-failed"],
    ["ratelimited", "plugin-rate-limited"],
  ])("rejects the #%s link with %s", async (name, code) => {
    const bridge = await fixtureAt("");
    await expect(bridge.plugin_resolve_link!(LINK(name), "request-1")).rejects.toMatchObject({ code });
  });

  it("resolves the #whatsapp link to an update of the installed plugin, with its current state", async () => {
    const preview = await (await fixtureAt("")).plugin_resolve_link!(WHATSAPP_LINK, "request-1");
    expect(preview).toMatchObject({
      kind: "update",
      requiresApproval: false,
      manifest: { id: "pro.peppy.whatsapp", version: "0.3.0" },
      current: { version: "0.1.0" },
      link: { url: WHATSAPP_LINK, tag: "whatsapp-v0.3.0" },
    });
    expect(preview?.previewId).toEqual(expect.any(String));
  });

  it("resolves the #whatsapp link to same once the newest version is installed", async () => {
    const bridge = await fixtureAt("");
    const update = await bridge.plugin_resolve_link!(WHATSAPP_LINK, "request-1");
    await bridge.plugin_install!(update!.previewId);
    const preview = await bridge.plugin_resolve_link!(WHATSAPP_LINK, "request-2");
    expect(preview).toMatchObject({ kind: "same", current: { version: "0.3.0" }, link: { url: WHATSAPP_LINK, tag: "whatsapp-v0.3.0" } });
  });

  it("resolves the #whatsapp link to a new preview when the plugin is not installed", async () => {
    const bridge = await fixtureAt("");
    await bridge.plugin_remove!("pro.peppy.whatsapp");
    const preview = await bridge.plugin_resolve_link!(WHATSAPP_LINK, "request-1");
    expect(preview).toMatchObject({ kind: "new", requiresApproval: true, manifest: { id: "pro.peppy.whatsapp", version: "0.3.0" }, link: { url: WHATSAPP_LINK, tag: "whatsapp-v0.3.0" } });
    expect(preview?.current).toBeUndefined();
  });

  it("resolves the slow link to an update of the installed plugin when it is not cancelled", async () => {
    const { fixtureBridge: bridge, setFixtureSlowLinkDelayForTests } = await fixtureModuleAt("");
    setFixtureSlowLinkDelayForTests(0);
    await expect(bridge.plugin_resolve_link!(LINK("slow"), "request-1")).resolves.toMatchObject({ kind: "update" });
  });

  it("rejects a link that is not a plugin link", async () => {
    await expect((await fixtureAt("")).plugin_resolve_link!("http://github.com/a/b#c", "request-1")).rejects.toMatchObject({ code: "plugin-link-invalid" });
  });

  it("resolves the slow link to null when it is cancelled with its request id", async () => {
    const { fixtureBridge: bridge, setFixtureSlowLinkDelayForTests } = await fixtureModuleAt("");
    setFixtureSlowLinkDelayForTests(60_000);
    const pending = bridge.plugin_resolve_link!(LINK("slow"), "request-cancel");
    await bridge.plugin_cancel_download!("request-cancel");
    await expect(pending).resolves.toBeNull();
  });

  it("ignores a cancel for a request it does not know", async () => {
    await expect((await fixtureAt("")).plugin_cancel_download!("unknown-request")).resolves.toBeUndefined();
  });

  it("gives the WhatsApp plugin a link source with an update, and the others a file source", async () => {
    const plugins = await (await fixtureAt("")).plugins_list!();
    expect(plugins.find(plugin => plugin.id === "pro.peppy.whatsapp")).toMatchObject({
      source: { kind: "link", url: WHATSAPP_LINK, checkUpdates: true },
      updateAvailable: { version: "0.3.0", tag: "whatsapp-v0.3.0" },
    });
    expect(plugins.find(plugin => plugin.id === "com.example.notes")).toMatchObject({ source: { kind: "file" } });
  });

  it("turns update checks off, which clears the update, and on again", async () => {
    const bridge = await fixtureAt("");
    const off = await bridge.plugin_set_update_checks!("pro.peppy.whatsapp", false);
    expect(off.updateAvailable).toBeUndefined();
    expect(off.source).toMatchObject({ kind: "link", checkUpdates: false });
    const on = await bridge.plugin_set_update_checks!("pro.peppy.whatsapp", true);
    expect(on.source).toMatchObject({ kind: "link", checkUpdates: true, lastCheckedAt: expect.any(String) });
  });

  it("checks for updates on a link plugin and records the check", async () => {
    const checked = await (await fixtureAt("")).plugin_check_updates!("pro.peppy.whatsapp");
    expect(checked.source).toMatchObject({ kind: "link", lastCheckedAt: expect.any(String) });
  });

  it("refuses update calls for a plugin added from a file", async () => {
    const bridge = await fixtureAt("");
    await expect(bridge.plugin_check_updates!("com.example.notes")).rejects.toMatchObject({ code: "plugin-not-link" });
    await expect(bridge.plugin_set_update_checks!("com.example.notes", true)).rejects.toMatchObject({ code: "plugin-not-link" });
    await expect(bridge.plugin_fetch_update!("com.example.notes", "request-1")).rejects.toMatchObject({ code: "plugin-not-link" });
  });

  it("fetches the update as an update preview that installs without new access, keeping the link", async () => {
    const { fixtureBridge: bridge, setFixtureSlowLinkDelayForTests } = await fixtureModuleAt("");
    setFixtureSlowLinkDelayForTests(0);
    const preview = await bridge.plugin_fetch_update!("pro.peppy.whatsapp", "request-1");
    expect(preview).toMatchObject({ kind: "update", requiresApproval: false, manifest: { version: "0.3.0" }, link: { url: WHATSAPP_LINK, tag: "whatsapp-v0.3.0" } });
    const installed = await bridge.plugin_install!(preview!.previewId);
    expect(installed).toMatchObject({ id: "pro.peppy.whatsapp", version: "0.3.0", source: { kind: "link", url: WHATSAPP_LINK, checkUpdates: true } });
    expect(installed.updateAvailable).toBeUndefined();
  });

  it("resolves #whatsapp-more to an update that adds an origin, so it needs consent, and keeps the link", async () => {
    const preview = await (await fixtureAt("")).plugin_resolve_link!(LINK("whatsapp-more"), "request-1");
    expect(preview).toMatchObject({
      kind: "update",
      requiresApproval: true,
      manifest: { id: "pro.peppy.whatsapp", version: "0.3.0", origins: ["https://api.example.com"] },
      added: { origins: ["https://api.example.com"] },
      current: { version: "0.1.0" },
      link: { url: LINK("whatsapp-more"), tag: "whatsapp-v0.3.0" },
    });
  });

  it("gives the same version with a different tree its own approval, never a source-only change, even with an added origin", async () => {
    const bridge = await fixtureAt("");
    const update = await bridge.plugin_resolve_link!(WHATSAPP_LINK, "request-1");
    await bridge.plugin_install!(update!.previewId);
    const preview = await bridge.plugin_resolve_link!(LINK("whatsapp-more"), "request-2");
    expect(preview).toMatchObject({
      kind: "update",
      requiresApproval: true,
      sourceChangeOnly: false,
      current: { version: "0.3.0" },
      manifest: { version: "0.3.0" },
      added: { origins: ["https://api.example.com"] },
    });
  });

  it("treats the same version and tree from another link as a source-only change that needs approval", async () => {
    const bridge = await fixtureAt("");
    const update = await bridge.plugin_resolve_link!(WHATSAPP_LINK, "request-1");
    await bridge.plugin_install!(update!.previewId);
    const preview = await bridge.plugin_resolve_link!("https://github.com/other/peppy-plugins#whatsapp", "request-2");
    expect(preview).toMatchObject({
      kind: "update",
      requiresApproval: true,
      sourceChangeOnly: true,
      current: { version: "0.3.0" },
      link: { url: "https://github.com/other/peppy-plugins#whatsapp" },
    });
    expect(preview?.added).toEqual({ permissions: [], origins: [], contributions: [] });
  });

  it("requires consent for a newer version from another link, even without new access", async () => {
    const preview = await (await fixtureAt("")).plugin_resolve_link!("https://github.com/other/peppy-plugins#whatsapp", "request-1");
    expect(preview).toMatchObject({ kind: "update", requiresApproval: true, sourceChangeOnly: false, manifest: { version: "0.3.0" }, current: { version: "0.1.0" } });
  });

  it("gives each release artifact its own tree: the installed one, the newer one and the one that adds an origin", async () => {
    const bridge = await fixtureAt("");
    const installed = (await bridge.plugins_list!()).find(plugin => plugin.id === "pro.peppy.whatsapp")!;
    const newer = await bridge.plugin_resolve_link!(WHATSAPP_LINK, "request-1");
    const consent = await bridge.plugin_resolve_link!(LINK("whatsapp-more"), "request-2");
    const trees = [installed.treeHash, newer!.treeHash, consent!.treeHash];
    expect(new Set(trees).size).toBe(3);
  });

  it("reports the newest tree as same once installed, since the fetch compares tree identity", async () => {
    const { fixtureBridge: bridge, setFixtureSlowLinkDelayForTests } = await fixtureModuleAt("");
    setFixtureSlowLinkDelayForTests(0);
    const update = await bridge.plugin_fetch_update!("pro.peppy.whatsapp", "request-1");
    await bridge.plugin_install!(update!.previewId);
    const again = await bridge.plugin_fetch_update!("pro.peppy.whatsapp", "request-2");
    expect(again).toMatchObject({ kind: "same", requiresApproval: false });
  });

  it("cancels a plugin update that is still downloading, resolving null", async () => {
    const { fixtureBridge: bridge, setFixtureSlowLinkDelayForTests } = await fixtureModuleAt("");
    setFixtureSlowLinkDelayForTests(60_000);
    const pending = bridge.plugin_fetch_update!("pro.peppy.whatsapp", "request-update");
    await bridge.plugin_cancel_download!("request-update");
    await expect(pending).resolves.toBeNull();
  });

  it("notifies plugins-changed listeners until they unsubscribe", async () => {
    const { fixtureBridge: bridge, emitFixturePluginsChangedForTests } = await fixtureModuleAt("");
    const listener = vi.fn();
    const unsubscribe = bridge.subscribe_plugins_changed!(listener);
    emitFixturePluginsChangedForTests();
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
    emitFixturePluginsChangedForTests();
    expect(listener).toHaveBeenCalledTimes(1);
  });
});
