import type { ReactNode } from "react";
import { useLayoutEffect, useRef } from "react";
import { ExternalLink, Maximize2, Minus, MessageSquarePlus, PanelLeft, Square, User, X } from "lucide-react";

export function detectPlatform(): "macos" | "windows" | "linux" {
  if (typeof navigator === "undefined") return "linux";
  const source = navigator.platform ?? navigator.userAgent;
  return /Mac/.test(source) ? "macos" : /Win/.test(source) ? "windows" : "linux";
}

const logoUrl = new URL("./assets/peppy-logo-coral.svg", import.meta.url).href;

export function AppTitlebar({
  onMinimize,
  onMaximize,
  onClose,
  platform,
  nativeWindowControls = false,
  isComposer = false,
  title,
  status,
  onToggleSidebar,
  sidebarExpanded,
  sidebarControls,
  sidebarLabel = "Toggle conversation list",
  onNewMessage,
  newMessageDisabled = false,
  navigation,
  search,
  viewSwitch,
  actions,
  accountUrl,
}: {
  onMinimize?(): void;
  onMaximize?(): void;
  onClose?(): void;
  platform?: "macos" | "windows" | "linux";
  nativeWindowControls?: boolean;
  isComposer?: boolean;
  title?: string;
  status?: ReactNode;
  onToggleSidebar?(): void;
  sidebarExpanded?: boolean;
  sidebarControls?: string;
  sidebarLabel?: string;
  onNewMessage?(): void;
  newMessageDisabled?: boolean;
  navigation?: ReactNode;
  search?: ReactNode;
  viewSwitch?: ReactNode;
  actions?: ReactNode;
  /** Hosted account website. The host decides when to pass it; the composer never shows it. */
  accountUrl?: string;
}) {
  const titlebarRef = useRef<HTMLElement>(null);
  const macos = (platform ?? detectPlatform()) === "macos";
  const hasSearch = Boolean(search);
  const renderedNavigation = !isComposer && navigation;
  useLayoutEffect(() => {
    const titlebar = titlebarRef.current;
    if (isComposer || !hasSearch || !titlebar || typeof ResizeObserver === "undefined") return;
    const previousHeight = titlebar.style.getPropertyValue("--peppy-active-titlebar-height");
    const updateHeight = () => {
      const height = `${titlebar.getBoundingClientRect().height}px`;
      if (titlebar.style.getPropertyValue("--peppy-active-titlebar-height") !== height) {
        titlebar.style.setProperty("--peppy-active-titlebar-height", height);
      }
    };
    const observer = new ResizeObserver(updateHeight);
    observer.observe(titlebar);
    updateHeight();
    return () => {
      observer.disconnect();
      if (previousHeight) titlebar.style.setProperty("--peppy-active-titlebar-height", previousHeight);
      else titlebar.style.removeProperty("--peppy-active-titlebar-height");
    };
  }, [hasSearch, isComposer]);
  return (
    <header
      id="desktop-titlebar"
      ref={titlebarRef}
      className="titlebar"
      data-tauri-drag-region
      role="banner"
      aria-label="Peppy title bar"
      data-composer={isComposer || undefined}
      data-navigation-placement={renderedNavigation ? (macos ? "trailing" : "leading") : undefined}
    >
      {!macos && renderedNavigation}
      {macos && nativeWindowControls ? <div
        id="window-controls"
        className="window-controls window-controls-macos"
        data-native-window-controls
        aria-hidden="true"
        data-tauri-drag-region
      /> : macos && (onClose || onMinimize || onMaximize) && <div
        id="window-controls"
        className="window-controls window-controls-macos"
        role="toolbar"
        aria-label="Window controls"
      >
        {onClose && <button
          type="button"
          className="traffic-light traffic-light-close"
          aria-label={isComposer ? "Close composer" : "Close window"}
          title={isComposer ? "Close composer" : "Close window"}
          onClick={onClose}
        >
          <X size={10} strokeWidth={1.75} aria-hidden />
        </button>}
        {onMinimize && <button
          type="button"
          className="traffic-light traffic-light-minimize"
          aria-label="Minimize window"
          title="Minimize window"
          onClick={onMinimize}
          disabled={isComposer}
          aria-hidden={isComposer || undefined}
          tabIndex={isComposer ? -1 : undefined}
        ><Minus size={10} strokeWidth={1.75} aria-hidden /></button>}
        {onMaximize && <button
          type="button"
          className="traffic-light traffic-light-maximize"
          aria-label="Maximize window"
          title="Maximize window"
          onClick={onMaximize}
          disabled={isComposer}
          aria-hidden={isComposer || undefined}
          tabIndex={isComposer ? -1 : undefined}
        ><Maximize2 size={10} strokeWidth={2} aria-hidden /></button>}
      </div>}
      {!isComposer && (onToggleSidebar || onNewMessage || actions) && <div id="titlebar-actions" role="toolbar" aria-label="Conversation controls">
        {onToggleSidebar && <button
          type="button"
          data-action="toggle-sidebar"
          aria-label={sidebarLabel}
          title={sidebarLabel}
          aria-expanded={sidebarExpanded}
          aria-controls={sidebarControls}
          onClick={onToggleSidebar}
        ><PanelLeft size={16} strokeWidth={1.75} aria-hidden /></button>}
        {onNewMessage && <button
          type="button"
          data-action="new-message"
          aria-label="New conversation"
          title="New conversation"
          disabled={newMessageDisabled}
          onClick={onNewMessage}
        ><MessageSquarePlus size={16} strokeWidth={1.75} aria-hidden /></button>}
        {actions}
      </div>}
      <span className="titlebar-product" aria-hidden>
        <img src={logoUrl} alt="" draggable={false} />
      </span>
      {!isComposer && search}
      {(!search || isComposer) && <strong className="titlebar-wordmark" data-tauri-drag-region>
        {isComposer ? (
          <b className="titlebar-conversation-title">
            {title ?? "Compose message"}
          </b>
        ) : "Peppy"}
      </strong>}
      <div className="titlebar-spacer" data-tauri-drag-region />
      {isComposer && viewSwitch && <div id="titlebar-view-switch" className="titlebar-view-switch">{viewSwitch}</div>}
      {status && <div id="titlebar-status" className="titlebar-status">{status}</div>}
      {!isComposer && accountUrl && <a
        id="titlebar-account-link"
        href={accountUrl}
        target="_blank"
        rel="noopener noreferrer"
        title="Manage your account"
      >
        <User size={16} strokeWidth={1.75} aria-hidden />
        <span className="titlebar-account-label">Account</span>
        <span className="sr-only"> (opens in a new tab)</span>
        <ExternalLink className="titlebar-account-external" size={12} strokeWidth={1.75} aria-hidden />
      </a>}
      {!macos && (onClose || (!isComposer && (onMinimize || onMaximize))) && <div
        id="window-controls"
        className="window-controls window-controls-windows"
        role="toolbar"
        aria-label="Window controls"
      >
        {!isComposer && (
          <>
            {onMinimize && <button
              type="button"
              aria-label="Minimize window"
              title="Minimize window"
              onClick={onMinimize}
            >
              <Minus size={10} strokeWidth={1.75} aria-hidden />
            </button>}
            {onMaximize && <button
              type="button"
              id="window-maximize"
              aria-label="Maximize window"
              title="Maximize window"
              onClick={onMaximize}
            >
              <Square size={10} strokeWidth={1.75} aria-hidden />
            </button>}
          </>
        )}
        {onClose && <button
          type="button"
          aria-label={isComposer ? "Close composer" : "Close window"}
          title={isComposer ? "Close composer" : "Close window"}
          onClick={onClose}
          className="close-button"
        >
          <X size={10} strokeWidth={1.75} aria-hidden />
        </button>}
      </div>}
      {macos && renderedNavigation}
    </header>
  );
}
