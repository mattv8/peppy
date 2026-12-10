import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import type { PluginActionResult, PluginSummary, UiEvent } from "@peppy/generated/plugins";
import { domId, PluginFrame, PluginTree, pluginIcon } from "@peppy/desktop-ui/plugin-ui";
import { messageActionView, type MessageActionEntry, type MessageActionGroup, type MessageActionView } from "../plugin-slots/pluginSlots";
import type { PluginSurfaceCalls } from "../plugin-slots/PluginViewPane";
import { surfaceLeft } from "./placement";
import "./message-actions.css";

export type MessageActionsProps = {
  groups: MessageActionGroup[];
  plugins: PluginSummary[];
  /** The clicked message only. Plugins never receive the rest of the conversation through this path. */
  messageId: string;
  conversationId?: string;
  calls: PluginSurfaceCalls;
  onOpenConversation(conversationId: string): void;
  /** Escape in the menu: close it and return focus to the More actions button. */
  onMenuClose(): void;
  onPanelOpen?(): void;
  anchorLeft?: number;
  anchorTop?: number;
  /** Closes the whole bar and restores focus to the message. */
  onClose(): void;
  onOpenSettings(pluginId: string): void;
  onRemove(pluginId: string): void;
  /** The reaction announcer: "Copied." after a copy result. */
  announce(text: string, alert?: boolean): void;
};

type Panel = { plugin: PluginSummary; actionId: string; title: string; view: MessageActionView };

/** A bridge failure is shown as an unavailable plugin, never as the raw message. */
const unavailable = (): PluginActionResult => ({ status: "error", code: "unavailable", message: "" });

const MENU_ITEM = "[role=menuitem]:not([aria-disabled=true])";
const VIEWPORT_MARGIN_PX = 8;
const PLACEMENT_GAP_PX = 6;

/** True when the write succeeded. A missing or failing clipboard is not an error the plugin caused, so it is not thrown. */
async function writeClipboard(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** The More actions menu and result panel share the reaction layer's message anchor. */
export function MessageActions(props: MessageActionsProps) {
  const { groups, plugins, messageId, conversationId, calls, onOpenConversation, onMenuClose, onPanelOpen, anchorLeft, anchorTop, onClose, onOpenSettings, onRemove, announce } = props;
  const [running, setRunning] = useState<string>();
  const [panel, setPanel] = useState<Panel>();
  const [placement, setPlacement] = useState<"below" | "above">("below");
  const [surfaceOffset, setSurfaceOffset] = useState<number>();
  const [panelMaxHeight, setPanelMaxHeight] = useState<number>();
  const menuRef = useRef<HTMLDivElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!panel) menuRef.current?.querySelector<HTMLElement>(MENU_ITEM)?.focus();
  }, [panel]);

  // Open below the bar; flip above when it would run off the bottom. Measured from the bar, never from the surface's
  // own box, so a surface that is already flipped is not measured where it sits now.
  useLayoutEffect(() => {
    const surface = (panel ? panelRef : menuRef).current;
    const bar = surface?.parentElement;
    if (!surface || !bar) return;
    const rect = bar.getBoundingClientRect();
    const belowSpace = window.innerHeight - VIEWPORT_MARGIN_PX - rect.bottom - PLACEMENT_GAP_PX;
    const aboveSpace = rect.top - VIEWPORT_MARGIN_PX - PLACEMENT_GAP_PX;
    const above = surface.offsetHeight > belowSpace && aboveSpace > belowSpace;
    setPlacement(above ? "above" : "below");
    const width = Math.min(panel ? 360 : 300, window.innerWidth - VIEWPORT_MARGIN_PX * 2);
    const left = anchorLeft ?? rect.left;
    setSurfaceOffset(surfaceLeft(left + bar.offsetWidth - width, width, window.innerWidth) - left);
    if (panel) {
      setPanelMaxHeight(Math.max(0, Math.min(420, above ? aboveSpace : belowSpace)));
    }
  }, [panel, anchorLeft, anchorTop]);

  useLayoutEffect(() => {
    if (panel) panelRef.current?.focus();
  }, [Boolean(panel)]);

  const settle = async (plugin: PluginSummary, actionId: string, title: string, view: MessageActionView) => {
    if (view.kind === "selected") {
      onOpenConversation(view.conversationId);
      onClose();
      return;
    }
    if (view.kind === "closed") {
      onClose();
      return;
    }
    if (view.kind === "copied") {
      // Announce only what the clipboard confirmed. On failure the menu stays open so the person can try again.
      if (!(await writeClipboard(view.text))) {
        announce("Couldn't copy.", true);
        return;
      }
      announce("Copied.");
    }
    setPanel({ plugin, actionId, title, view });
    onPanelOpen?.();
  };

  const runAction = async (plugin: PluginSummary, actionId: string, title: string) => {
    const key = `${plugin.id}/${actionId}`;
    if (running) return;
    setRunning(key);
    const result = await calls.action({ pluginId: plugin.id, surface: { kind: "messageAction", id: actionId }, conversationId, messageId })
      .catch(unavailable);
    setRunning(undefined);
    await settle(plugin, actionId, title, messageActionView(result));
  };

  const run = (plugin: PluginSummary, entry: MessageActionEntry) => runAction(plugin, entry.actionId, entry.title);

  /** Reload restarts the plugin, then runs the same action again so the panel comes back with a fresh result. */
  const reloadAndRerun = async (current: Panel) => {
    try {
      await calls.reload(current.plugin.id);
    } catch {
      setPanel({ ...current, view: { kind: "error", code: "unavailable" } });
      return;
    }
    await runAction(current.plugin, current.actionId, current.title);
  };

  const sendEvent = async (event: UiEvent) => {
    if (!panel) return;
    const result = await calls.action({ pluginId: panel.plugin.id, surface: { kind: "messageAction", id: panel.actionId }, conversationId, messageId, event })
      .catch(unavailable);
    await settle(panel.plugin, panel.actionId, panel.title, messageActionView(result));
  };

  const onMenuKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onMenuClose();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLElement>(MENU_ITEM) ?? []);
    const index = items.indexOf(document.activeElement as HTMLElement);
    event.preventDefault();
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : index + (event.key === "ArrowDown" ? 1 : -1);
    items[(next + items.length) % items.length]?.focus();
  };

  if (panel) {
    const { plugin, view } = panel;
    const status = view.kind === "stopped" ? "stopped" : view.kind === "error" ? "error" : "ready";
    const scope = `plugin-${domId(plugin.id, panel.actionId)}-messageAction`;
    return <div id="message-action-panel" ref={panelRef} role="dialog" tabIndex={-1} style={{ left: surfaceOffset, right: "auto", maxHeight: panelMaxHeight }} aria-label={`${panel.title} (${plugin.name})`} data-message-action-panel={`${plugin.id}/${panel.actionId}`} data-placement={placement} onKeyDown={event => { if (event.key === "Escape") { event.stopPropagation(); onClose(); } }}>
      <PluginFrame
        pluginId={plugin.id}
        pluginName={plugin.name}
        pluginAuthor={plugin.author}
        pluginIconDataUrl={plugin.iconDataUrl}
        surface="messageAction"
        surfaceId={panel.actionId}
        title={panel.title}
        compact
        status={status}
        stopReason={view.kind === "stopped" ? view.reason : undefined}
        errorCode={view.kind === "error" ? view.code : undefined}
        onReload={() => { void reloadAndRerun(panel); }}
        onOpenSettings={() => onOpenSettings(plugin.id)}
        onRemove={() => onRemove(plugin.id)}
        onClose={onClose}
      >
        {view.kind === "tree" && <PluginTree tree={view.tree} scope={scope} onEvent={event => void sendEvent(event)} />}
        {view.kind === "notice" && <p className="plugin-ui-text" data-tone={view.tone}>{view.text}</p>}
        {view.kind === "copied" && <p className="plugin-ui-text">Copied to the clipboard.</p>}
      </PluginFrame>
    </div>;
  }

  return <div id="message-actions-menu" ref={menuRef} role="menu" style={{ left: surfaceOffset, right: "auto" }} aria-label="More actions" data-placement={placement} onKeyDown={onMenuKeyDown}>
    {groups.map(group => {
      const plugin = plugins.find(candidate => candidate.id === group.pluginId);
      if (!plugin) return null;
      const labelId = `message-actions-group-${domId(group.pluginId)}`;
      return <div key={group.pluginId} role="group" aria-labelledby={labelId} data-message-actions-plugin={group.pluginId}>
        <div id={labelId} className="message-actions-group-label" data-menu-group-label>{plugin.name}</div>
        {group.actions.map(entry => {
          const Icon = pluginIcon(entry.icon);
          const busy = running === entry.key;
          return <button
            key={entry.key}
            type="button"
            role="menuitem"
            data-message-action={entry.key}
            aria-busy={busy || undefined}
            aria-disabled={running && !busy ? true : undefined}
            onClick={() => void run(plugin, entry)}
          >
            {busy ? <span className="message-action-spinner" data-motion="live" aria-hidden /> : <Icon size={16} strokeWidth={1.75} aria-hidden />}
            <span>{entry.title}</span>
          </button>;
        })}
      </div>;
    })}
  </div>;
}
