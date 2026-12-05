import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { createPortal } from "react-dom";
import type { ActionResult, PluginSummary } from "@peppy/generated/plugins";
import { PluginSurface, pluginIcon, domId } from "@peppy/desktop-ui/plugin-ui";
import { actionEffect, type ComposerActionEntry } from "./pluginSlots";
import type { PluginSurfaceCalls } from "./PluginViewPane";
import type { DraftIdentity } from "../drafts/DraftStore";
import "./plugin-slots.css";

export type ComposerPluginActionsProps = {
  entries: ComposerActionEntry[];
  plugins: PluginSummary[];
  calls: PluginSurfaceCalls;
  conversationId?: string;
  /** The draft this popover was opened for. Null is the composer's unscoped state. */
  draftIdentity?: DraftIdentity;
  /** Adds text at the caret of the latest draft. False when that draft is no longer the one the action was opened for. */
  onInsert(text: string, draftIdentity: DraftIdentity | undefined): boolean;
  /** Adds a file to the latest draft. False when the draft changed. */
  onAttach(file: File, draftIdentity: DraftIdentity | undefined): boolean;
  onOpenConversation(conversationId: string): void;
  onOpenSettings(pluginId: string): void;
  onRemove(pluginId: string): void;
};

const POPOVER_ID = "composer-action-popover";
const OverflowIcon = pluginIcon(undefined);
/** Popover width and the margin kept from the window edge (ux.md §6.4). */
const POPOVER_WIDTH_PX = 360;
const WINDOW_MARGIN_PX = 8;
const POPOVER_GAP_PX = 6;
const POPOVER_MAX_HEIGHT_PX = 360;
const MIN_SPACE_ABOVE_PX = 160;
const MENU_ITEM = "[role=menuitem]";
/** With this many actions or more, they share one overflow button (ux.md §6.4). */
const OVERFLOW_FROM = 3;

const fileFrom = (result: Extract<ActionResult, { kind: "attach" }>): File => {
  const bytes = Uint8Array.from(atob(result.bytesBase64), character => character.charCodeAt(0));
  return new File([bytes], result.name, { type: result.mediaType });
};

/** Buttons after Add attachment, or one overflow menu. Each action opens an anchored popover. Plugins never press Send. */
export function ComposerPluginActions(props: ComposerPluginActionsProps) {
  const { entries, plugins, calls, conversationId, draftIdentity, onInsert, onAttach, onOpenConversation, onOpenSettings, onRemove } = props;
  const [openKey, setOpenKey] = useState<string>();
  /** Captured when an action opens, so a result for a draft that has since changed is refused. */
  const identityAtOpen = useRef<DraftIdentity | undefined>(undefined);
  const [menuOpen, setMenuOpen] = useState(false);
  const [position, setPosition] = useState<CSSProperties>({});
  const [announcement, setAnnouncement] = useState("");
  const anchorRef = useRef<HTMLSpanElement>(null);
  const triggerRefs = useRef(new Map<string, HTMLButtonElement>());
  const overflowRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const open = entries.find(entry => entry.key === openKey);
  const openPlugin = open && plugins.find(plugin => plugin.id === open.pluginId);
  const overflow = entries.length >= OVERFLOW_FROM;

  /** Focus goes back to the button that opened the popover: a per-action button, else the overflow trigger. */
  const close = () => {
    returnFocus.current = (openKey ? triggerRefs.current.get(openKey) : undefined) ?? overflowRef.current ?? null;
    setOpenKey(undefined);
  };

  // Focus moves once the popover has unmounted, so the frame's own focus handling cannot take it back.
  useEffect(() => {
    if (openKey || !returnFocus.current) return;
    returnFocus.current.focus();
    returnFocus.current = null;
  }, [openKey]);

  // The overflow menu: focus its first item, close on an outside click, return focus to the trigger.
  useEffect(() => {
    if (!menuOpen) return;
    menuRef.current?.querySelector<HTMLElement>(MENU_ITEM)?.focus();
    const onPointerDown = (event: PointerEvent) => {
      if (!anchorRef.current?.contains(event.target as Node) && !menuRef.current?.contains(event.target as Node)) {
        setMenuOpen(false);
        overflowRef.current?.focus();
      }
    };
    document.addEventListener("pointerdown", onPointerDown);
    return () => document.removeEventListener("pointerdown", onPointerDown);
  }, [menuOpen]);

  const onMenuKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      setMenuOpen(false);
      overflowRef.current?.focus();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLElement>(MENU_ITEM) ?? []);
    const index = items.indexOf(document.activeElement as HTMLElement);
    event.preventDefault();
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : index + (event.key === "ArrowDown" ? 1 : -1);
    items[(next + items.length) % items.length]?.focus();
  };

  useEffect(() => {
    if (!openKey) return;
    const onPointerDown = (event: PointerEvent) => {
      if (!anchorRef.current?.contains(event.target as Node) && !popoverRef.current?.contains(event.target as Node)) setOpenKey(undefined);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [openKey]);

  useLayoutEffect(() => {
    if (!openKey && !menuOpen) return;
    const updatePosition = () => {
      const trigger = (openKey ? triggerRefs.current.get(openKey) : undefined) ?? overflowRef.current;
      if (!trigger) return;
      const rect = trigger.getBoundingClientRect();
      const width = openKey ? POPOVER_WIDTH_PX : 280;
      const above = Math.max(0, rect.top - POPOVER_GAP_PX - WINDOW_MARGIN_PX);
      const below = Math.max(0, window.innerHeight - rect.bottom - POPOVER_GAP_PX - WINDOW_MARGIN_PX);
      const flip = above < MIN_SPACE_ABOVE_PX && below > above;
      setPosition({
        left: Math.max(WINDOW_MARGIN_PX, Math.min(rect.left, window.innerWidth - width - WINDOW_MARGIN_PX)),
        ...(flip ? { top: rect.bottom + POPOVER_GAP_PX } : { bottom: window.innerHeight - rect.top + POPOVER_GAP_PX }),
        maxHeight: Math.min(POPOVER_MAX_HEIGHT_PX, flip ? below : above),
      });
    };
    updatePosition();
    window.addEventListener("resize", updatePosition);
    return () => window.removeEventListener("resize", updatePosition);
  }, [openKey, menuOpen]);

  if (!entries.length) return null;

  const openAction = (key: string) => {
    identityAtOpen.current = draftIdentity;
    setOpenKey(key);
  };

  const choose = (entry: ComposerActionEntry) => {
    setMenuOpen(false);
    openAction(entry.key);
  };

  const handleResult = (result: ActionResult) => {
    const effect = actionEffect("composerAction", result);
    if (effect.kind === "insert") {
      if (onInsert(effect.text, identityAtOpen.current)) setAnnouncement(`Added text from ${open?.title ?? "plugin"}.`);
      close();
    } else if (effect.kind === "attach") {
      if (onAttach(fileFrom(result as Extract<ActionResult, { kind: "attach" }>), identityAtOpen.current)) setAnnouncement(`Attached ${effect.name}.`);
      close();
    } else if (effect.kind === "select-conversation") {
      onOpenConversation(effect.conversationId);
      close();
    }
  };

  const triggers = overflow ? (
    <button
      ref={overflowRef}
      id="composer-plugin-actions"
      type="button"
      aria-label="Plugin actions"
      title="Plugin actions"
      aria-haspopup="menu"
      aria-expanded={menuOpen || !!openKey}
      aria-controls={menuOpen ? "composer-plugin-actions-menu" : openKey ? POPOVER_ID : undefined}
      onClick={() => setMenuOpen(value => !value)}
    >
      <OverflowIcon size={16} strokeWidth={1.75} aria-hidden />
    </button>
  ) : entries.map(entry => {
    const Icon = pluginIcon(entry.icon);
    const label = `${entry.title} (${entry.pluginName})`;
    return <button
      key={entry.key}
      ref={node => { if (node) triggerRefs.current.set(entry.key, node); else triggerRefs.current.delete(entry.key); }}
      type="button"
      data-composer-action={entry.key}
      aria-label={label}
      title={label}
      aria-haspopup="dialog"
      aria-expanded={openKey === entry.key}
      aria-controls={openKey === entry.key ? POPOVER_ID : undefined}
      onClick={() => (openKey === entry.key ? setOpenKey(undefined) : openAction(entry.key))}
    >
      <Icon size={16} strokeWidth={1.75} aria-hidden />
    </button>;
  });

  return <span ref={anchorRef} className="composer-action-anchor" data-composer-action-anchor>
    {triggers}
    {overflow && menuOpen && createPortal(<div id="composer-plugin-actions-menu" ref={menuRef} className="composer-plugin-actions-menu" role="menu" aria-label="Plugin actions" onKeyDown={onMenuKeyDown} style={position}>
      {plugins.filter(plugin => entries.some(entry => entry.pluginId === plugin.id)).map(plugin => {
        const labelId = `composer-action-group-${domId(plugin.id)}`;
        return <div key={plugin.id} role="group" aria-labelledby={labelId} data-plugin-id={plugin.id}>
          <div id={labelId} data-menu-group-label className="message-actions-group-label">{plugin.name}</div>
          {entries.filter(entry => entry.pluginId === plugin.id).map(entry => {
            const Icon = pluginIcon(entry.icon);
            return <button key={entry.key} type="button" role="menuitem" data-composer-action={entry.key} onClick={() => choose(entry)}>
              <Icon size={16} strokeWidth={1.75} aria-hidden />
              <span>{entry.title}</span>
            </button>;
          })}
        </div>;
      })}
    </div>, document.body)}
    <span id="composer-action-announcer" className="sr-only" role="status" aria-live="polite" aria-atomic="true">{announcement}</span>
    {open && openPlugin && createPortal(<div ref={popoverRef} id={POPOVER_ID} className="composer-action-popover" role="dialog" aria-label={`${open.title} (${open.pluginName})`} data-composer-action-popover={open.key} style={position}>
      <PluginSurface
        plugin={openPlugin}
        surface="composerAction"
        surfaceId={open.actionId}
        title={open.title}
        conversationId={conversationId}
        compact
        request={calls.render}
        act={calls.action}
        reload={calls.reload}
        onOpenSettings={() => { setOpenKey(undefined); onOpenSettings(openPlugin.id); }}
        onRemove={() => { setOpenKey(undefined); onRemove(openPlugin.id); }}
        onClose={close}
        onActionResult={handleResult}
      />
    </div>, document.body)}
  </span>;
}
