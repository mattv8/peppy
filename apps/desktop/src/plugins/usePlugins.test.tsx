import "@testing-library/jest-dom/vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PluginSummary } from "@peppy/generated/plugins";
import type { PluginBridge } from "./pluginStore";
import { usePlugins } from "./usePlugins";

/** The store reads the desktop bridge at each call; tests swap what it returns. */
const host = vi.hoisted(() => ({ bridge: {} as Record<string, unknown> }));
vi.mock("../bridge/bridge", () => ({
  get bridge() {
    return host.bridge;
  },
}));

const useBridge = (bridge: PluginBridge) => {
  host.bridge = bridge;
};

afterEach(() => {
  cleanup();
  host.bridge = {};
});

const summary = (id: string): PluginSummary => ({
  id,
  name: `Plugin ${id}`,
  version: "1.0.0",
  state: "enabled",
  permissions: [],
  origins: [],
  contributes: {},
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "b".repeat(64),
  source: { kind: "file" },
});

describe("usePlugins", () => {
  it("loads the plugin list from the bridge", async () => {
    useBridge({ plugins_list: vi.fn(async () => [summary("a.one")]) });
    const { result } = renderHook(() => usePlugins({ sessionKey: "session-1" }));
    await waitFor(() => expect(result.current.plugins.map(plugin => plugin.id)).toEqual(["a.one"]));
    expect(result.current.supported).toBe(true);
  });

  it("hides everything on a host without plugin methods and never calls them", async () => {
    useBridge({});
    const { result } = renderHook(() => usePlugins());
    expect(result.current.supported).toBe(false);
    expect(result.current.plugins).toEqual([]);
    await act(async () => {
      await result.current.refresh();
    });
    expect(result.current.plugins).toEqual([]);
  });

  it("reloads the list on a session change and discards the old session's list", async () => {
    let account = "first";
    useBridge({ plugins_list: vi.fn(async () => [summary(account === "first" ? "first.plugin" : "second.plugin")]) });
    const { result, rerender } = renderHook(({ sessionKey }) => usePlugins({ sessionKey }), {
      initialProps: { sessionKey: "session-a" },
    });
    await waitFor(() => expect(result.current.plugins.map(plugin => plugin.id)).toEqual(["first.plugin"]));
    account = "second";
    rerender({ sessionKey: "session-b" });
    await waitFor(() => expect(result.current.plugins.map(plugin => plugin.id)).toEqual(["second.plugin"]));
  });

  it("does not list plugins before a session exists", async () => {
    const plugins_list = vi.fn(async () => [summary("a.one")]);
    useBridge({ plugins_list });
    const { result } = renderHook(() => usePlugins());
    await act(async () => {
      await Promise.resolve();
    });
    expect(plugins_list).not.toHaveBeenCalled();
    expect(result.current.plugins).toEqual([]);
  });

  it("exposes the bridge actions as stable functions", async () => {
    useBridge({ plugins_list: async () => [], plugin_pick_package: vi.fn(async () => null) });
    const { result, rerender } = renderHook(() => usePlugins());
    const first = result.current.pick;
    rerender();
    expect(result.current.pick).toBe(first);
    await expect(result.current.pick("folder")).resolves.toBeNull();
  });

  it("hides the link and update actions on a host without them", () => {
    useBridge({ plugins_list: async () => [] });
    const { result } = renderHook(() => usePlugins({ sessionKey: "session-1" }));
    expect(result.current.resolveLink).toBeUndefined();
    expect(result.current.fetchUpdate).toBeUndefined();
    expect(result.current.checkUpdates).toBeUndefined();
    expect(result.current.setUpdateChecks).toBeUndefined();
  });

  it("exposes the link and update actions when the host has them", () => {
    useBridge({ plugins_list: async () => [], plugin_resolve_link: vi.fn(async () => null), plugin_fetch_update: vi.fn(async () => null), plugin_check_updates: vi.fn(), plugin_set_update_checks: vi.fn() });
    const { result } = renderHook(() => usePlugins({ sessionKey: "session-1" }));
    expect(result.current.resolveLink).toEqual(expect.any(Function));
    expect(result.current.fetchUpdate).toEqual(expect.any(Function));
    expect(result.current.checkUpdates).toEqual(expect.any(Function));
    expect(result.current.setUpdateChecks).toEqual(expect.any(Function));
  });

  it("refreshes the list when the plugins-changed event fires, and unsubscribes on unmount", async () => {
    let fire: () => void = () => undefined;
    const unsubscribe = vi.fn();
    const plugins_list = vi.fn(async () => [summary("a.one")]);
    useBridge({
      plugins_list,
      subscribe_plugins_changed: listener => {
        fire = listener;
        return unsubscribe;
      },
    });
    const { result, unmount } = renderHook(() => usePlugins({ sessionKey: "session-1" }));
    await waitFor(() => expect(result.current.plugins.map(plugin => plugin.id)).toEqual(["a.one"]));
    const callsBefore = plugins_list.mock.calls.length;
    act(() => fire());
    await waitFor(() => expect(plugins_list.mock.calls.length).toBe(callsBefore + 1));
    unmount();
    expect(unsubscribe).toHaveBeenCalledTimes(1);
  });

  it("does not subscribe to plugin changes before a session exists", () => {
    const subscribe_plugins_changed = vi.fn(() => () => undefined);
    useBridge({ plugins_list: async () => [], subscribe_plugins_changed });
    renderHook(() => usePlugins());
    expect(subscribe_plugins_changed).not.toHaveBeenCalled();
  });
});
