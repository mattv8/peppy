import { useEffect, useRef, useState, type KeyboardEvent, type ReactElement, type ReactNode } from "react";
import { CircleAlert, MoreHorizontal, Puzzle, RotateCw, Settings, TriangleAlert, X } from "lucide-react";
import type { StopReason, SurfaceKind } from "@peppy/generated/plugins";
import { BusyIndicator } from "../BusyIndicator";
import { domId, frameIds } from "./domId";
import { errorCodeText, stopReasonText } from "./frameCopy";
import { isPluginIconSrc } from "./icons";
import "./plugin-ui.css";

export type PluginFrameStatus = "idle" | "loading" | "ready" | "stopped" | "error";

export type PluginFrameProps = {
  pluginId: string;
  pluginName: string;
  pluginAuthor?: string;
  /** Package icon as a `data:` URL. Puzzle is drawn when absent or invalid. */
  pluginIconDataUrl?: string;
  surface: SurfaceKind;
  surfaceId: string;
  title: string;
  compact?: boolean;
  status: PluginFrameStatus;
  stopReason?: StopReason;
  errorCode?: string;
  onReload(): void;
  onOpenSettings(): void;
  onRemove(): void;
  /** Only the message action and composer action popovers have a close button. */
  onClose?(): void;
  /**
   * `settings`: the settings card owns the section and its hooks; the frame draws only the heading row
   * (16px icon, `h2#settings-plugin-<domId>-title`, Plugin badge, menu) and the body.
   */
  variant?: "surface" | "settings";
  children?: ReactNode;
};

const MENU_ITEM_SELECTOR = "[role='menuitem']";
const FOCUSABLE_SELECTOR = "button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex='-1'])";

/** Host-drawn wrapper for every plugin surface. Plugin content renders only in the body. */
export function PluginFrame(props: PluginFrameProps): ReactElement {
  const { pluginId, pluginName, pluginAuthor, pluginIconDataUrl, surface, surfaceId, title, compact, status, stopReason, errorCode, onReload, onOpenSettings, onRemove, onClose, variant = "surface", children } = props;
  const ids = frameIds(pluginId, surface, surfaceId);
  const [menuOpen, setMenuOpen] = useState(false);
  const menuButtonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const openFocused = useRef(false);
  const Title = surface === "view" ? "h1" : "h2";
  const state = status === "idle" ? "loading" : status;
  const settled = status === "ready" || status === "stopped" || status === "error";

  // ux.md §5: a view or tab takes focus on open at its title. A popover moves focus into its body once the body has settled.
  useEffect(() => {
    if (openFocused.current || surface === "settings") return;
    if (surface === "view" || surface === "conversationTab") {
      openFocused.current = true;
      titleRef.current?.focus();
      return;
    }
    if (!settled) {
      titleRef.current?.focus();
      return;
    }
    openFocused.current = true;
    const first = bodyRef.current?.querySelector<HTMLElement>(FOCUSABLE_SELECTOR);
    (first ?? titleRef.current)?.focus();
  }, [surface, settled]);

  useEffect(() => {
    if (!menuOpen) return;
    menuRef.current?.querySelector<HTMLButtonElement>(MENU_ITEM_SELECTOR)?.focus();
    const closeOnOutside = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && (menuRef.current?.contains(target) || menuButtonRef.current?.contains(target))) return;
      setMenuOpen(false);
    };
    document.addEventListener("pointerdown", closeOnOutside);
    return () => document.removeEventListener("pointerdown", closeOnOutside);
  }, [menuOpen]);

  const closeMenu = (returnFocus: boolean) => {
    setMenuOpen(false);
    if (returnFocus) menuButtonRef.current?.focus();
  };

  const onMenuKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>(MENU_ITEM_SELECTOR) ?? []);
    const current = items.indexOf(document.activeElement as HTMLButtonElement);
    if (event.key === "Escape") {
      event.preventDefault();
      closeMenu(true);
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      items[(current + 1) % items.length]?.focus();
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      items[(current - 1 + items.length) % items.length]?.focus();
    } else if (event.key === "Home") {
      event.preventDefault();
      items[0]?.focus();
    } else if (event.key === "End") {
      event.preventDefault();
      items[items.length - 1]?.focus();
    }
  };

  const runMenuItem = (action: () => void) => {
    setMenuOpen(false);
    action();
  };

  const iconSrc = isPluginIconSrc(pluginIconDataUrl) ? pluginIconDataUrl : undefined;
  const settingsTitleId = `settings-plugin-${domId(pluginId)}-title`;
  const body = (
    <div ref={bodyRef} className="plugin-frame-body plugin-ui" data-plugin-frame-body="">
      {status === "ready" ? children : renderState(status, pluginName, stopReason, errorCode, ids.frameId, onReload)}
    </div>
  );

  if (variant === "settings") {
    return (
      <>
        <div className="settings-heading-row plugin-settings-heading" data-plugin-frame-header="">
          {iconSrc ? (
            <img className="plugin-icon" src={iconSrc} alt="" width={16} height={16} />
          ) : (
            <span className="plugin-icon plugin-icon-fallback" aria-hidden="true">
              <Puzzle size={16} strokeWidth={1.75} aria-hidden />
            </span>
          )}
          <h2 ref={titleRef} id={settingsTitleId} className="plugin-frame-title" data-plugin-frame-title="" tabIndex={-1}>
            {title}
          </h2>
          <span className="plugin-frame-badge" data-plugin-frame-badge="" title={`Made by ${pluginAuthor ?? pluginName}, not by Peppy`}>
            Plugin
          </span>
          <span className="settings-heading-end" />
          <button ref={menuButtonRef} id={ids.menuButtonId} type="button" className="plugin-frame-icon-button" data-plugin-frame-menu-button="" aria-label={`${pluginName} options`} aria-haspopup="menu" aria-expanded={menuOpen} aria-controls={menuOpen ? ids.menuId : undefined} onClick={() => setMenuOpen(open => !open)}>
            <MoreHorizontal size={16} strokeWidth={1.75} aria-hidden />
          </button>
        </div>
        {menuOpen ? (
          <div ref={menuRef} id={ids.menuId} className="plugin-frame-menu" data-plugin-frame-menu="" role="menu" aria-label={`${pluginName} options`} onKeyDown={onMenuKeyDown}>
            <button type="button" role="menuitem" data-plugin-frame-action="reload" onClick={() => runMenuItem(onReload)}>
              <RotateCw size={14} strokeWidth={1.75} aria-hidden />
              <span>Reload</span>
            </button>
            <hr />
            <button type="button" role="menuitem" data-plugin-frame-action="remove" className="plugin-frame-menu-danger" onClick={() => runMenuItem(onRemove)}>
              <span>Remove plugin…</span>
            </button>
          </div>
        ) : null}
        {body}
      </>
    );
  }

  return (
    <section
      id={ids.frameId}
      className="plugin-frame"
      data-plugin-frame={pluginId}
      data-plugin-surface={surface}
      data-plugin-state={state}
      data-plugin-density={compact ? "compact" : undefined}
      aria-labelledby={ids.titleId}
    >
      <div className="plugin-frame-header" data-plugin-frame-header="">
        {iconSrc ? (
          <img className="plugin-icon" src={iconSrc} alt="" width={16} height={16} />
        ) : (
          <span className="plugin-icon plugin-icon-fallback" aria-hidden="true">
            <Puzzle size={16} strokeWidth={1.75} aria-hidden />
          </span>
        )}
        <div className="plugin-frame-heading" data-plugin-frame-heading="">
          <Title ref={titleRef} id={ids.titleId} className="plugin-frame-title" data-plugin-frame-title="" tabIndex={-1}>
            {title}
          </Title>
          {pluginName !== title ? <span className="plugin-frame-source" data-plugin-frame-source="">{pluginName}</span> : null}
        </div>
        <span className="plugin-frame-badge" data-plugin-frame-badge="" title={`Made by ${pluginAuthor ?? pluginName}, not by Peppy`}>
          Plugin
        </span>
        <button
          ref={menuButtonRef}
          id={ids.menuButtonId}
          type="button"
          className="plugin-frame-icon-button"
          data-plugin-frame-menu-button=""
          aria-label={`${pluginName} options`}
          aria-haspopup="menu"
          aria-expanded={menuOpen}
          aria-controls={menuOpen ? ids.menuId : undefined}
          onClick={() => setMenuOpen(open => !open)}
        >
          <MoreHorizontal size={16} strokeWidth={1.75} aria-hidden />
        </button>
        {onClose ? (
          <button type="button" className="plugin-frame-icon-button" data-plugin-frame-close="" aria-label="Close" onClick={onClose}>
            <X size={14} strokeWidth={1.75} aria-hidden />
          </button>
        ) : null}
      </div>
      {menuOpen ? (
        <div ref={menuRef} id={ids.menuId} className="plugin-frame-menu" data-plugin-frame-menu="" role="menu" aria-label={`${pluginName} options`} onKeyDown={onMenuKeyDown}>
          <button type="button" role="menuitem" data-plugin-frame-action="reload" onClick={() => runMenuItem(onReload)}>
            <RotateCw size={14} strokeWidth={1.75} aria-hidden />
            <span>Reload</span>
          </button>
          <button type="button" role="menuitem" data-plugin-frame-action="settings" onClick={() => runMenuItem(onOpenSettings)}>
            <Settings size={14} strokeWidth={1.75} aria-hidden />
            <span>Plugin settings</span>
          </button>
          <hr />
          <button type="button" role="menuitem" data-plugin-frame-action="remove" className="plugin-frame-menu-danger" onClick={() => runMenuItem(onRemove)}>
            <span>Remove plugin…</span>
          </button>
        </div>
      ) : null}
      {body}
    </section>
  );
}

function renderState(status: PluginFrameStatus, pluginName: string, stopReason: StopReason | undefined, errorCode: string | undefined, frameId: string, onReload: () => void): ReactElement | null {
  if (status === "idle") return null;
  if (status === "loading") {
    return (
      <div className="plugin-frame-state" data-plugin-frame-status="loading">
        <BusyIndicator id={`${frameId}-loading`} label="Loading…" />
      </div>
    );
  }
  if (status === "stopped") {
    return (
      <div className="plugin-frame-state" data-plugin-frame-status="stopped" role="alert">
        <TriangleAlert size={20} strokeWidth={1.75} aria-hidden className="plugin-frame-state-icon" data-tone="warning" />
        <strong>{`${pluginName} stopped`}</strong>
        <p>{stopReasonText(stopReason)}</p>
        <button type="button" className="secondary-button" data-plugin-frame-reload="" onClick={onReload}>Reload</button>
      </div>
    );
  }
  return (
    <div className="plugin-frame-state" data-plugin-frame-status="error" role="alert">
      <CircleAlert size={20} strokeWidth={1.75} aria-hidden className="plugin-frame-state-icon" data-tone="error" />
      <strong>{`${pluginName} couldn't show this`}</strong>
      <p>{errorCodeText(errorCode)}</p>
      <details>
        <summary>Details</summary>
        <p>{`Error code: ${errorCode ?? "unavailable"}`}</p>
      </details>
      <button type="button" className="secondary-button" data-plugin-frame-reload="" onClick={onReload}>Reload</button>
    </div>
  );
}
