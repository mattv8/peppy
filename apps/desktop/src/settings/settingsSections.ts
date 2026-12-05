import type { PluginSummary } from "@peppy/generated/plugins";

export type SettingsSection = { id: string; label: string; /** Set for a plugin's settings section, which is listed as a sub-link under Plugins. */ pluginId?: string };

/** The DOM id part for a plugin id: `.` becomes `_` (ux.md §0). */
export const pluginDomId = (pluginId: string): string => pluginId.replaceAll(".", "_");

/** Turned-on plugins that contribute a settings section, in install order. Off and approval-pending plugins have none. */
export function pluginsWithSettings(plugins: PluginSummary[]): PluginSummary[] {
  return plugins.filter(plugin => plugin.contributes.settings !== undefined && plugin.state !== "disabled" && plugin.state !== "needs_approval");
}

export function pluginSettingsSections(plugins: PluginSummary[]): SettingsSection[] {
  return pluginsWithSettings(plugins).map(plugin => ({
    id: `plugin-${pluginDomId(plugin.id)}`,
    label: plugin.contributes.settings?.title ?? plugin.name,
    pluginId: plugin.id,
  }));
}

export function settingsSections({
  startupSupported, showUpdates, browserHost, hasAccount, hasTypingShare, hasDiagnostics, hasPlugins = false, hasConnectedApps = false, extraSections = [],
}: {
  /** Native desktop in self-hosted mode with the connector methods (ux.md §1, §7.1). */
  hasConnectedApps?: boolean;
  startupSupported: boolean;
  showUpdates: boolean;
  browserHost: boolean;
  hasAccount: boolean;
  hasTypingShare: boolean;
  hasDiagnostics: boolean;
  /** The host has plugin methods (desktop native, not the App Store build). */
  hasPlugins?: boolean;
  extraSections?: SettingsSection[];
}): SettingsSection[] {
  return [
    { id: "server", label: "Server" },
    { id: "sync", label: "Sync encryption" },
    { id: "devices", label: "Devices" },
    { id: "notifications", label: "Notifications" },
    { id: "messages", label: "Messages" },
    { id: "theme", label: "Appearance" },
    ...(startupSupported ? [{ id: "startup", label: "Startup" }] : []),
    ...(showUpdates ? [{ id: "updates", label: "Updates" }] : []),
    ...(browserHost ? [] : [{ id: "app-lock", label: "App lock" }]),
    ...(hasAccount ? [{ id: "account-billing", label: "Account" }] : []),
    ...(hasTypingShare ? [{ id: "rcs-features", label: "RCS Features" }] : []),
    ...(hasConnectedApps ? [{ id: "connected-apps", label: "Connected apps" }] : []),
    ...(hasPlugins ? [{ id: "plugins", label: "Plugins" }] : []),
    ...extraSections,
    { id: "advanced", label: "Advanced" },
    ...(hasDiagnostics ? [{ id: "diagnostics", label: "Diagnostics" }] : []),
  ];
}
