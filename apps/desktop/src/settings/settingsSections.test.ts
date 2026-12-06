import { describe, expect, it } from "vitest";
import type { PluginSummary } from "@peppy/generated/plugins";
import { pluginDomId, pluginSettingsSections, pluginsWithSettings, settingsSections } from "./settingsSections";

const plugin = (id: string, overrides: Partial<PluginSummary> = {}): PluginSummary => ({
  id,
  name: id,
  version: "1.0.0",
  state: "enabled",
  permissions: [],
  origins: [],
  contributes: {},
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "a".repeat(64),
  source: { kind: "file" },
  ...overrides,
});

describe("settingsSections", () => {
  it("lists Connected apps before Plugins only when the host has connector methods", () => {
    const base = { startupSupported: false, showUpdates: false, browserHost: false, hasAccount: false, hasTypingShare: false, hasDiagnostics: false, hasPlugins: true };
    expect(settingsSections({ ...base, hasConnectedApps: true }).map(({ id }) => id)).toEqual(expect.arrayContaining(["connected-apps", "plugins"]));
    const ids = settingsSections({ ...base, hasConnectedApps: true }).map(({ id }) => id);
    expect(ids.indexOf("connected-apps")).toBeLessThan(ids.indexOf("plugins"));
    expect(settingsSections(base).map(({ id }) => id)).not.toContain("connected-apps");
  });

  it("inserts extra sections before Advanced without disturbing built-in order", () => {
    const sections = settingsSections({
      startupSupported: true,
      showUpdates: true,
      browserHost: false,
      hasAccount: true,
      hasTypingShare: true,
      hasDiagnostics: true,
      extraSections: [{ id: "plugin-example", label: "Example" }],
    });
    expect(sections.map(({ id }) => id)).toEqual([
      "server", "sync", "devices", "notifications", "messages", "theme", "startup",
      "updates", "app-lock", "account-billing", "rcs-features", "plugin-example",
      "advanced", "diagnostics",
    ]);
  });

  it("omits unavailable sections", () => {
    expect(settingsSections({
      startupSupported: false, showUpdates: false, browserHost: true,
      hasAccount: false, hasTypingShare: false, hasDiagnostics: false,
    }).map(({ id }) => id)).toEqual([
      "server", "sync", "devices", "notifications", "messages", "theme", "advanced",
    ]);
  });

  it("places Plugins after RCS features and before plugin settings and Advanced", () => {
    const sections = settingsSections({
      startupSupported: false, showUpdates: false, browserHost: false, hasAccount: false,
      hasTypingShare: true, hasDiagnostics: false, hasPlugins: true,
      extraSections: [{ id: "plugin-com_example_notes", label: "Conversation notes", pluginId: "com.example.notes" }],
    });
    expect(sections.map(({ id }) => id)).toEqual([
      "server", "sync", "devices", "notifications", "messages", "theme", "app-lock",
      "rcs-features", "plugins", "plugin-com_example_notes", "advanced",
    ]);
  });
});

describe("plugin settings sections", () => {
  it("uses dot-to-underscore DOM ids", () => {
    expect(pluginDomId("com.example.notes")).toBe("com_example_notes");
  });

  it("lists only turned-on plugins that contribute settings, in install order", () => {
    const plugins = [
      plugin("com.example.notes", { contributes: { settings: { title: "Conversation notes" } } }),
      plugin("com.example.off", { state: "disabled", contributes: { settings: { title: "Off" } } }),
      plugin("org.sample.digest", { state: "stopped", contributes: { settings: { title: "Digest" } } }),
      plugin("org.sample.plain"),
      plugin("org.sample.approval", { state: "needs_approval", contributes: { settings: { title: "Approval" } } }),
    ];
    expect(pluginsWithSettings(plugins).map(({ id }) => id)).toEqual(["com.example.notes", "org.sample.digest"]);
    expect(pluginSettingsSections(plugins)).toEqual([
      { id: "plugin-com_example_notes", label: "Conversation notes", pluginId: "com.example.notes" },
      { id: "plugin-org_sample_digest", label: "Digest", pluginId: "org.sample.digest" },
    ]);
  });
});
