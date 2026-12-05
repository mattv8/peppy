import type { DesktopBridge } from "@peppy/desktop-ui/bridge-contracts";
import type { StaleOutcome } from "@peppy/desktop-ui/plugin-ui";
import type { InstallPreview, PluginActionResult, PluginErrorCode, PluginRenderResult, PluginSummary } from "@peppy/generated/plugins";
import { pluginRequestContext, type PluginActionInput, type PluginSurfaceInput } from "./requestContext";

/** The plugin bridge methods. Each is optional: browser and Mac App Store hosts omit them all. */
export type PluginBridge = Partial<
  Pick<DesktopBridge, "plugins_list" | "plugin_pick_package" | "plugin_install" | "plugin_set_enabled" | "plugin_reload" | "plugin_remove" | "plugin_render" | "plugin_action">
>;

export type PluginStoreState = {
  /** False when the host has no plugin methods. The list is then empty and the UI hides plugins. */
  supported: boolean;
  loading: boolean;
  loadFailed: boolean;
  plugins: PluginSummary[];
};

const PLUGIN_ERROR_CODES: ReadonlySet<string> = new Set<PluginErrorCode>([
  "not_found",
  "not_enabled",
  "invalid_request",
  "invalid_output",
  "permission_denied",
  "unavailable",
  "locked",
  "handler_missing",
  "handler_threw",
]);

const errorCodeOf = (error: unknown): string | undefined => {
  if (typeof error !== "object" || error === null || !("code" in error) || typeof error.code !== "string") return undefined;
  return error.code;
};

const unsupported = (): Error => Object.assign(new Error("Plugins aren't available in this app."), { code: "unsupported" });

/** Error results never carry the bridge's raw message; the frame shows fixed copy. */
const bridgeFailure = (error: unknown): PluginRenderResult & { status: "error" } => {
  const code = errorCodeOf(error);
  return { status: "error", code: code !== undefined && PLUGIN_ERROR_CODES.has(code) ? (code as PluginErrorCode) : "unavailable", message: "" };
};

const isUnsupportedError = (error: unknown): boolean => errorCodeOf(error) === "unsupported";

/** Thrown by mutations whose answer belongs to a session or account that is no longer current. */
const staleError = (): Error => Object.assign(new Error("Plugins changed while this was working."), { code: "stale" });

/**
 * Store over the plugin bridge methods. A session change calls `invalidate`, which drops the
 * list and turns every in-flight result into `{ status: "stale" }`, so a late answer never
 * shows another account's plugin output.
 */
export function createPluginStore(getBridge: () => PluginBridge) {
  let epoch = 0;
  let state: PluginStoreState = { supported: typeof getBridge().plugins_list === "function", loading: false, loadFailed: false, plugins: [] };
  const listeners = new Set<() => void>();

  const publish = (next: Partial<PluginStoreState>) => {
    state = { ...state, ...next };
    for (const listener of listeners) listener();
  };

  const upsert = (summary: PluginSummary) => {
    const others = state.plugins.filter(plugin => plugin.id !== summary.id);
    const index = state.plugins.findIndex(plugin => plugin.id === summary.id);
    const plugins = index === -1 ? [...others, summary] : state.plugins.map(plugin => (plugin.id === summary.id ? summary : plugin));
    publish({ plugins });
  };

  const refresh = async (): Promise<PluginSummary[]> => {
    const bridge = getBridge();
    if (typeof bridge.plugins_list !== "function") {
      publish({ supported: false, loading: false, loadFailed: false, plugins: [] });
      return [];
    }
    const started = epoch;
    publish({ loading: true, loadFailed: false });
    try {
      const plugins = await bridge.plugins_list();
      if (started === epoch) publish({ supported: true, loading: false, loadFailed: false, plugins });
    } catch (error) {
      if (started === epoch) {
        publish(isUnsupportedError(error) ? { supported: false, loading: false, loadFailed: false, plugins: [] } : { loading: false, loadFailed: true });
      }
    }
    return state.plugins;
  };

  const invalidate = () => {
    epoch += 1;
    publish({ loading: false, loadFailed: false, plugins: [] });
  };

  const render = async (request: PluginSurfaceInput): Promise<PluginRenderResult | StaleOutcome> => {
    const bridge = getBridge();
    const started = epoch;
    let result: PluginRenderResult;
    try {
      if (typeof bridge.plugin_render !== "function") throw unsupported();
      result = await bridge.plugin_render({ ...request, ...pluginRequestContext() });
    } catch (error) {
      result = bridgeFailure(error);
    }
    return started === epoch ? result : { status: "stale" };
  };

  const action = async (request: PluginActionInput): Promise<PluginActionResult | StaleOutcome> => {
    const bridge = getBridge();
    const started = epoch;
    let result: PluginActionResult;
    try {
      if (typeof bridge.plugin_action !== "function") throw unsupported();
      result = await bridge.plugin_action({ ...request, ...pluginRequestContext() });
    } catch (error) {
      result = bridgeFailure(error);
    }
    return started === epoch ? result : { status: "stale" };
  };

  /** Mutations publish only in their own epoch and reject, rather than return, an answer from an older one. */
  const mutate = async <T>(call: (bridge: PluginBridge) => Promise<T> | undefined, apply: (value: T) => void): Promise<T> => {
    const bridge = getBridge();
    const started = epoch;
    const pending = call(bridge);
    if (pending === undefined) throw unsupported();
    const value = await pending;
    if (started !== epoch) throw staleError();
    apply(value);
    return value;
  };

  const install = (previewId: string): Promise<PluginSummary> =>
    mutate(bridge => bridge.plugin_install?.(previewId), upsert);

  const pick = (source: "folder" | "zip"): Promise<InstallPreview | null> => {
    const bridge = getBridge();
    const started = epoch;
    if (typeof bridge.plugin_pick_package !== "function") return Promise.reject(unsupported());
    return bridge.plugin_pick_package(source).then(preview => {
      if (started !== epoch) throw staleError();
      return preview;
    });
  };

  const setEnabled = (id: string, enabled: boolean): Promise<PluginSummary> =>
    mutate(bridge => bridge.plugin_set_enabled?.(id, enabled), upsert);

  const reload = (id: string): Promise<PluginSummary> => mutate(bridge => bridge.plugin_reload?.(id), upsert);

  const remove = (id: string): Promise<void> =>
    mutate(bridge => bridge.plugin_remove?.(id), () => publish({ plugins: state.plugins.filter(plugin => plugin.id !== id) }));

  return {
    getState: (): PluginStoreState => state,
    subscribe: (listener: () => void): (() => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    invalidate,
    refresh,
    render,
    action,
    install,
    pick,
    setEnabled,
    reload,
    remove,
  };
}

export type PluginStore = ReturnType<typeof createPluginStore>;
