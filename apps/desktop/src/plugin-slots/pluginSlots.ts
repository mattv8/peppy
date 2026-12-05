import { domId } from "@peppy/desktop-ui/plugin-ui";
import { pluginDomId } from "../settings/settingsSections";
import type { DraftIdentity } from "../drafts/DraftStore";
import type { ActionResult, Contribution, IconName, PluginActionResult, PluginSummary, StopReason, SurfaceKind, UiTree } from "@peppy/generated/plugins";
/** Navigation buttons shown before the rest move into the overflow menu (ux.md §6.1). */
export const PLUGIN_VIEW_LIMIT = 6;

/** The navigation button that opens the overflow menu. Not a plugin target: plugin targets are `plugin:<pluginId>:<viewId>`. */
export const PLUGIN_OVERFLOW_TARGET = "plugin-overflow" as const;

/** Only turned-on plugins contribute to the shell. Disabled and unapproved plugins are hidden. */
const TURNED_ON_STATES: ReadonlySet<PluginSummary["state"]> = new Set(["enabled", "stopped", "error"]);

export type PluginViewEntry = {
  target: `plugin:${string}`;
  pluginId: string;
  pluginName: string;
  viewId: string;
  title: string;
  icon?: IconName;
};

export type PluginTabEntry = {
  id: string;
  /** DOM id stem for the tab button and its panel. */
  domId: string;
  pluginId: string;
  pluginName: string;
  iconDataUrl?: string;
  tabId: string;
  title: string;
};

export type MessageActionEntry = { key: string; actionId: string; title: string; icon?: IconName };
export type MessageActionGroup = { pluginId: string; pluginName: string; actions: MessageActionEntry[] };

export type ComposerActionEntry = {
  key: string;
  pluginId: string;
  pluginName: string;
  actionId: string;
  title: string;
  icon?: IconName;
};

/** The shell target for a plugin view. Built only here, so navigation and rendering agree on one value. */
export function pluginViewTarget(pluginId: string, viewId: string): `plugin:${string}` {
  return `plugin:${pluginId}:${viewId}`;
}

const turnedOn = (plugins: PluginSummary[]): PluginSummary[] => plugins.filter(plugin => TURNED_ON_STATES.has(plugin.state));

const entriesFor = <T>(plugins: PluginSummary[], contributions: (plugin: PluginSummary) => Contribution[] | undefined, build: (plugin: PluginSummary, contribution: Contribution) => T): T[] =>
  turnedOn(plugins).flatMap(plugin => (contributions(plugin) ?? []).map(contribution => build(plugin, contribution)));

/**
 * Views in install order, then manifest order. The first `PLUGIN_VIEW_LIMIT` appear in the
 * navigation; the rest go to the overflow menu.
 */
export function pluginNavigation(plugins: PluginSummary[]): { items: PluginViewEntry[]; overflow: PluginViewEntry[] } {
  const entries = entriesFor(plugins, plugin => plugin.contributes.views, (plugin, view): PluginViewEntry => ({
    target: pluginViewTarget(plugin.id, view.id),
    pluginId: plugin.id,
    pluginName: plugin.name,
    viewId: view.id,
    title: view.title,
    icon: view.icon,
  }));
  return { items: entries.slice(0, PLUGIN_VIEW_LIMIT), overflow: entries.slice(PLUGIN_VIEW_LIMIT) };
}

export function pluginTabEntries(plugins: PluginSummary[], network: string | undefined): PluginTabEntry[] {
  return entriesFor(plugins, plugin => plugin.contributes.conversationTabs?.filter(tab => !tab.networks || (network !== undefined && tab.networks.includes(network))), (plugin, tab) => ({
    id: `plugin:${plugin.id}:${tab.id}`,
    domId: pluginTabStem(plugin.id, tab.id),
    pluginId: plugin.id,
    pluginName: plugin.name,
    iconDataUrl: plugin.iconDataUrl,
    tabId: tab.id,
    title: tab.title,
  }));
}

export function messageActionGroups(plugins: PluginSummary[]): MessageActionGroup[] {
  return turnedOn(plugins)
    .filter(plugin => (plugin.contributes.messageActions?.length ?? 0) > 0)
    .map(plugin => ({
      pluginId: plugin.id,
      pluginName: plugin.name,
      actions: (plugin.contributes.messageActions ?? []).map(action => ({
        key: `${plugin.id}/${action.id}`,
        actionId: action.id,
        title: action.title,
        icon: action.icon,
      })),
    }));
}

export function composerActionEntries(plugins: PluginSummary[]): ComposerActionEntry[] {
  return entriesFor(plugins, plugin => plugin.contributes.composerActions, (plugin, action) => ({
    key: `${plugin.id}/${action.id}`,
    pluginId: plugin.id,
    pluginName: plugin.name,
    actionId: action.id,
    title: action.title,
    icon: action.icon,
  }));
}

/** What the message-action panel shows for one result. Copy is performed by the caller. */
export type MessageActionView =
  | { kind: "tree"; tree: UiTree }
  | { kind: "notice"; tone: "info" | "warning" | "error"; text: string }
  | { kind: "copied"; text: string }
  | { kind: "selected"; conversationId: string }
  | { kind: "closed" }
  | { kind: "stopped"; reason: StopReason }
  | { kind: "error"; code: string };

/** Maps a message action's run or event result. `insert` and `attach` are refused: they belong to composer actions. */
export function messageActionView(result: PluginActionResult | { status: "stale" }): MessageActionView {
  if (result.status === "stale") return { kind: "error", code: "stale" };
  if (result.status === "stopped") return { kind: "stopped", reason: result.reason };
  if (result.status === "error") return { kind: "error", code: result.code };
  const value = result.result;
  switch (value.kind) {
    case "render": return { kind: "tree", tree: value.tree };
    case "notice": return { kind: "notice", tone: value.tone, text: value.text };
    case "copy": return { kind: "copied", text: value.text };
    case "open": return { kind: "selected", conversationId: value.conversationId };
    case "none": return { kind: "closed" };
    case "insert":
    case "attach": return { kind: "error", code: "invalid_output" };
  }
}

/** What the host does with a result, given the surface that produced it. */
export type ActionEffect =
  | { kind: "select-conversation"; conversationId: string }
  | { kind: "insert"; text: string }
  | { kind: "attach"; name: string; mediaType: string; bytesBase64: string }
  | { kind: "rejected" }
  | { kind: "display" };

/**
 * `open` selects a conversation on any surface. `insert` and `attach` change the composer, so they
 * apply only to composer actions; anywhere else they are rejected. Everything else is for the surface.
 */
export function actionEffect(surface: SurfaceKind, result: ActionResult): ActionEffect {
  if (result.kind === "open") return { kind: "select-conversation", conversationId: result.conversationId };
  if (result.kind === "insert" || result.kind === "attach") {
    if (surface !== "composerAction") return { kind: "rejected" };
    return result.kind === "insert"
      ? { kind: "insert", text: result.text }
      : { kind: "attach", name: result.name, mediaType: result.mediaType, bytesBase64: result.bytesBase64 };
  }
  return { kind: "display" };
}

/** DOM id stem shared by a plugin conversation tab button and its panel. */
function pluginTabStem(pluginId: string, tabId: string): string {
  return `plugin-${domId(pluginId, tabId)}`;
}

/** Replaces the selected range (or inserts at the caret) and returns where the caret goes afterwards. */
export function insertAtSelection(text: string, selection: { start: number; end: number }, insertion: string): { text: string; caret: number } {
  const clamp = (index: number) => Math.min(Math.max(index, 0), text.length);
  const start = clamp(Math.min(selection.start, selection.end));
  const end = clamp(Math.max(selection.start, selection.end));
  return { text: `${text.slice(0, start)}${insertion}${text.slice(end)}`, caret: start + insertion.length };
}

/** The Settings section a plugin surface asks for: its own section when it has one, otherwise the Plugins card. */
export function settingsSectionForPlugin(plugin: PluginSummary): `plugin-${string}` | "plugins" {
  return plugin.contributes.settings ? `plugin-${pluginDomId(plugin.id)}` : "plugins";
}

/** The conversation tab to show after a switch: a selected plugin tab stays while its plugin still contributes it. */
export function nextConversationTab(current: string, pluginTabs: PluginTabEntry[]): string {
  return current.startsWith("plugin:") && pluginTabs.some(tab => tab.id === current) ? current : "messages";
}

/** A composer action's result applies only to the draft it was opened for: same slot and same stored draft. */
export function sameDraftIdentity(captured: DraftIdentity | undefined, current: DraftIdentity | undefined): boolean {
  return captured !== undefined && current !== undefined && captured.slot === current.slot && captured.draftId === current.draftId;
}
