import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { bridge, type DesktopSnapshot } from "../bridge/bridge";
import { SettingsView, type RequestedSettingsSection, type SettingsAccountProps, type SettingsSyncProps } from "./SettingsView";
import type { PluginsApi } from "./PluginsSettings";

const distribution = vi.hoisted(() => ({ value: "direct" as "direct" | "app_store" | undefined }));
vi.mock("../updates/updates", async importOriginal => ({
  ...await importOriginal<typeof import("../updates/updates")>(),
  isTauriUpdateHost: () => true,
  useUpdateDistribution: () => distribution.value,
}));

const plugins = { supported: false, plugins: [] } as unknown as PluginsApi;

type SettingsOverrides = { sync?: Partial<SettingsSyncProps>; account?: Partial<SettingsAccountProps> };

async function renderSettings(requestedSection?: RequestedSettingsSection, overrides: SettingsOverrides = {}) {
  const snapshot: DesktopSnapshot = await bridge.load_state();
  const onRequestedSectionConsumed = vi.fn();
  const syncBase: SettingsSyncProps = {
    mode: "self-hosted",
    configuredOrigin: "https://peppy.rivera.home",
    origin: "https://peppy.rivera.home",
    onOrigin: vi.fn(),
    onAction: vi.fn(),
    encryption: "unlocked",
    canUnlock: false,
    writesPaused: false,
    pauseNoticeVisible: false,
  };
  const accountBase: SettingsAccountProps = {
    onOpenAccount: vi.fn(),
    onAccountDeleted: vi.fn(),
    onDeletionCanceled: vi.fn(),
  };
  const settings = (current: SettingsOverrides) => (
    <SettingsView
      syncProps={{ ...syncBase, ...current.sync }}
      accountProps={{ ...accountBase, ...current.account }}
      deviceProps={{ onStartAtLogin: vi.fn(), appLock: null, onAppLock: vi.fn(), onTypingShare: vi.fn() }}
      appearanceProps={{
        theme: "system",
        onTheme: vi.fn(),
        accentColor: null,
        onAccentColor: vi.fn(),
        navigationPosition: "side-rail",
        onNavigationPosition: vi.fn(),
        popoutMode: "bubble",
        onPopoutMode: vi.fn(),
        compactTimestamps: false,
        onCompactTimestamps: vi.fn(),
        attachmentLayout: "tiles",
        onAttachmentLayout: vi.fn(),
        groupSenderAvatars: false,
        onGroupSenderAvatars: vi.fn(),
        showReactions: true,
        onShowReactions: vi.fn(),
      }}
      notificationProps={{
        notifications: snapshot.notifications,
        filters: snapshot.appFilters,
        sources: snapshot.gateways,
        preferences: snapshot.notificationPreferences,
        onPreferences: vi.fn(),
        onMute: vi.fn(),
        onPermission: vi.fn(),
        onOpenSettings: vi.fn(),
        headsSupported: false,
      }}
      pluginProps={{ plugins }}
      mcpProps={{}}
      requestedSection={requestedSection}
      onRequestedSectionConsumed={onRequestedSectionConsumed}
    />
  );
  let current = overrides;
  const view = render(settings(current));
  return {
    ...view,
    onRequestedSectionConsumed,
    rerenderSettings: (next: SettingsOverrides = {}) => {
      current = { sync: { ...current.sync, ...next.sync }, account: { ...current.account, ...next.account } };
      view.rerender(settings(current));
    },
  };
}

it("renders the browser account portal as a link button", async () => {
  const { container } = await renderSettings(undefined, {
    sync: { browserHost: true },
    account: { accountUrl: "https://peppy.pro/account" },
  });
  expect(container.querySelector("#settings-account-portal-link")?.classList.contains("link-button")).toBe(true);
});

it("labels the vault phrase reveal action", async () => {
  const { container, getByRole } = await renderSettings(undefined, { sync: { canRevealVaultSecret: true } });
  expect(container.querySelector("#settings-reveal-vault-secret")).toBe(getByRole("button", { name: "Show Vault key phrase" }));
});

beforeEach(() => {
  distribution.value = "direct";
  vi.useFakeTimers();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  Reflect.deleteProperty(HTMLElement.prototype, "scrollTo");
});

describe("SettingsView requested section: connected apps", () => {
  it("keeps the revoke result and navigation consistent after a late status reply", async () => {
    const ready = { available: true, workerReachable: true, enabled: true, networks: [], status: "ready" as const, waitingDevices: [], registered: true };
    const status = vi.spyOn(bridge, "connectors_status").mockResolvedValue(ready);
    vi.spyOn(bridge, "list_devices").mockResolvedValue({ currentDeviceId: "owner", devices: [{ id: "owner", name: "Mac", kind: "desktop", role: "owner", revoked: false }] } as never);
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue({ accounts: [] });
    vi.spyOn(bridge, "connector_disable").mockResolvedValue({ ...ready, available: false, enabled: false });
    const { container } = await renderSettings(undefined, { sync: { mode: "hosted" }, account: { sessionScopeId: "session" } });
    await act(async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); });
    let resolveOld!: (value: typeof ready) => void;
    status.mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; }));
    fireEvent.click(container.querySelector("#connected-apps-refresh")!);
    fireEvent.click(container.querySelector("#connected-apps-disable")!);
    fireEvent.click(document.getElementById("connected-apps-disable-confirm-button")!);
    await act(async () => { await Promise.resolve(); });
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeInTheDocument();
    expect(container.querySelector("#connected-apps-notice")).toHaveTextContent(/provider cleanup may still be pending/i);
    await act(async () => { resolveOld(ready); });
    expect(container.querySelector("#connected-apps-disable")).toBeNull();
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeInTheDocument();
  });
  it("waits through an unknown probe and retries after reconnect before consuming a deep link", async () => {
    const status = { available: true, workerReachable: true, enabled: false, networks: [], status: "ready" as const, waitingDevices: [], registered: false };
    const probe = vi.spyOn(bridge, "connectors_status").mockRejectedValue(new Error("offline"));
    const { container, onRequestedSectionConsumed, rerenderSettings } = await renderSettings("connected-apps", { sync: { mode: "hosted", serverOffline: true }, account: { sessionScopeId: "session" } });
    await act(async () => { await Promise.resolve(); });
    expect(onRequestedSectionConsumed).not.toHaveBeenCalled();
    probe.mockResolvedValue(status);
    rerenderSettings({ sync: { serverOffline: false } });
    await act(async () => { await Promise.resolve(); vi.runOnlyPendingTimers(); });
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeInTheDocument();
    expect(onRequestedSectionConsumed).toHaveBeenCalledTimes(1);
  });
  it("shows hosted navigation for an existing enrollment when capability is unavailable", async () => {
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ available: false, workerReachable: false, enabled: true, networks: [], status: "paused", waitingDevices: [], registered: true });
    const { container } = await renderSettings(undefined, { sync: { mode: "hosted" }, account: { sessionScopeId: "lapsed", accountReadOnly: true } });
    await act(async () => { await Promise.resolve(); });
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeInTheDocument();
  });
  it("only shows hosted navigation for the current session's advertised capability", async () => {
    let resolveOld!: (value: Awaited<ReturnType<NonNullable<typeof bridge.connectors_status>>>) => void;
    const status = { available: true, workerReachable: true, enabled: false, networks: [], status: "ready" as const, waitingDevices: [], registered: false };
    vi.spyOn(bridge, "connectors_status")
      .mockResolvedValueOnce({ ...status, available: false })
      .mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; }))
      .mockResolvedValue({ ...status, available: false });
    const { container, rerenderSettings } = await renderSettings(undefined, { sync: { mode: "hosted" }, account: { sessionScopeId: "old" } });
    rerenderSettings({ account: { sessionScopeId: "new" } });
    await act(async () => { resolveOld(status); });
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeNull();
  });

  it("retains hosted navigation after a transient status failure", async () => {
    const status = vi.spyOn(bridge, "connectors_status")
      .mockResolvedValue({ available: true, workerReachable: true, enabled: false, networks: [], status: "ready", waitingDevices: [], registered: false });
    const { container } = await renderSettings(undefined, { sync: { mode: "hosted" }, account: { sessionScopeId: "session" } });
    await act(async () => { await Promise.resolve(); });
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeInTheDocument();
    status.mockRejectedValue(new Error("offline"));
    await act(async () => { fireEvent.focus(window); });
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeInTheDocument();
  });
  it.each(["app_store", undefined] as const)("hides connected apps for distribution %s", async value => {
    distribution.value = value;
    const { container } = await renderSettings("connected-apps");
    await act(async () => { vi.runOnlyPendingTimers(); });
    expect(container.querySelector("#settings-connected-apps")).toBeNull();
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toBeNull();
    expect(container.querySelector('#settings-navigation a[href="#settings-server"]')).toHaveAttribute("aria-current", "location");
  });
  it("waits for a direct distribution before selecting and consuming the request", async () => {
    distribution.value = undefined;
    const { container, onRequestedSectionConsumed, rerenderSettings } = await renderSettings("connected-apps");
    expect(container.querySelector("#settings-connected-apps")).toBeNull();
    expect(onRequestedSectionConsumed).not.toHaveBeenCalled();

    distribution.value = "direct";
    rerenderSettings();
    await act(async () => { vi.runOnlyPendingTimers(); });
    expect(container.querySelector('#settings-navigation a[href="#settings-connected-apps"]')).toHaveAttribute("aria-current", "location");
    expect(onRequestedSectionConsumed).toHaveBeenCalledTimes(1);
  });
  it("falls back to Server when a pending distribution resolves to App Store", async () => {
    distribution.value = undefined;
    const { container, onRequestedSectionConsumed, rerenderSettings } = await renderSettings("connected-apps");
    expect(onRequestedSectionConsumed).not.toHaveBeenCalled();
    distribution.value = "app_store";
    rerenderSettings();
    expect(container.querySelector("#settings-connected-apps")).toBeNull();
    expect(container.querySelector('#settings-navigation a[href="#settings-server"]')).toHaveAttribute("aria-current", "location");
    expect(onRequestedSectionConsumed).toHaveBeenCalledTimes(1);
  });
  it("scrolls to and focuses the Connected apps card when a request names it", async () => {
    // jsdom has no element scrolling; the settings column calls it when a section is requested.
    const scrollTo = vi.fn();
    Object.defineProperty(HTMLElement.prototype, "scrollTo", { configurable: true, value: scrollTo });
    const { container, onRequestedSectionConsumed } = await renderSettings("connected-apps");

    await act(async () => { vi.runOnlyPendingTimers(); });

    const card = container.querySelector("#settings-connected-apps");
    expect(card).toBeInTheDocument();
    expect(scrollTo).toHaveBeenCalled();
    expect(document.getElementById("settings-connected-apps-title")).toHaveFocus();
    expect(onRequestedSectionConsumed).toHaveBeenCalled();
  });
});
