import { useEffect, useState, useSyncExternalStore } from "react";
import { bridge as desktopBridge } from "../bridge/bridge";
import { createPluginStore } from "./pluginStore";

export type UsePluginsOptions = {
  /** Changes when the session or account changes; results from before the change are discarded. */
  sessionKey?: string;
};

/** Plugin list and bridge actions for the desktop UI. `plugins` is empty when the host has no plugin methods. */
export function usePlugins(options: UsePluginsOptions = {}) {
  const [store] = useState(() => createPluginStore(() => desktopBridge));
  const state = useSyncExternalStore(store.subscribe, store.getState, store.getState);
  const sessionKey = options.sessionKey ?? "";

  useEffect(() => {
    store.invalidate();
    if (sessionKey) void store.refresh();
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
    setEnabled: store.setEnabled,
    reload: store.reload,
    remove: store.remove,
  };
}
