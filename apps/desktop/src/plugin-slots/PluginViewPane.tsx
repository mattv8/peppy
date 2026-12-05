import type { PluginSummary } from "@peppy/generated/plugins";
import { frameIds, isPluginIconSrc, PluginSurface, pluginIcon } from "@peppy/desktop-ui/plugin-ui";
import { Ellipsis, type NavigationExtraItem } from "@peppy/desktop-ui";
import type { usePlugins } from "../plugins/usePlugins";
import { actionEffect, PLUGIN_OVERFLOW_TARGET, type PluginTabEntry, type PluginViewEntry } from "./pluginSlots";

export type PluginSurfaceCalls = Pick<ReturnType<typeof usePlugins>, "render" | "action" | "reload">;

/** The rail and title-bar buttons for plugin views, then the More button when some views overflow. */
export function pluginRailItems(entries: PluginViewEntry[], iconSize: number, overflowCount: number): NavigationExtraItem[] {
  const items: NavigationExtraItem[] = entries.map(entry => {
    const Icon = pluginIcon(entry.icon);
    return { id: entry.target, label: `${entry.title} (${entry.pluginName})`, icon: <Icon size={iconSize} strokeWidth={1.75} aria-hidden /> };
  });
  if (overflowCount > 0) items.push({ id: PLUGIN_OVERFLOW_TARGET, label: "More plugin views", icon: <Ellipsis size={iconSize} strokeWidth={1.75} aria-hidden /> });
  return items;
}

/** The package icon when the plugin has one, otherwise the default puzzle piece. */
export function PluginGlyph({ iconDataUrl, icon, size }: { iconDataUrl?: string; icon?: PluginViewEntry["icon"]; size: number }) {
  if (isPluginIconSrc(iconDataUrl)) return <img src={iconDataUrl} alt="" width={size} height={size} style={{ borderRadius: 3 }} />;
  const Icon = pluginIcon(icon);
  return <Icon size={size} strokeWidth={1.75} aria-hidden />;
}

export type PluginViewPaneProps = {
  plugin: PluginSummary;
  viewId: string;
  title: string;
  calls: PluginSurfaceCalls;
  onOpenSettings(): void;
  onRemove(): void;
  onOpenConversation(conversationId: string): void;
};

/** The navigation view: a full-height plugin frame in the conversation pane. */
export function PluginViewPane({ plugin, viewId, title, calls, onOpenSettings, onRemove, onOpenConversation }: PluginViewPaneProps) {
  return <section id="plugin-view" className="plugin-view" data-plugin-id={plugin.id} data-plugin-view={viewId} aria-labelledby={frameIds(plugin.id, "view", viewId).titleId}>
    <PluginSurface
      plugin={plugin}
      surface="view"
      surfaceId={viewId}
      title={title}
      request={calls.render}
      act={calls.action}
      reload={calls.reload}
      onOpenSettings={onOpenSettings}
      onRemove={onRemove}
      onActionResult={result => {
        const effect = actionEffect("view", result);
        if (effect.kind === "select-conversation") onOpenConversation(effect.conversationId);
      }}
    />
  </section>;
}

export type PluginTabPanelProps = {
  plugin: PluginSummary;
  tab: PluginTabEntry;
  conversationId?: string;
  calls: PluginSurfaceCalls;
  onOpenSettings(): void;
  onRemove(): void;
  onOpenConversation(conversationId: string): void;
};

/** A plugin conversation tab's panel. It renders only while its tab is selected. */
export function PluginTabPanel({ plugin, tab, conversationId, calls, onOpenSettings, onRemove, onOpenConversation }: PluginTabPanelProps) {
  return <div id={`tabpanel-${tab.domId}`} role="tabpanel" aria-labelledby={`tab-${tab.domId}`} data-plugin-tab-panel={`${plugin.id}/${tab.tabId}`}>
    <PluginSurface
      plugin={plugin}
      surface="conversationTab"
      surfaceId={tab.tabId}
      title={tab.title}
      conversationId={conversationId}
      request={calls.render}
      act={calls.action}
      reload={calls.reload}
      onOpenSettings={onOpenSettings}
      onRemove={onRemove}
      onActionResult={result => {
        const effect = actionEffect("conversationTab", result);
        if (effect.kind === "select-conversation") onOpenConversation(effect.conversationId);
      }}
    />
  </div>;
}
