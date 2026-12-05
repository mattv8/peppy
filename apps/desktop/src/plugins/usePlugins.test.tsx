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
});
