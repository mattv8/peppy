import type { ConversationSource } from "@peppy/generated/conversation";
import { NetworkGlyph } from "@peppy/desktop-ui";
import { useEffect, useLayoutEffect, useRef, useState, type FocusEvent, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";
import { networkAccountStatus, networkRouteDetail } from "./networkConversation";

/** Header pill that says where a network conversation comes from. */
export function NetworkBadge({ source }: { source: ConversationSource }) {
  const account = source.accountLabel ? ` account ${source.accountLabel}` : "";
  return <span id="conversation-network-badge" data-network={source.network} title={`Synced from ${source.label}${account}`}>
    <NetworkGlyph network={source.network} />
    {source.label}
  </span>;
}

function toolbarNextFocusable(trigger: HTMLButtonElement | null): HTMLElement | null {
  const toolbar = trigger?.closest<HTMLElement>("#composer-toolbar");
  if (!toolbar || !trigger) return null;
  const controls = Array.from(toolbar.querySelectorAll<HTMLElement>("button:not([disabled]):not([aria-disabled='true']), [href], input, select, textarea"));
  return controls[controls.indexOf(trigger) + 1] ?? null;
}

/** Composer route and account status details for a network conversation. */
export function NetworkRoute({ source, onSignIn }: { source: ConversationSource; onSignIn: () => void }) {
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState<{ left: number; bottom: number; width: number }>();
  const trigger = useRef<HTMLButtonElement>(null);
  const popup = useRef<HTMLDivElement>(null);
  const keyboardOpen = useRef(false);
  const status = networkAccountStatus(source.accountState);
  const signedOut = source.accountState === "logged_out" || source.accountState === "bad_credentials";
  const name = `${source.label}${source.accountLabel ? ` ${source.accountLabel}` : ""}${status ? `, ${status}` : ""}`;
  const detail = networkRouteDetail(source.accountState, source.label) ?? "Account status is unavailable.";
  useLayoutEffect(() => {
    if (!open) return;
    const reposition = () => {
      const rect = trigger.current?.getBoundingClientRect();
      if (!rect) return;
      const width = Math.min(300, window.innerWidth - 16);
      setPosition({ width, left: Math.max(8, Math.min(rect.left, window.innerWidth - width - 8)), bottom: window.innerHeight - rect.top + 8 });
    };
    const scroll = (event: Event) => {
      if (!(event.target instanceof Node && popup.current?.contains(event.target))) reposition();
    };
    reposition();
    window.addEventListener("resize", reposition);
    document.addEventListener("scroll", scroll, true);
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(reposition);
    if (trigger.current) observer?.observe(trigger.current);
    return () => { window.removeEventListener("resize", reposition); document.removeEventListener("scroll", scroll, true); observer?.disconnect(); };
  }, [open]);
  useLayoutEffect(() => {
    if (open && keyboardOpen.current) {
      (popup.current?.querySelector<HTMLButtonElement>("button") ?? popup.current)?.focus();
      keyboardOpen.current = false;
    }
  }, [open]);
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!trigger.current?.contains(event.target as Node) && !popup.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [open]);
  const handleBlur = (event: FocusEvent<HTMLElement>) => {
    const next = event.relatedTarget as Node | null;
    if (!trigger.current?.contains(next) && !popup.current?.contains(next)) setOpen(false);
  };
  const handleKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key !== "Escape" || !open) return;
    event.preventDefault();
    event.stopPropagation();
    setOpen(false);
    trigger.current?.focus();
  };
  const dot = status && <span data-route-status-dot data-account-state={source.accountState} aria-hidden="true" />;
  return <div id="network-route" role="group" aria-label="Sends through" data-network={source.network} data-account-state={source.accountState}>
    <button ref={trigger} type="button" data-gateway-picker-trigger aria-label={name} title={name} aria-haspopup="dialog" aria-expanded={open} aria-controls={open ? "network-route-details" : undefined} onBlur={handleBlur} onKeyDown={handleKeyDown} onMouseDown={(event) => {
      if (event.button === 0) { event.preventDefault(); trigger.current?.focus(); }
    }} onClick={(event) => {
      keyboardOpen.current = !open && event.detail === 0;
      setOpen(!open);
    }}>
      <span data-route-badge="network"><NetworkGlyph network={source.network} /><span data-route-label>{source.label}</span></span>
      {source.accountLabel && <span data-route-badge="account">{source.accountLabel}</span>}
      {dot}
    </button>
    {open && createPortal(<div ref={popup} id="network-route-details" data-gateway-picker-popup role="dialog" tabIndex={-1} aria-labelledby="network-route-details-title" aria-describedby="network-route-details-description" style={position} onMouseDown={(event) => event.preventDefault()} onBlur={handleBlur} onKeyDown={(event) => {
      handleKeyDown(event);
      if (event.key === "Tab") {
        event.preventDefault();
        const next = event.shiftKey ? trigger.current : toolbarNextFocusable(trigger.current) ?? trigger.current;
        setOpen(false);
        next?.focus();
      }
    }}>
      <strong id="network-route-details-title"><span>{source.label}</span>{source.accountLabel && <><span aria-hidden="true"> · </span><span>{source.accountLabel}</span></>}</strong>
      {status && <span data-network-route-status>{dot}{status}</span>}
      <span id="network-route-details-description">{detail}</span>
      {signedOut && <button type="button" className="secondary-button" onClick={onSignIn}>Sign in again</button>}
    </div>, trigger.current?.closest(".theme-light, .theme-dark, .theme-system") ?? document.body)}
  </div>;
}
