import "@testing-library/jest-dom/vitest";
import { act, cleanup, render } from "@testing-library/react";
import { cloneElement } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { bridge, type DesktopSnapshot } from "../bridge/bridge";
import { SettingsView, type RequestedSettingsSection } from "./SettingsView";
import type { PluginsApi } from "./PluginsSettings";

const distribution = vi.hoisted(() => ({ value: "direct" as "direct" | "app_store" | undefined }));
vi.mock("../updates/updates", async importOriginal => ({
  ...await importOriginal<typeof import("../updates/updates")>(),
  isTauriUpdateHost: () => true,
  useUpdateDistribution: () => distribution.value,
}));

const plugins = { supported: false, plugins: [] } as unknown as PluginsApi;

async function renderSettings(requestedSection?: RequestedSettingsSection) {
  const snapshot: DesktopSnapshot = await bridge.load_state();
  const onRequestedSectionConsumed = vi.fn();
  const element = (
    <SettingsView
      plugins={plugins}
      mode="self-hosted"
      configuredOrigin="https://peppy.rivera.home"
      origin="https://peppy.rivera.home"
      onOrigin={vi.fn()}
      onAction={vi.fn()}
      onOpenAccount={vi.fn()}
      encryption="unlocked"
      canUnlock={false}
      theme="system"
      onTheme={vi.fn()}
      accentColor={null}
      onAccentColor={vi.fn()}
      navigationPosition="side-rail"
      onNavigationPosition={vi.fn()}
      popoutMode="bubble"
      onPopoutMode={vi.fn()}
      compactTimestamps={false}
      onCompactTimestamps={vi.fn()}
      attachmentLayout="tiles"
      onAttachmentLayout={vi.fn()}
      groupSenderAvatars={false}
      onGroupSenderAvatars={vi.fn()}
      showReactions={true}
      onShowReactions={vi.fn()}
      onStartAtLogin={vi.fn()}
      notifications={snapshot.notifications}
      filters={snapshot.appFilters}
      sources={snapshot.gateways}
      preferences={snapshot.notificationPreferences}
      onPreferences={vi.fn()}
      onMute={vi.fn()}
      onPermission={vi.fn()}
      onOpenSettings={vi.fn()}
      headsSupported={false}
      writesPaused={false}
      pauseNoticeVisible={false}
      appLock={null}
      onAppLock={vi.fn()}
      onTypingShare={vi.fn()}
      onAccountDeleted={vi.fn()}
      onDeletionCanceled={vi.fn()}
      requestedSection={requestedSection}
      onRequestedSectionConsumed={onRequestedSectionConsumed}
    />
  );
  const view = render(element);
  return { ...view, onRequestedSectionConsumed, rerenderSettings: () => view.rerender(cloneElement(element)) };
}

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
