export type SettingsSection = { id: string; label: string };

export function settingsSections({
  startupSupported, showUpdates, browserHost, hasAccount, hasTypingShare, hasDiagnostics, extraSections = [],
}: {
  startupSupported: boolean;
  showUpdates: boolean;
  browserHost: boolean;
  hasAccount: boolean;
  hasTypingShare: boolean;
  hasDiagnostics: boolean;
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
    ...extraSections,
    { id: "advanced", label: "Advanced" },
    ...(hasDiagnostics ? [{ id: "diagnostics", label: "Diagnostics" }] : []),
  ];
}
