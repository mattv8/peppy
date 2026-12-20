import { describe, expect, it, vi } from "vitest";
import type { InstallPreview, PluginActionRequest, PluginSummary, PluginSurfaceRequest } from "@peppy/generated/plugins";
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
  source: { kind: "file" },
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
  it("returns the current list from an invalidated refresh, not the old result", async () => {
    const old = deferred<PluginSummary[]>();
    const pluginsList = vi.fn().mockReturnValueOnce(old.promise).mockResolvedValueOnce([summary("new")]);
    const store = createPluginStore(() => ({ plugins_list: pluginsList }));
    const pending = store.refresh();
    store.invalidate();
    await store.refresh();
    old.resolve([summary("old")]);
    await expect(pending).resolves.toEqual([summary("new")]);
    expect(store.getState().plugins).toEqual([summary("new")]);
  });

  it("returns a stale outcome for an action that finishes after invalidation", async () => {
    const pendingAction = deferred<Awaited<ReturnType<NonNullable<PluginBridge["plugin_action"]>>>>();
    const store = createPluginStore(() => ({ plugin_action: () => pendingAction.promise }));
    const pending = store.action({ pluginId: "a.one", surface: { kind: "view", id: "inbox" } });
    store.invalidate();
    pendingAction.resolve({ status: "error", code: "unavailable", message: "" });
    await expect(pending).resolves.toEqual({ status: "stale" });
  });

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

describe("createPluginStore links and updates", () => {
  const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
  const linkSummary = (id: string, overrides: Partial<PluginSummary> = {}): PluginSummary => ({
    ...summary(id),
    source: { kind: "link", url: "https://github.com/mattv8/peppy-plugins#whatsapp", checkUpdates: true },
    ...overrides,
  });

  it("cancels a link download with the request id it sent, and resolves null", async () => {
    const download = deferred<InstallPreview | null>();
    const plugin_resolve_link = vi.fn((_url: string, _requestId: string) => download.promise);
    const plugin_cancel_download = vi.fn(async (_requestId: string) => undefined);
    const store = createPluginStore(() => ({ plugin_resolve_link, plugin_cancel_download }));
    const controller = new AbortController();
    const pending = store.resolveLink("https://github.com/mattv8/peppy-plugins#whatsapp", controller.signal);
    const requestId = plugin_resolve_link.mock.calls[0][1];
    expect(requestId).toMatch(UUID);
    controller.abort();
    await expect(pending).resolves.toBeNull();
    expect(plugin_cancel_download).toHaveBeenCalledWith(requestId);
    download.resolve({ previewId: "late", kind: "new" } as unknown as InstallPreview);
  });

  it("cancels a fetchUpdate download with the request id it sent, and resolves null", async () => {
    const download = deferred<InstallPreview | null>();
    const plugin_fetch_update = vi.fn((_id: string, _requestId: string) => download.promise);
    const plugin_cancel_download = vi.fn(async (_requestId: string) => undefined);
    const store = createPluginStore(() => ({ plugin_fetch_update, plugin_cancel_download }));
    const controller = new AbortController();
    const pending = store.fetchUpdate("pro.peppy.whatsapp", controller.signal);
    const requestId = plugin_fetch_update.mock.calls[0][1];
    controller.abort();
    await expect(pending).resolves.toBeNull();
    expect(plugin_fetch_update).toHaveBeenCalledWith("pro.peppy.whatsapp", requestId);
    expect(plugin_cancel_download).toHaveBeenCalledWith(requestId);
  });

  it("resolves a link preview when no abort happened", async () => {
    const preview = { previewId: "p-1", kind: "new", link: { url: "https://github.com/mattv8/peppy-plugins#whatsapp", tag: "whatsapp-v0.3.0" } } as unknown as InstallPreview;
    const store = createPluginStore(() => ({ plugin_resolve_link: async () => preview }));
    await expect(store.resolveLink("https://github.com/mattv8/peppy-plugins#whatsapp", new AbortController().signal)).resolves.toBe(preview);
  });

  it("rejects a link result that arrives after the session changed", async () => {
    const download = deferred<InstallPreview | null>();
    const store = createPluginStore(() => ({ plugin_resolve_link: () => download.promise }));
    const pending = store.resolveLink("https://github.com/mattv8/peppy-plugins#whatsapp", new AbortController().signal);
    store.invalidate();
    download.resolve({ previewId: "old-session", kind: "new" } as unknown as InstallPreview);
    await expect(pending).rejects.toMatchObject({ code: "stale" });
  });

  it("rejects an update result that arrives after the session changed", async () => {
    const download = deferred<InstallPreview | null>();
    const store = createPluginStore(() => ({ plugin_fetch_update: () => download.promise }));
    const pending = store.fetchUpdate("pro.peppy.whatsapp", new AbortController().signal);
    store.invalidate();
    download.resolve(null);
    await expect(pending).rejects.toMatchObject({ code: "stale" });
  });

  it("rejects link and update calls on a host without them", async () => {
    const store = createPluginStore(() => ({}));
    await expect(store.resolveLink("https://github.com/a/b#c", new AbortController().signal)).rejects.toMatchObject({ code: "unsupported" });
    await expect(store.fetchUpdate("p", new AbortController().signal)).rejects.toMatchObject({ code: "unsupported" });
    await expect(store.checkUpdates("p")).rejects.toMatchObject({ code: "unsupported" });
    await expect(store.setUpdateChecks("p", false)).rejects.toMatchObject({ code: "unsupported" });
  });

  it("reloads the list when a plugins-changed event fires, and stops listening when unwatched", async () => {
    let fire: () => void = () => undefined;
    const unsubscribe = vi.fn();
    const plugins_list = vi.fn(async () => [linkSummary("pro.peppy.whatsapp", { updateAvailable: { version: "0.3.0", tag: "whatsapp-v0.3.0" } })]);
    const store = createPluginStore(() => ({
      plugins_list,
      subscribe_plugins_changed: listener => {
        fire = listener;
        return unsubscribe;
      },
    }));
    const stop = store.watchChanges();
    fire();
    expect(plugins_list).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(store.getState().plugins[0]?.updateAvailable).toEqual({ version: "0.3.0", tag: "whatsapp-v0.3.0" }));
    stop();
    expect(unsubscribe).toHaveBeenCalledTimes(1);
  });

  it("returns a no-op watch on a host without the plugins-changed event", () => {
    const store = createPluginStore(() => ({ plugins_list: async () => [] }));
    expect(() => store.watchChanges()()).not.toThrow();
  });

  it("upserts the summary from setUpdateChecks, clearing the update when checks are off", async () => {
    const store = createPluginStore(() => ({
      plugins_list: async () => [linkSummary("pro.peppy.whatsapp", { updateAvailable: { version: "0.3.0", tag: "whatsapp-v0.3.0" } }), summary("a.one")],
      plugin_set_update_checks: vi.fn(async (id: string) => linkSummary(id, { source: { kind: "link", url: "https://github.com/mattv8/peppy-plugins#whatsapp", checkUpdates: false } })),
    }));
    await store.refresh();
    await store.setUpdateChecks("pro.peppy.whatsapp", false);
    const [whatsapp, other] = store.getState().plugins;
    expect(whatsapp).toMatchObject({ id: "pro.peppy.whatsapp", source: { kind: "link", checkUpdates: false } });
    expect(other?.id).toBe("a.one");
    expect(store.getState().plugins.map(plugin => plugin.id)).toEqual(["pro.peppy.whatsapp", "a.one"]);
  });

  it("upserts the summary from checkUpdates, with the new update", async () => {
    const plugin_check_updates = vi.fn(async (id: string) => linkSummary(id, { updateAvailable: { version: "0.4.0", tag: "whatsapp-v0.4.0" } }));
    const store = createPluginStore(() => ({ plugins_list: async () => [linkSummary("pro.peppy.whatsapp")], plugin_check_updates }));
    await store.refresh();
    await expect(store.checkUpdates("pro.peppy.whatsapp")).resolves.toMatchObject({ updateAvailable: { version: "0.4.0" } });
    expect(plugin_check_updates).toHaveBeenCalledWith("pro.peppy.whatsapp");
    expect(store.getState().plugins[0]?.updateAvailable).toEqual({ version: "0.4.0", tag: "whatsapp-v0.4.0" });
  });

  it("rejects an old-epoch download failure with stale, whatever its native code", async () => {
    const download = deferred<InstallPreview | null>();
    const store = createPluginStore(() => ({ plugin_resolve_link: () => download.promise }));
    const pending = store.resolveLink("https://github.com/mattv8/peppy-plugins#whatsapp", new AbortController().signal);
    store.invalidate();
    download.reject(Object.assign(new Error("raw network text"), { code: "plugin-download-failed" }));
    await expect(pending).rejects.toMatchObject({ code: "stale" });
  });

  it("rejects an old-epoch update failure with stale, whatever its native code", async () => {
    const download = deferred<InstallPreview | null>();
    const store = createPluginStore(() => ({ plugin_fetch_update: () => download.promise }));
    const pending = store.fetchUpdate("pro.peppy.whatsapp", new AbortController().signal);
    store.invalidate();
    download.reject(Object.assign(new Error("raw"), { code: "plugin-rate-limited" }));
    await expect(pending).rejects.toMatchObject({ code: "stale" });
  });

  it("maps the native plugin-stale rejection to stale for a link download", async () => {
    const store = createPluginStore(() => ({ plugin_resolve_link: async () => Promise.reject(Object.assign(new Error("gone"), { code: "plugin-stale" })) }));
    await expect(store.resolveLink("https://github.com/mattv8/peppy-plugins#whatsapp", new AbortController().signal)).rejects.toMatchObject({ code: "stale" });
  });

  it("maps the native plugin-stale rejection to stale for mutations", async () => {
    const store = createPluginStore(() => ({
      plugin_install: async () => Promise.reject(Object.assign(new Error("gone"), { code: "plugin-stale" })),
      plugin_check_updates: async () => Promise.reject(Object.assign(new Error("gone"), { code: "plugin-stale" })),
      plugin_set_update_checks: async () => Promise.reject(Object.assign(new Error("gone"), { code: "plugin-stale" })),
    }));
    await expect(store.install("preview-1")).rejects.toMatchObject({ code: "stale" });
    await expect(store.checkUpdates("pro.peppy.whatsapp")).rejects.toMatchObject({ code: "stale" });
    await expect(store.setUpdateChecks("pro.peppy.whatsapp", true)).rejects.toMatchObject({ code: "stale" });
  });

  it("rejects an old-epoch set-update-checks failure with stale", async () => {
    const change = deferred<PluginSummary>();
    const store = createPluginStore(() => ({ plugin_set_update_checks: () => change.promise }));
    const pending = store.setUpdateChecks("pro.peppy.whatsapp", false);
    store.invalidate();
    change.reject(Object.assign(new Error("raw"), { code: "plugin-download-failed" }));
    await expect(pending).rejects.toMatchObject({ code: "stale" });
  });

  it("keeps a current-epoch failure's own code", async () => {
    const store = createPluginStore(() => ({ plugin_resolve_link: async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-download-failed" })) }));
    await expect(store.resolveLink("https://github.com/mattv8/peppy-plugins#whatsapp", new AbortController().signal)).rejects.toMatchObject({ code: "plugin-download-failed" });
  });

  it("resolves null when a download is aborted, even if the native call then rejects", async () => {
    const download = deferred<InstallPreview | null>();
    const store = createPluginStore(() => ({ plugin_resolve_link: () => download.promise, plugin_cancel_download: async () => undefined }));
    const controller = new AbortController();
    const pending = store.resolveLink("https://github.com/mattv8/peppy-plugins#whatsapp", controller.signal);
    controller.abort();
    download.reject(Object.assign(new Error("raw"), { code: "plugin-stale" }));
    await expect(pending).resolves.toBeNull();
  });
});
