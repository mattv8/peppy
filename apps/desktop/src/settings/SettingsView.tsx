import { useEffect, useRef, useState, useCallback, useMemo, type ReactNode } from "react";
import { type BillingManageableIn, type BillingProvider, type NotificationQuickReplySettings } from "@peppy/desktop-ui/bridge-contracts";
import { ExternalLink, Lock, LockOpen, type NavigationPosition, type PopoutMode, type AttachmentLayout, detectPlatform, TonePicker } from "@peppy/desktop-ui";
import { bridge, type DesktopSnapshot, type AppFilter, type NotificationCheck, type NotificationPreferences, type NotificationPersistence, type NotificationPersistenceSettings, type DesktopBridge, type AppLockStatus } from "../bridge/bridge";
import { NotificationSettings } from "../notifications/NotificationSettings";
import { DevicesSettings } from "./DevicesSettings";
import { pluginSettingsSections, pluginsWithSettings, settingsSections, type SettingsSection } from "./settingsSections";
import { PluginSettingsSection, PluginsSettings, type PluginSettingsRequest, type PluginsApi } from "./PluginsSettings";
import { ConnectedAppsSettings, type ConnectorSigninRequest } from "./ConnectedAppsSettings";
import { McpConnectHelp } from "./McpConnectHelp";
import { AttachmentStorageSettingsHost, HostedAccountSettings } from "./HostedAccountSettings";
import { FeedbackSettings } from "./FeedbackSettings";
import { PrivacySettings } from "./PrivacySettings";
import { RcsFeaturesSettings } from "./RcsFeaturesSettings";
import { AdvancedSettings } from "./AdvancedSettings";
import { DiagnosticsSettings, type DiagnosticsBridge } from "./DiagnosticsSettings";
import { AppLockSettings } from "../shell/AppLock";
import { UpdatesSettings } from "../updates/UpdatesSettings";
import { isTauriUpdateHost, useUpdateDistribution } from "../updates/updates";
import { syncStatusText } from "../shell/status";
import { type Theme } from "../shell/layout-persistence";
import { peppyCopy } from "../generated/peppyCopy";
import { CORAL_ACCENT_INDEX, accentSwatchColor } from "../shell/accent-color";
import { ReactionSettings } from "../reactions";
import { FALLBACK_ERROR, errorCode, errorText } from "../bridge/bridgeErrors";
import { scrollSettingsSection } from "./scrollToSection";


/** Sections a caller can open: built-in ids, Plugins, or one plugin's settings section (`plugin-<domId>`). */
export type RequestedSettingsSection = "notifications" | "notification-apps" | "devices" | "updates" | "plugins" | "connected-apps" | `plugin-${string}`;

type SettingsAction = "origin" | "unlock" | "account";

export function notificationPersistenceSettings(bridge: Pick<DesktopBridge, "get_notification_persistence" | "set_notification_persistence">):
  { load(): Promise<NotificationPersistenceSettings>; save(value: NotificationPersistence): Promise<void> } | undefined {
  if (!bridge.get_notification_persistence || !bridge.set_notification_persistence) return undefined;
  return {
    load: () => bridge.get_notification_persistence!(),
    save: value => bridge.set_notification_persistence!(value),
  };
}

export function notificationQuickReplySettings(bridge: Pick<DesktopBridge, "get_notification_quick_reply" | "set_notification_quick_reply">):
  { load(): Promise<NotificationQuickReplySettings>; save(enabled: boolean): Promise<void> } | undefined {
  if (!bridge.get_notification_quick_reply || !bridge.set_notification_quick_reply) return undefined;
  return {
    load: () => bridge.get_notification_quick_reply!(),
    save: enabled => bridge.set_notification_quick_reply!(enabled),
  };
}

function startupBackgroundHint(platform: ReturnType<typeof detectPlatform>, noLinuxTray: boolean, state: string | undefined): string {
  if (noLinuxTray) return peppyCopy.startup_background_tray_unavailable;
  if (state === "off") return peppyCopy.startup_background_needs_login;
  if (platform === "linux") return peppyCopy.startup_background_hint_system_tray;
  if (platform === "macos") return peppyCopy.startup_background_hint_menu_bar;
  return peppyCopy.startup_background_hint_notification_area;
}

/** Options for the narrow-window select. Plugin settings sit in one optgroup between Plugins and Advanced. */
function sectionOptions(sections: SettingsSection[]) {
  const nodes: ReactNode[] = [];
  let pluginGroup: SettingsSection[] = [];
  const flush = () => {
    if (pluginGroup.length === 0) return;
    nodes.push(<optgroup key={`plugin-settings-${pluginGroup[0].id}`} label="Plugin settings">{pluginGroup.map(sectionOption)}</optgroup>);
    pluginGroup = [];
  };
  for (const section of sections) {
    if (section.pluginId) {
      pluginGroup.push(section);
      continue;
    }
    flush();
    nodes.push(sectionOption(section));
  }
  flush();
  return nodes;
}

function sectionOption(section: SettingsSection) {
  return <option key={section.id} value={section.id}>{section.label}</option>;
}

/** Server, sync encryption and unlock state, shared by the Server, Sync and Account cards. */
export type SettingsSyncProps = {
  /** Changes each time "Free up space" asks for the storage card; 0 when nothing was requested. */
  storageRequest?: number;
  mode: "hosted" | "self-hosted";
  configuredOrigin?: string;
  origin: string;
  onOrigin(value: string): void;
  onAction(action: Exclude<SettingsAction, "account">): Promise<void>;
  encryption: DesktopSnapshot["encryption"]["state"];
  canUnlock: boolean;
  writesPaused: boolean;
  pauseNoticeVisible: boolean;
  browserHost?: boolean;
  serverOffline?: boolean;
  canRevealVaultSecret?: boolean;
};

/** Hosted account and billing state, and the account deletion outcome callbacks. */
export type SettingsAccountProps = {
  onOpenAccount(): Promise<void>;
  hostedDeployment?: boolean;
  accountUrl?: string;
  sessionScopeId?: string;
  accountReadOnly?: boolean;
  onAccountDeleted(result: { outcome: "deleted" | "pending"; provider: BillingProvider; executeAfter?: string | null; cancellable?: boolean }): void;
  onDeletionCanceled(): void;
};

/** This device: startup, app lock, lock now, typing share, diagnostics and adding a device. */
export type SettingsDeviceProps = {
  desktop?: DesktopSnapshot["desktop"];
  onStartAtLogin(enabled: boolean): Promise<void>;
  onLock?: () => Promise<void>;
  appLock: AppLockStatus | null;
  onAppLock(enabled: boolean): Promise<boolean>;
  typingShare?: boolean;
  typingShareError?: boolean;
  onTypingShare(enabled: boolean): void;
  /** Undefined when the host lacks any diagnostics method; the section is then absent. */
  diagnostics?: DiagnosticsBridge;
  onAddDevice?(): void;
  ownerPromotionSupported?: boolean;
  localOwnerMetadataPending?: boolean;
  onOwnerPromoted?(): void;
};

export type SettingsAppearanceProps = {
  theme: Theme;
  onTheme(theme: Theme): void;
  accentColor: number | null;
  onAccentColor(accentColor: number | null): void;
  accentError?: string;
  navigationPosition: NavigationPosition;
  onNavigationPosition(position: NavigationPosition): void;
  popoutMode: PopoutMode;
  onPopoutMode(mode: PopoutMode): void;
  compactTimestamps: boolean;
  onCompactTimestamps(enabled: boolean): void;
  attachmentLayout: AttachmentLayout;
  onAttachmentLayout(layout: AttachmentLayout): void;
  groupSenderAvatars: boolean;
  onGroupSenderAvatars(enabled: boolean): void;
  showReactions: boolean;
  onShowReactions(show: boolean): void;
};

export type SettingsNotificationProps = {
  notifications: DesktopSnapshot["notifications"];
  filters: AppFilter[];
  sources: { id: string; name: string }[];
  preferences: NotificationPreferences;
  onPreferences(preferences: NotificationPreferences): Promise<void>;
  onMute(filter: AppFilter): Promise<void>;
  onPermission(): Promise<NotificationCheck | void>;
  onOpenSettings(): Promise<void>;
  headsSupported: boolean;
};

export type SettingsPluginProps = {
  /** The one plugin store, owned by App, so the rail, tabs and this card always agree. */
  plugins: PluginsApi;
  /** From a plugin frame menu: opens that plugin's details (or remove) in Settings → Plugins. A new object each request. */
  pluginRequest?: PluginSettingsRequest;
  /** Called once a request has been delivered to this card, so the owner does not replay it on the next mount. */
  onPluginRequestHandled?(nonce: number): void;
};

export type SettingsMcpProps = {
  /** From the composer's "Sign in again": Connected apps opens that account's sign-in when it can be managed. */
  connectorSigninRequest?: ConnectorSigninRequest;
  onConnectorSigninRequestHandled?(nonce: number): void;
};

export type SettingsViewProps = {
  syncProps: SettingsSyncProps;
  accountProps: SettingsAccountProps;
  deviceProps: SettingsDeviceProps;
  appearanceProps: SettingsAppearanceProps;
  notificationProps: SettingsNotificationProps;
  pluginProps: SettingsPluginProps;
  mcpProps: SettingsMcpProps;
  requestedSection?: RequestedSettingsSection;
  onRequestedSectionConsumed?(): void;
  extraSections?: SettingsSection[];
};

export function SettingsView({
  syncProps: {
    storageRequest = 0,
    mode,
    configuredOrigin,
    origin,
    onOrigin,
    onAction,
    encryption,
    canUnlock,
    writesPaused,
    pauseNoticeVisible,
    browserHost = false,
    serverOffline = false,
    canRevealVaultSecret = false,
  },
  accountProps: {
    onOpenAccount,
    accountUrl,
    hostedDeployment = false,
    sessionScopeId,
    accountReadOnly = false,
    onAccountDeleted,
    onDeletionCanceled,
  },
  deviceProps: {
    desktop,
    onStartAtLogin,
    onLock,
    appLock,
    onAppLock,
    typingShare,
    typingShareError = false,
    onTypingShare,
    diagnostics,
    onAddDevice,
    ownerPromotionSupported,
    localOwnerMetadataPending,
    onOwnerPromoted,
  },
  appearanceProps: {
    theme,
    onTheme,
    accentColor,
    onAccentColor,
    accentError,
    navigationPosition,
    onNavigationPosition,
    popoutMode,
    onPopoutMode,
    compactTimestamps,
    onCompactTimestamps,
    attachmentLayout,
    onAttachmentLayout,
    groupSenderAvatars,
    onGroupSenderAvatars,
    showReactions,
    onShowReactions,
  },
  notificationProps: {
    notifications,
    filters,
    sources,
    preferences,
    onPreferences,
    onMute,
    onPermission,
    onOpenSettings,
    headsSupported,
  },
  pluginProps: { plugins, pluginRequest, onPluginRequestHandled },
  mcpProps: { connectorSigninRequest, onConnectorSigninRequestHandled },
  requestedSection,
  onRequestedSectionConsumed,
  extraSections,
}: SettingsViewProps) {
  const platform = detectPlatform();
  const [startupStatus, setStartupStatus] = useState<{ state: "on" | "off" | "approval_needed" | "unavailable"; background: boolean }>();
  const noLinuxTray = platform === "linux" && !desktop?.trayAvailable;
  const [savingStartup, setSavingStartup] = useState(false);
  const [startupError, setStartupError] = useState("");
  const [openLoginItemsError, setOpenLoginItemsError] = useState(false);
  const [billingSummary, setBillingSummary] = useState<{ provider: BillingProvider; manageableIn: BillingManageableIn }>();
  const [purchaseOptions, setPurchaseOptions] = useState<{ appStore: boolean; website: boolean }>();
  const [pendingAction, setPendingAction] = useState<SettingsAction | null>(null);
  const [actionError, setActionError] = useState<{ action: SettingsAction; message: string } | null>(null);
  const [revealError, setRevealError] = useState<string | null>(null);
  const nativeUpdateHost = !browserHost && isTauriUpdateHost();
  const updateDistribution = useUpdateDistribution(nativeUpdateHost);
  const showUpdates = nativeUpdateHost && updateDistribution !== "app_store";
  const settingsContentRef = useRef<HTMLDivElement>(null);
  const pendingSectionRef = useRef<string | null>(null);
  const scrollEndTimer = useRef<number | undefined>(undefined);
  const [activeSection, setActiveSection] = useState("server");
  const persistenceSettings = useMemo(() => notificationPersistenceSettings(bridge), [bridge]);
  const quickReplySettings = useMemo(() => notificationQuickReplySettings(bridge), [bridge]);
  const syncText = syncStatusText(encryption);
  const reloadStartupStatus = useCallback(async () => {
    if (!desktop?.startupSupported) return;
    setStartupStatus(await bridge.startup_status());
  }, [desktop?.startupSupported]);

  useEffect(() => {
    void reloadStartupStatus().catch(() => undefined);
    const refreshStartupStatus = () => void reloadStartupStatus().catch(() => undefined);
    window.addEventListener("focus", refreshStartupStatus);
    return () => window.removeEventListener("focus", refreshStartupStatus);
  }, [reloadStartupStatus]);

  useEffect(() => {
    if (browserHost) return;
    let active = true;
    void Promise.all([bridge.billing_summary(), bridge.purchase_options()]).then(([summary, options]) => {
      if (!active) return;
      setBillingSummary(summary);
      setPurchaseOptions(options);
    }).catch(() => undefined);
    return () => { active = false; };
  }, [browserHost]);

  const runAction = async (action: SettingsAction) => {
    if (pendingAction) return;
    setPendingAction(action);
    setActionError(null);
    try {
      if (action === "account") await onOpenAccount();
      else await onAction(action);
    } catch (error) {
      setActionError({ action, message: errorText(error) });
    } finally {
      setPendingAction(null);
    }
  };
  const actionPending = (action: SettingsAction) => pendingAction === action;
  const actionAlert = (action: SettingsAction) =>
    actionError?.action === action && <p className="settings-error" role="alert">{actionError.message}</p>;
  const connectionLabel = browserHost ? "Fixed server" : mode === "hosted" ? "Peppy Hosted" : "Self-hosted";
  const hasAccount = (!browserHost && mode === "hosted") || Boolean(browserHost && accountUrl);
  // Account and billing hold hosted storage; community vaults only show the server quota.
  useEffect(() => {
    if (storageRequest > 0) scrollSettingsSection(hasAccount ? "settings-account-billing" : "settings-server");
  }, [storageRequest, hasAccount]);
  const pluginsLocked = encryption !== "unlocked" || Boolean(appLock?.locked);
  const [pluginRequestState, setPluginRequest] = useState<PluginSettingsRequest>();
  useEffect(() => {
    if (!pluginRequest) return;
    setPluginRequest(pluginRequest);
    onPluginRequestHandled?.(pluginRequest.nonce);
  }, [pluginRequest, onPluginRequestHandled]);
  const pluginSettings = plugins.supported && !pluginsLocked ? pluginSettingsSections(plugins.plugins) : [];
  const connectedAppsDistributionAllowed = nativeUpdateHost ? updateDistribution === "direct" : import.meta.env.DEV;
  const capabilityScope = JSON.stringify([sessionScopeId, mode, configuredOrigin]);
  const [hostedCapability, setHostedCapability] = useState<{ scope: string; visible: boolean }>();
  const capabilityScopeRef = useRef(capabilityScope);
  const capabilityGeneration = useRef(0);
  const capabilityVisibleRef = useRef(false);
  capabilityScopeRef.current = capabilityScope;
  capabilityVisibleRef.current = hostedCapability?.scope === capabilityScope && hostedCapability.visible;
  const updateHostedCapability = useCallback((status: { available: boolean; enabled: boolean }, transition?: "revoked") => {
    if (capabilityScopeRef.current !== capabilityScope) return;
    capabilityGeneration.current += 1;
    setHostedCapability({
      scope: capabilityScope,
      visible: status.available || status.enabled || (transition === "revoked" && capabilityVisibleRef.current),
    });
  }, [capabilityScope]);
  useEffect(() => {
    if (browserHost || mode !== "hosted" || !sessionScopeId || !connectedAppsDistributionAllowed || !bridge.connectors_status) return;
    let active = true;
    const refresh = () => {
      if (capabilityVisibleRef.current) return;
      const generation = ++capabilityGeneration.current;
      void bridge.connectors_status!().then(status => {
        if (active && generation === capabilityGeneration.current) updateHostedCapability(status);
      }).catch(() => undefined);
    };
    refresh();
    window.addEventListener("focus", refresh);
    return () => { active = false; window.removeEventListener("focus", refresh); };
  }, [browserHost, mode, sessionScopeId, connectedAppsDistributionAllowed, updateHostedCapability, capabilityScope, pluginsLocked, serverOffline]);
  const connectedAppsVisible = !browserHost && connectedAppsDistributionAllowed && typeof bridge.connectors_status === "function" &&
    (mode === "self-hosted" || (hostedCapability?.scope === capabilityScope && hostedCapability.visible));
  const sections = settingsSections({
    startupSupported: Boolean(desktop?.startupSupported),
    showUpdates, browserHost, hasAccount,
    hasTypingShare: typingShare !== undefined,
    hasDiagnostics: Boolean(diagnostics),
    hasPlugins: plugins.supported,
    hasConnectedApps: connectedAppsVisible,
    extraSections: [...pluginSettings, ...(extraSections ?? [])],
  });
  const sectionElementId = (id: string) => {
    if (id === "notifications") return "notification-settings";
    return `settings-${id}`;
  };
  const sectionIds = sections.map((section) => section.id).join(",");
  useEffect(() => {
    if (!sections.some((section) => section.id === activeSection)) {
      setActiveSection(sections[0]?.id ?? "server");
    }
  }, [activeSection, sectionIds]);
  const selectSection = useCallback((id: string) => {
    const notificationApps = id === "notification-apps";
    const activeId = notificationApps ? "notifications" : id;
    const section = document.getElementById(notificationApps ? "notification-apps-group" : sectionElementId(activeId)) ??
      document.getElementById(sectionElementId(activeId));
    setActiveSection(activeId);
    pendingSectionRef.current = activeId;
    if (scrollEndTimer.current) window.clearTimeout(scrollEndTimer.current);
    scrollEndTimer.current = window.setTimeout(() => {
      pendingSectionRef.current = null;
    }, 100);
    if (section) scrollSettingsSection(section);
  }, []);

  /** The card heading takes focus, as the Plugins heading does. Shared by a request and the Devices link. */
  const focusConnectedApps = useCallback(() => {
    window.setTimeout(() => document.getElementById("settings-connected-apps-title")?.focus({ preventScroll: true }), 0);
  }, []);
  const openConnectedApps = useCallback(() => {
    selectSection("connected-apps");
    focusConnectedApps();
  }, [focusConnectedApps, selectSection]);

  useEffect(() => {
    if (!requestedSection) return;
    if (requestedSection === "connected-apps" && nativeUpdateHost &&
        typeof bridge.connectors_status === "function" && updateDistribution === undefined) return;
    if (requestedSection === "connected-apps" && mode === "hosted" && sessionScopeId && !browserHost &&
        connectedAppsDistributionAllowed && bridge.connectors_status && hostedCapability?.scope !== capabilityScope) return;
    selectSection(requestedSection === "connected-apps" && !connectedAppsVisible ? "server" : requestedSection);
    if (requestedSection === "devices") {
      window.setTimeout(() => {
        const addDevice = document.getElementById("devices-add-device") as HTMLButtonElement | null;
        (addDevice && !addDevice.disabled ? addDevice : document.getElementById("settings-devices-title"))?.focus({ preventScroll: true });
      }, 0);
    } else if (requestedSection === "connected-apps") {
      focusConnectedApps();
    } else if (requestedSection === "plugins" || requestedSection.startsWith("plugin-")) {
      // Plugins focuses its heading; a plugin section focuses its frame title, which is the surface's heading.
      window.setTimeout(() => {
        const section = document.getElementById(sectionElementId(requestedSection));
        const target = requestedSection === "plugins" ? document.getElementById("settings-plugins-title") : section?.querySelector<HTMLElement>("[data-plugin-frame-title]");
        target?.focus({ preventScroll: true });
      }, 0);
    }
    onRequestedSectionConsumed?.();
  }, [onRequestedSectionConsumed, requestedSection, selectSection, nativeUpdateHost, mode, updateDistribution, connectedAppsVisible, sessionScopeId, browserHost, connectedAppsDistributionAllowed, hostedCapability?.scope, capabilityScope]);

  useEffect(() => {
    const root = settingsContentRef.current;
    if (!root) return;
    const updateActiveSection = () => {
      if (pendingSectionRef.current) return;
      if (root.scrollHeight <= root.clientHeight) return;
      const atBottom = root.scrollHeight > root.clientHeight &&
        root.scrollTop + root.clientHeight >= root.scrollHeight - 1;
      if (atBottom) return setActiveSection(sections.at(-1)?.id ?? "server");
      const rootTop = root.getBoundingClientRect().top;
      const visible = sections.reduce<string>((current, section) => {
        const element = document.getElementById(sectionElementId(section.id));
        return element && element.getBoundingClientRect().top <= rootTop + 24
          ? section.id
          : current;
      }, sections[0]?.id ?? "server");
      setActiveSection(visible);
    };
    const onScroll = () => {
      if (scrollEndTimer.current) window.clearTimeout(scrollEndTimer.current);
      scrollEndTimer.current = window.setTimeout(() => {
        pendingSectionRef.current = null;
      }, 100);
      updateActiveSection();
    };
    root.addEventListener("scroll", onScroll, { passive: true });
    updateActiveSection();
    return () => {
      root.removeEventListener("scroll", onScroll);
      if (scrollEndTimer.current) window.clearTimeout(scrollEndTimer.current);
    };
  }, [sectionIds]);

  return (
    <section id="settings-view" aria-label="Settings" role="region">
      <h1 className="visually-hidden">Settings</h1>
      <div id="settings-layout">
      <nav id="settings-navigation" aria-label="Settings categories">
        <label className="settings-category-selector">
          <span className="visually-hidden">Settings category</span>
          <select value={activeSection} onChange={(event) => selectSection(event.target.value)}>
            {sectionOptions(sections)}
          </select>
        </label>
        <div id="settings-category-links" className="settings-category-links">
          {sections.map((section) => (
            <a key={section.id} href={`#${sectionElementId(section.id)}`} className={section.pluginId ? "settings-category-sublink" : undefined} data-plugin-settings-link={section.pluginId} aria-current={activeSection === section.id ? "location" : undefined} onClick={(event) => { event.preventDefault(); selectSection(section.id); }}>
              {section.label}
            </a>
          ))}
        </div>
      </nav>
      <div id="settings-content" ref={settingsContentRef}>
      <section id="settings-server" className="settings-card" data-settings-section="server">
        <h2>Server</h2>
        <p id="settings-connection-summary" className="settings-connection-summary"><span className="settings-badge">{connectionLabel}</span><span>{configuredOrigin || "No server configured"}</span></p>
        <McpConnectHelp sessionKey={sessionScopeId ?? "unavailable"} browserHost={browserHost} />
        {browserHost ? <p className="settings-note">This browser host uses its fixed server.</p> : mode === "self-hosted" ? <details className="settings-disclosure" id="settings-server-editor">
          <summary>Change server</summary>
          <div className="settings-control-row">
            <label>Server URL<input id="settings-server-url-input" aria-label="Server URL" value={origin} onChange={(event) => onOrigin(event.target.value)} placeholder="https://server.example" disabled={Boolean(pendingAction)} /></label>
            <button id="settings-server-configure" type="button" className="primary-button" disabled={Boolean(pendingAction)} aria-busy={actionPending("origin") || undefined} onClick={() => void runAction("origin")}>Configure server</button>
          </div>
        </details> : null}
        {actionAlert("origin")}
      </section>
      <section id="settings-sync" className="settings-card" data-settings-section="sync">
        <h2>Sync encryption</h2>
        <div className="settings-action-row">
          <div className="settings-action-row-copy">
            <p id="settings-sync-state" className="settings-sync-state">
              {encryption === "unlocked" ? (
                <LockOpen size={14} aria-hidden />
              ) : (
                <Lock size={14} aria-hidden />
              )}
              {syncText}
            </p>
            {browserHost && encryption === "mismatch" && <p id="settings-sync-key-changed-note" className="settings-note">Your vault's key was changed on another device. Unlock to read new messages.</p>}
          </div>
          {(canUnlock || canRevealVaultSecret || (encryption === "unlocked" && Boolean(onLock))) && (
            <div className="settings-action-row-actions">
              {canUnlock && (
                <button
                  id={browserHost ? "settings-sync-unlock" : undefined}
                  data-action="unlock-sync"
                  className="secondary-button"
                  disabled={Boolean(pendingAction)} aria-busy={actionPending("unlock") || undefined}
                  onClick={() => void runAction("unlock")}
                >
                  {browserHost ? "Unlock sync" : "Unlock sync natively"}
                </button>
              )}
              {canRevealVaultSecret && (
                <button id="settings-reveal-vault-secret" className="secondary-button" disabled={Boolean(pendingAction)} onClick={async () => {
                  setRevealError(null);
                  try { await bridge.reveal_vault_secret(); }
                  catch (error) { setRevealError(errorCode(error) === "vault-secret-unavailable" ? peppyCopy.settings_vault_phrase_missing : FALLBACK_ERROR); }
                }}>{peppyCopy.settings_show_vault_phrase}</button>
              )}
              {encryption === "unlocked" && onLock && (
                <button id="browser-lock-all-tabs" className="secondary-button" onClick={() => void onLock()}>
                  Lock now
                </button>
              )}
            </div>
          )}
        </div>
        {actionAlert("unlock")}
        {revealError && <p id="settings-reveal-vault-secret-error" className="settings-error" role="alert">{revealError}</p>}
      </section>
      <DevicesSettings key={`${sessionScopeId ?? "none"}:${encryption}`} serverOffline={serverOffline} accountReadOnly={accountReadOnly} browserHost={browserHost} sessionKey={sessionScopeId ?? "unavailable"} unlocked={encryption === "unlocked"} ownerPromotionSupported={ownerPromotionSupported} localOwnerMetadataPending={localOwnerMetadataPending} onOwnerPromoted={onOwnerPromoted} onAddDevice={onAddDevice} onOpenConnectedApps={openConnectedApps} />
      <NotificationSettings
        notifications={notifications}
        filters={filters}
        sources={sources}
        preferences={preferences}
        onPreferences={onPreferences}
        onMute={onMute}
        onPermission={onPermission}
        onOpenSettings={onOpenSettings}
        headsSupported={headsSupported}
        locked={encryption !== "unlocked" || Boolean(appLock?.locked)}
        writesPaused={writesPaused}
        pauseNoticeVisible={pauseNoticeVisible}
        soundSettings={!browserHost && bridge.get_notification_sound && bridge.set_notification_sound
          ? { load: bridge.get_notification_sound, save: bridge.set_notification_sound } : undefined}
        persistenceSettings={persistenceSettings}
        quickReplySettings={!browserHost ? quickReplySettings : undefined}
      />
      <ReactionSettings show={showReactions} onShow={onShowReactions} />
      <section id="settings-theme" className="settings-card" data-settings-section="theme">
        <h2>Appearance</h2>
        <p>Choose how Peppy follows your system appearance.</p>
        <div id="settings-accent-color-row" className="settings-control-row settings-theme-row">
          <div className="settings-field">
            <label htmlFor="settings-theme-select">Theme</label>
            <select
              id="settings-theme-select"
              value={theme}
              onChange={(event) => onTheme(event.target.value as Theme)}
            >
              <option value="system">{peppyCopy.settings_appearance_theme_system}</option>
              <option value="light">{peppyCopy.settings_appearance_theme_light}</option>
              <option value="dark">{peppyCopy.settings_appearance_theme_dark}</option>
            </select>
          </div>
          <div className="settings-field">
            <label htmlFor="settings-accent-color-trigger">Accent color</label>
            <TonePicker id="settings-accent-color" variant="field" seed="accent" value={accentColor ?? undefined} automaticIndex={CORAL_ACCENT_INDEX} label="Accent color" defaultLabel="Default (Coral)" swatchColor={accentSwatchColor} describedBy={accentError ? "settings-accent-color-error" : undefined} onSelect={onAccentColor} />
          </div>
          {accentError && <p id="settings-accent-color-error" className="settings-error" role="alert">{accentError}</p>}
        </div>
        <div className="settings-subsection">
          <h3>{peppyCopy.settings_appearance_window}</h3>
          <fieldset id="settings-navigation-position" className="settings-option-cards" aria-describedby="settings-navigation-position-hint">
            <legend>Navigation position</legend>
            <p id="settings-navigation-position-hint" className="settings-field-hint">Choose where the navigation buttons appear.</p>
            <div id="settings-navigation-position-options" className="settings-option-card-list">
              <label data-option="side-rail">
                <input
                  type="radio"
                  name="navigation-position"
                  value="side-rail"
                  checked={navigationPosition === "side-rail"}
                  onChange={() => onNavigationPosition("side-rail")}
                />
                <span>Side rail</span>
              </label>
              <label data-option="title-bar">
                <input
                  type="radio"
                  name="navigation-position"
                  value="title-bar"
                  checked={navigationPosition === "title-bar"}
                  onChange={() => onNavigationPosition("title-bar")}
                />
                <span>Title bar</span>
              </label>
            </div>
          </fieldset>
          {!browserHost && <fieldset id="settings-popout-mode" className="settings-option-cards" aria-describedby="settings-popout-mode-hint">
            <legend>Pop-out button opens</legend>
            <p id="settings-popout-mode-hint" className="settings-field-hint">Applies to the pop-out button in the conversation header and in the conversation list.</p>
            <div id="settings-popout-mode-options" className="settings-option-card-list">
              <label data-option="chat-bubble">
                <input
                  type="radio"
                  name="popout-mode"
                  value="bubble"
                  checked={popoutMode === "bubble"}
                  aria-labelledby="settings-popout-mode-bubble-title"
                  aria-describedby="settings-popout-mode-bubble-description"
                  onChange={() => onPopoutMode("bubble")}
                />
                <span id="settings-popout-mode-bubble-title">Chat bubble</span>
                <span id="settings-popout-mode-bubble-description">Floating bubble that stays on top and expands into the conversation.</span>
              </label>
              <label data-option="window">
                <input
                  type="radio"
                  name="popout-mode"
                  value="window"
                  checked={popoutMode === "window"}
                  aria-labelledby="settings-popout-mode-window-title"
                  aria-describedby="settings-popout-mode-window-description"
                  onChange={() => onPopoutMode("window")}
                />
                <span id="settings-popout-mode-window-title">Window</span>
                <span id="settings-popout-mode-window-description">A normal conversation window without a bubble.</span>
              </label>
            </div>
          </fieldset>}
        </div>
        <div className="settings-subsection">
          <h3>{peppyCopy.settings_appearance_conversations}</h3>
          <div id="settings-compact-timestamps-group" className="settings-setting-group">
            <div id="settings-compact-timestamps-row" className="settings-control-row">
              <label htmlFor="settings-compact-timestamps">Group nearby messages</label>
              <span className="settings-switch">
                <input id="settings-compact-timestamps" type="checkbox" role="switch" checked={compactTimestamps} aria-checked={compactTimestamps} aria-describedby="settings-compact-timestamps-hint" onChange={(event) => onCompactTimestamps(event.target.checked)} />
                <span aria-hidden />
              </span>
            </div>
            <p id="settings-compact-timestamps-hint" className="settings-field-hint">Shows one time and one status for messages in a row from the same person, sent within an hour of each other.</p>
          </div>
          <fieldset id="settings-attachment-layout" className="settings-option-cards">
            <legend>Attached image layout</legend>
            <div id="settings-attachment-layout-options" className="settings-option-card-list">
              <label data-option="preview-tiles">
                <input type="radio" name="attachment-layout" value="tiles" checked={attachmentLayout === "tiles"} onChange={() => onAttachmentLayout("tiles")} />
                <span>Preview tiles</span>
              </label>
              <label data-option="compact-rows">
                <input type="radio" name="attachment-layout" value="rows" checked={attachmentLayout === "rows"} onChange={() => onAttachmentLayout("rows")} />
                <span>Compact rows</span>
              </label>
            </div>
          </fieldset>
          <div id="settings-group-sender-avatars-group" className="settings-setting-group">
            <div id="settings-group-sender-avatars-row" className="settings-control-row">
              <label htmlFor="settings-group-sender-avatars">Show sender avatars in group conversations</label>
              <span className="settings-switch">
                <input id="settings-group-sender-avatars" type="checkbox" role="switch" checked={groupSenderAvatars} aria-checked={groupSenderAvatars} aria-describedby="settings-group-sender-avatars-hint" onChange={(event) => onGroupSenderAvatars(event.target.checked)} />
                <span aria-hidden />
              </span>
            </div>
            <p id="settings-group-sender-avatars-hint" className="settings-field-hint">Shows a photo or initials beside the last message in each stretch from one person. Names always show.</p>
          </div>
        </div>
      </section>
      {desktop?.startupSupported && <section id="settings-startup" className="settings-card" data-settings-section="startup" data-startup-state={startupStatus?.state ?? (desktop.startAtLogin ? "on" : "off")}>
        <h2>Startup</h2>
        <div id="start-at-login-row" className="settings-control-row"><label htmlFor="start-at-login">{peppyCopy.startup_login_label}</label><span className="settings-switch"><input id="start-at-login" type="checkbox" role="switch" checked={startupStatus ? startupStatus.state === "on" || startupStatus.state === "approval_needed" : desktop.startAtLogin} aria-checked={startupStatus ? startupStatus.state === "on" || startupStatus.state === "approval_needed" : desktop.startAtLogin} disabled={savingStartup || startupStatus?.state === "unavailable"} onChange={async event => {
          setSavingStartup(true); setStartupError("");
          try { await onStartAtLogin(event.target.checked); await reloadStartupStatus(); }
          catch (error) { setStartupError(errorText(error)); }
          finally { setSavingStartup(false); }
        }} /><span aria-hidden /></span></div>
        <div className="settings-setting-group">
          <div id="startup-open-background-row" className="settings-control-row"><label htmlFor="startup-open-background">{peppyCopy.startup_background_label}</label><span className="settings-switch"><input id="startup-open-background" type="checkbox" role="switch" checked={startupStatus?.background ?? desktop.background} aria-checked={startupStatus?.background ?? desktop.background} disabled={savingStartup || !startupStatus || startupStatus.state === "off" || startupStatus.state === "unavailable" || noLinuxTray} aria-describedby="startup-open-background-hint" onChange={async event => {
            const background = event.target.checked;
            setSavingStartup(true); setStartupError("");
            try { await bridge.set_open_in_background(background); await reloadStartupStatus(); }
            catch (error) { setStartupError(errorText(error)); await reloadStartupStatus().catch(() => undefined); }
            finally { setSavingStartup(false); }
          }} /><span aria-hidden /></span></div>
          <p id="startup-open-background-hint" className="settings-field-hint">{startupBackgroundHint(platform, noLinuxTray, startupStatus?.state)}</p>
        </div>
        <p id="startup-status" role="status">{startupStatus?.state === "approval_needed" ? platform === "macos" ? peppyCopy.startup_approval_macos : peppyCopy.startup_approval_windows : startupStatus?.state === "unavailable" ? peppyCopy.startup_unavailable : ""}</p>
        {startupStatus?.state === "approval_needed" && platform === "macos" && <button id="startup-open-login-items" className="secondary-button" type="button" disabled={savingStartup} onClick={() => { setOpenLoginItemsError(false); void bridge.open_login_items().catch(() => setOpenLoginItemsError(true)); }}>{peppyCopy.startup_open_login_items_cta}</button>}
        {openLoginItemsError && <p id="startup-open-login-items-error" className="settings-error" role="alert">{peppyCopy.startup_open_login_items_failed}</p>}
        {startupError && <p className="settings-error" role="alert">{startupError}</p>}
      </section>}
      {showUpdates && <UpdatesSettings />}
      {!browserHost && <AppLockSettings status={appLock} onChange={onAppLock} />}
      {hasAccount && <section id="settings-account-billing" className="settings-card" data-settings-section="account-billing">
        <h2>Account &amp; billing</h2>
        {(browserHost || (purchaseOptions?.website && billingSummary && billingSummary.provider !== "apple" && billingSummary.provider !== "google_play")) && <p>{peppyCopy.account_billing_intro_website}</p>}
        {!browserHost && purchaseOptions?.appStore && billingSummary && (billingSummary.provider === "none" || billingSummary.provider === "apple") && <p>{peppyCopy.account_billing_intro_app_store}</p>}
        {billingSummary?.provider === "google_play" && billingSummary.manageableIn === "google_play" && <p id="account-billing-intro-google-play">{peppyCopy.account_billing_intro_google_play}</p>}
        {browserHost && accountUrl && <a id="settings-account-portal-link" className="link-button" href={accountUrl} target="_blank" rel="noopener noreferrer"><ExternalLink size={13} aria-hidden />{peppyCopy.account_portal_cta}<span className="visually-hidden"> (opens in a new tab)</span></a>}
        {browserHost ? <>
          <AttachmentStorageSettingsHost sessionScopeId={sessionScopeId} manageStorageUrl={accountUrl} />
          {hostedDeployment && <FeedbackSettings browserHost accountUrl={accountUrl} bridge={bridge} />}
        </> : <HostedAccountSettings sessionScopeId={sessionScopeId} onAccountDeleted={onAccountDeleted} onDeletionCanceled={onDeletionCanceled} />}
      </section>}
      {typingShare !== undefined && <RcsFeaturesSettings typingShare={{ enabled: typingShare, onChange: onTypingShare, error: typingShareError }} />}
      {connectedAppsVisible && <ConnectedAppsSettings sessionScopeId={sessionScopeId} configuredOrigin={configuredOrigin} hosted={mode === "hosted"} locked={pluginsLocked} serverOffline={serverOffline} accountReadOnly={accountReadOnly} onOpenDevices={() => selectSection("devices")} signinRequest={connectorSigninRequest} onSigninRequestHandled={onConnectorSigninRequestHandled} onStatus={mode === "hosted" ? updateHostedCapability : undefined} />}
      <PluginsSettings plugins={plugins} locked={pluginsLocked} pluginRequest={pluginRequestState} />
      {plugins.supported && !pluginsLocked && pluginsWithSettings(plugins.plugins).map((plugin) => (
        <PluginSettingsSection
          key={plugin.id}
          plugin={plugin}
          plugins={plugins}
          onRemove={(pluginId) => setPluginRequest((current) => ({ pluginId, mode: "remove", nonce: (current?.nonce ?? 0) + 1 }))}
        />
      ))}
      <AdvancedSettings sessionKey={sessionScopeId ?? "unavailable"} unlocked={encryption === "unlocked"} serverOffline={serverOffline} browserHost={browserHost} onOpenDevices={() => { selectSection("devices"); window.setTimeout(() => document.getElementById("mcp-custody-review")?.focus(), 0); }} />
      {diagnostics && <DiagnosticsSettings bridge={diagnostics} browserHost={browserHost} openExternalUrl={bridge.open_external_url} />}
      <PrivacySettings browserHost={browserHost} bridge={bridge} />
      </div>
      </div>
    </section>
  );
}
