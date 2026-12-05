import { describe, expect, it } from "vitest";
import { fixtureBridge } from "./fixtureBridge";

describe("fixture plugins", () => {
  it("gives the snapshot a session scope so plugin surfaces load in vite dev", async () => {
    const snapshot = await fixtureBridge.load_state();
    expect(snapshot.sessionScopeId).toEqual(expect.any(String));
  });

  it("lists a stopped, an off and an approval-pending plugin next to the enabled ones", async () => {
    const plugins = await fixtureBridge.plugins_list!();
    const states = Object.fromEntries(plugins.map(plugin => [plugin.id, plugin.state]));
    expect(states).toMatchObject({
      "com.example.notes": "enabled",
      "org.sample.digest": "stopped",
      "org.sample.quickreplies": "disabled",
      "org.sample.contacts": "needs_approval",
    });
  });

  it("renders a tree for every surface a sample plugin contributes", async () => {
    const surfaces = [
      ["com.example.notes", "view", "inbox"],
      ["com.example.notes", "conversationTab", "notes"],
      ["com.example.notes", "composerAction", "templates"],
      ["com.example.notes", "settings", "settings"],
    ] as const;
    for (const [pluginId, kind, id] of surfaces) {
      const result = await fixtureBridge.plugin_render!({ pluginId, surface: { kind, id }, locale: "en-US", theme: "light" });
      expect(result).toMatchObject({ status: "ok", tree: { version: 1 } });
    }
  });

  it("reports the stopped plugin as stopped, with its reason", async () => {
    const result = await fixtureBridge.plugin_render!({ pluginId: "org.sample.digest", surface: { kind: "view", id: "digest" }, locale: "en-US", theme: "light" });
    expect(result).toEqual({ status: "stopped", reason: "timeout" });
  });

  it("inserts text from a composer action without sending", async () => {
    const result = await fixtureBridge.plugin_action!({
      pluginId: "com.example.notes",
      surface: { kind: "composerAction", id: "templates" },
      event: { type: "click", id: "templates", itemId: "template-thanks" },
      locale: "en-US",
      theme: "light",
    });
    expect(result).toEqual({ status: "ok", result: { kind: "insert", text: "Thanks, I'll reply later." } });
  });

  it("previews, installs and removes a new plugin", async () => {
    const preview = await fixtureBridge.plugin_pick_package!("folder");
    expect(preview).toMatchObject({ kind: "new", requiresApproval: true, manifest: { name: "Table tools" } });
    const installed = await fixtureBridge.plugin_install!(preview!.previewId);
    expect(installed).toMatchObject({ id: "org.sample.tables", state: "enabled" });
    expect((await fixtureBridge.plugins_list!()).some(plugin => plugin.id === "org.sample.tables")).toBe(true);
    await fixtureBridge.plugin_remove!("org.sample.tables");
    expect((await fixtureBridge.plugins_list!()).some(plugin => plugin.id === "org.sample.tables")).toBe(false);
  });

  it("previews a ZIP package separately from folder packages", async () => {
    const zip = await fixtureBridge.plugin_pick_package!("zip");
    expect(zip).toMatchObject({ kind: "new", requiresApproval: true, manifest: { name: "Archive tools" } });
    const folder = await fixtureBridge.plugin_pick_package!("folder");
    expect(folder?.manifest.name).not.toBe("Archive tools");
  });

  it("refuses to install a preview it does not know", async () => {
    await expect(fixtureBridge.plugin_install!("no-such-preview")).rejects.toMatchObject({ code: "plugin-preview-expired" });
  });
});
