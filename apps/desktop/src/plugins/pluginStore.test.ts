import { describe, expect, it, vi } from "vitest";
import type { PluginActionRequest, PluginSummary, PluginSurfaceRequest } from "@peppy/generated/plugins";
import { createPluginStore, type PluginBridge } from "./pluginStore";

const summary = (id: string, overrides: Partial<PluginSummary> = {}): PluginSummary => ({
  id,
  name: `Plugin ${id}`,
  version: "1.0.0",
  state: "enabled",
  permissions: [],
  origins: [],
  contributes: {},
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "a".repeat(64),
  ...overrides,
});

const deferred = <T,>() => {
  let resolve: (value: T) => void = () => undefined;
  let reject: (reason: unknown) => void = () => undefined;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
};

describe("createPluginStore", () => {
  it("reports unsupported hosts with an empty list and makes no calls", async () => {
    const store = createPluginStore(() => ({}));
    expect(store.getState().supported).toBe(false);
    await expect(store.refresh()).resolves.toEqual([]);
    expect(store.getState()).toMatchObject({ supported: false, plugins: [] });
  });

  it("marks the host unsupported when the list call reports the unsupported code", async () => {
    const bridge: PluginBridge = { plugins_list: vi.fn(async () => Promise.reject(Object.assign(new Error("no"), { code: "unsupported" }))) };
    const store = createPluginStore(() => bridge);
    await store.refresh();
    expect(store.getState()).toMatchObject({ supported: false, loadFailed: false, plugins: [] });
  });

  it("loads the list and keeps a failed load distinct from an empty one", async () => {
    const plugins_list = vi.fn<() => Promise<PluginSummary[]>>().mockResolvedValueOnce([summary("a.one")]).mockRejectedValueOnce(Object.assign(new Error("boom"), { code: "unavailable" }));
    const store = createPluginStore(() => ({ plugins_list }));
    await store.refresh();
    expect(store.getState()).toMatchObject({ supported: true, loading: false, loadFailed: false, plugins: [expect.objectContaining({ id: "a.one" })] });
    await store.refresh();
    expect(store.getState()).toMatchObject({ loadFailed: true, plugins: [expect.objectContaining({ id: "a.one" })] });
  });

  it("drops results that arrive after the session changed", async () => {
    const list = deferred<PluginSummary[]>();
    const store = createPluginStore(() => ({ plugins_list: () => list.promise }));
    const pending = store.refresh();
    store.invalidate();
    list.resolve([summary("old.account")]);
    await pending;
    expect(store.getState().plugins).toEqual([]);
  });

  it("returns a stale outcome for a render that finished after the session changed", async () => {
    const render = deferred<{ status: "ok"; tree: { version: 1; root: { type: "divider" } } }>();
    const store = createPluginStore(() => ({ plugin_render: () => render.promise }));
    const pending = store.render({ pluginId: "a.one", surface: { kind: "view", id: "inbox" } });
    store.invalidate();
    render.resolve({ status: "ok", tree: { version: 1, root: { type: "divider" } } });
    await expect(pending).resolves.toEqual({ status: "stale" });
  });

  it("returns the render result when no session change happened", async () => {
    const result = { status: "stopped" as const, reason: "timeout" as const };
    const store = createPluginStore(() => ({ plugin_render: vi.fn(async () => result) }));
    await expect(store.render({ pluginId: "a.one", surface: { kind: "view", id: "inbox" } })).resolves.toEqual(result);
  });

  it("turns a rejected render into an error without the raw message", async () => {
    const store = createPluginStore(() => ({ plugin_render: async () => Promise.reject(Object.assign(new Error("/Users/secret/path"), { code: "handler_threw" })) }));
    await expect(store.render({ pluginId: "a.one", surface: { kind: "view", id: "inbox" } })).resolves.toEqual({ status: "error", code: "handler_threw", message: "" });
  });

  it("maps an unknown error code to unavailable", async () => {
    const store = createPluginStore(() => ({ plugin_action: async () => Promise.reject(Object.assign(new Error("x"), { code: "something_else" })) }));
    await expect(store.action({ pluginId: "a.one", surface: { kind: "view", id: "inbox" } })).resolves.toEqual({ status: "error", code: "unavailable", message: "" });
  });

  it("updates the list after install, enable and reload, and removes on remove", async () => {
    const bridge: PluginBridge = {
      plugins_list: async () => [summary("a.one")],
      plugin_install: vi.fn(async () => summary("b.two")),
      plugin_set_enabled: vi.fn(async (id: string, enabled: boolean) => summary(id, { state: enabled ? "enabled" : "disabled" })),
      plugin_reload: vi.fn(async (id: string) => summary(id, { state: "enabled" })),
      plugin_remove: vi.fn(async () => undefined),
    };
    const store = createPluginStore(() => bridge);
    await store.refresh();
    await store.install("preview-1");
    expect(store.getState().plugins.map(plugin => plugin.id)).toEqual(["a.one", "b.two"]);
    await store.setEnabled("a.one", false);
    expect(store.getState().plugins.find(plugin => plugin.id === "a.one")?.state).toBe("disabled");
    await store.reload("a.one");
    await store.remove("b.two");
    expect(store.getState().plugins.map(plugin => plugin.id)).toEqual(["a.one"]);
    expect(bridge.plugin_install).toHaveBeenCalledWith("preview-1");
    expect(bridge.plugin_remove).toHaveBeenCalledWith("b.two");
  });

  it("replaces an installed plugin in place and keeps the list order", async () => {
    const store = createPluginStore(() => ({
      plugins_list: vi.fn(async () => [summary("a.one"), summary("b.two"), summary("c.three")]),
      plugin_install: vi.fn(async () => summary("b.two", { version: "2.0.0" })),
    }));
    await store.refresh();
    await store.install("preview-1");
    expect(store.getState().plugins.map(plugin => [plugin.id, plugin.version])).toEqual([["a.one", "1.0.0"], ["b.two", "2.0.0"], ["c.three", "1.0.0"]]);
  });

  it("does not apply an install that finished after the session changed", async () => {
    const install = deferred<PluginSummary>();
    const store = createPluginStore(() => ({ plugin_install: () => install.promise }));
    const pending = store.install("preview-1");
    store.invalidate();
    install.resolve(summary("late.one"));
    await expect(pending).rejects.toMatchObject({ code: "stale" });
    expect(store.getState().plugins).toEqual([]);
  });

  it("rejects a picker result that arrives after the session changed, instead of returning it", async () => {
    const picker = deferred<{ previewId: string } | null>();
    const store = createPluginStore(() => ({ plugin_pick_package: () => picker.promise as never }));
    const pending = store.pick("zip");
    store.invalidate();
    picker.resolve({ previewId: "old-session" });
    await expect(pending).rejects.toMatchObject({ code: "stale" });
  });

  it("rejects a reload or enable that finished after the session changed, and publishes nothing", async () => {
    const reload = deferred<PluginSummary>();
    const store = createPluginStore(() => ({ plugin_reload: () => reload.promise }));
    const pending = store.reload("a.one");
    store.invalidate();
    reload.resolve(summary("a.one", { state: "stopped" }));
    await expect(pending).rejects.toMatchObject({ code: "stale" });
    expect(store.getState().plugins).toEqual([]);
  });

  it("does not remove from the list when a removal finished after the session changed", async () => {
    const remove = deferred<void>();
    const store = createPluginStore(() => ({ plugins_list: async () => [summary("a.one")], plugin_remove: () => remove.promise }));
    await store.refresh();
    const pending = store.remove("a.one");
    store.invalidate();
    remove.resolve();
    await expect(pending).rejects.toMatchObject({ code: "stale" });
  });

  it("rejects install, pick and setEnabled on a host without them", async () => {
    const store = createPluginStore(() => ({}));
    await expect(store.install("p")).rejects.toMatchObject({ code: "unsupported" });
    await expect(store.pick("folder")).rejects.toMatchObject({ code: "unsupported" });
    await expect(store.setEnabled("a.one", true)).rejects.toMatchObject({ code: "unsupported" });
  });

  it("passes the picker result through, including cancel", async () => {
    const plugin_pick_package = vi.fn(async () => null);
    const store = createPluginStore(() => ({ plugin_pick_package }));
    await expect(store.pick("zip")).resolves.toBeNull();
    expect(plugin_pick_package).toHaveBeenCalledWith("zip");
  });

  it("notifies subscribers when the state changes", async () => {
    const store = createPluginStore(() => ({ plugins_list: async () => [summary("a.one")] }));
    const listener = vi.fn();
    const unsubscribe = store.subscribe(listener);
    await store.refresh();
    expect(listener).toHaveBeenCalled();
    unsubscribe();
  });
});

describe("createPluginStore request context", () => {
  it("sends the renderer's locale and theme with every render and action call", async () => {
    vi.stubGlobal("navigator", { language: "de-DE" });
    document.documentElement.classList.add("theme-dark");
    const plugin_render = vi.fn(async (_request: PluginSurfaceRequest) => ({ status: "stopped" as const, reason: "timeout" as const }));
    const plugin_action = vi.fn(async (_request: PluginActionRequest) => ({ status: "stopped" as const, reason: "timeout" as const }));
    const store = createPluginStore(() => ({ plugin_render, plugin_action }));
    await store.render({ pluginId: "a.one", surface: { kind: "view", id: "inbox" } });
    await store.action({ pluginId: "a.one", surface: { kind: "view", id: "inbox" }, event: { type: "click", id: "go" } });
    expect(plugin_render.mock.calls[0][0]).toMatchObject({ locale: "de-DE", theme: "dark" });
    expect(plugin_action.mock.calls[0][0]).toMatchObject({ locale: "de-DE", theme: "dark" });
    document.documentElement.className = "";
    vi.unstubAllGlobals();
  });
});
