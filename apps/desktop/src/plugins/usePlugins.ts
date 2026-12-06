import { useEffect, useState, useSyncExternalStore } from "react";
import { bridge as desktopBridge } from "../bridge/bridge";
import { createPluginStore } from "./pluginStore";

export type UsePluginsOptions = {
  /** Changes when the session or account changes; results from before the change are discarded. */
  sessionKey?: string;
};

/**
 * Plugin list and bridge actions for the desktop UI. `plugins` is empty when the host has no plugin methods.
 * The link and update actions are `undefined` on hosts without their bridge methods, so the UI can hide them.
 */
export function usePlugins(options: UsePluginsOptions = {}) {
  const [store] = useState(() => createPluginStore(() => desktopBridge));
  const state = useSyncExternalStore(store.subscribe, store.getState, store.getState);
  const sessionKey = options.sessionKey ?? "";

  useEffect(() => {
    store.invalidate();
    if (sessionKey) void store.refresh();
  }, [store, sessionKey]);

  useEffect(() => {
    if (!sessionKey) return undefined;
    return store.watchChanges();
  }, [store, sessionKey]);

  return {
    supported: state.supported,
    loading: state.loading,
    loadFailed: state.loadFailed,
    plugins: state.supported ? state.plugins : [],
    render: store.render,
    action: store.action,
    refresh: store.refresh,
    install: store.install,
    pick: store.pick,
    resolveLink: desktopBridge.plugin_resolve_link ? store.resolveLink : undefined,
    fetchUpdate: desktopBridge.plugin_fetch_update ? store.fetchUpdate : undefined,
    checkUpdates: desktopBridge.plugin_check_updates ? store.checkUpdates : undefined,
    setUpdateChecks: desktopBridge.plugin_set_update_checks ? store.setUpdateChecks : undefined,
    setEnabled: store.setEnabled,
    reload: store.reload,
    remove: store.remove,
  };
}
