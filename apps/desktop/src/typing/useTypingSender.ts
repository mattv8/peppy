import { useEffect, useRef, useState } from "react";
import type { DesktopBridge } from "@peppy/desktop-ui/bridge-contracts";
import { COMPOSER_TEXTAREA_ID } from "@peppy/desktop-ui";
import { LAYOUT_KEY, readShareTyping } from "../shell/layout-persistence";

const REFRESH_MS = 3_200;
const IDLE_STOP_MS = 6_000;

type TypingSenderInput = {
  bridge: DesktopBridge;
  conversationId?: string;
  current: boolean;
  existing: boolean;
  sendSupported: boolean;
  readOnly: boolean;
  visible: boolean;
  sharingEnabled: boolean;
  /** False for a group that is not live: typing is sent only to one-to-one chats and live groups. Defaults to true. */
  groupAllowsTyping?: boolean;
};

export function useTypingSender(input: TypingSenderInput) {
  const [state, setState] = useState<"idle" | "active" | "suppressed">("idle");
  const activeConversationId = useRef<string | undefined>(undefined);
  const refreshTimer = useRef<number | undefined>(undefined);
  const idleTimer = useRef<number | undefined>(undefined);
  const lastInputAt = useRef(0);
  const lastStartAt = useRef(0);
  const inputRef = useRef(input);
  inputRef.current = input;

  const clearTimers = () => {
    if (refreshTimer.current !== undefined) window.clearInterval(refreshTimer.current);
    if (idleTimer.current !== undefined) window.clearTimeout(idleTimer.current);
    refreshTimer.current = undefined;
    idleTimer.current = undefined;
  };

  const stop = () => {
    const conversationId = activeConversationId.current;
    if (!conversationId) { setState("idle"); return; }
    activeConversationId.current = undefined;
    clearTimers();
    setState("idle");
    void inputRef.current.bridge.send_typing?.({ conversationId, state: "stopped" }).catch(() => undefined);
  };

  const canSend = () => {
    const { bridge, conversationId, current, existing, sendSupported, readOnly, visible, sharingEnabled, groupAllowsTyping = true } = inputRef.current;
    // Recheck persisted sharing because another window may have changed it.
    return Boolean(bridge.send_typing && conversationId && current && existing && sendSupported && !readOnly && visible && sharingEnabled && groupAllowsTyping && readShareTyping() && document.visibilityState === "visible");
  };

  const start = (conversationId: string) => {
    lastStartAt.current = Date.now();
    void inputRef.current.bridge.send_typing?.({ conversationId, state: "started" }).catch(() => undefined);
  };

  const refresh = () => {
    const conversationId = activeConversationId.current;
    if (!conversationId || !canSend()) return stop();
    if (Date.now() - lastInputAt.current >= REFRESH_MS) {
      if (refreshTimer.current !== undefined) window.clearInterval(refreshTimer.current);
      refreshTimer.current = undefined;
      return;
    }
    start(conversationId);
  };

  const noteInput = (text: string) => {
    if (!text.trim()) return stop();
    if (!canSend()) { setState("suppressed"); return; }
    const conversationId = inputRef.current.conversationId;
    if (!conversationId) return;
    lastInputAt.current = Date.now();
    if (!activeConversationId.current) {
      activeConversationId.current = conversationId;
      setState("active");
      start(conversationId);
      refreshTimer.current = window.setInterval(refresh, REFRESH_MS);
    } else if (refreshTimer.current === undefined) {
      if (Date.now() - lastStartAt.current >= REFRESH_MS) start(conversationId);
      refreshTimer.current = window.setInterval(refresh, REFRESH_MS);
    }
    if (idleTimer.current !== undefined) window.clearTimeout(idleTimer.current);
    idleTimer.current = window.setTimeout(stop, IDLE_STOP_MS);
  };

  useEffect(() => {
    const stopWhenHidden = () => {
      if (document.visibilityState === "hidden") stop();
    };
    const stopWhenSharingDisabled = (event: StorageEvent) => {
      if (event.key === LAYOUT_KEY && !readShareTyping()) stop();
    };
    const stopOnComposerBlur = (event: FocusEvent) => {
      if ((event.target as HTMLElement | null)?.id === COMPOSER_TEXTAREA_ID) stop();
    };
    window.addEventListener("blur", stop);
    window.addEventListener("pagehide", stop);
    window.addEventListener("storage", stopWhenSharingDisabled);
    document.addEventListener("visibilitychange", stopWhenHidden);
    document.addEventListener("focusout", stopOnComposerBlur);
    return () => {
      window.removeEventListener("blur", stop);
      window.removeEventListener("pagehide", stop);
      window.removeEventListener("storage", stopWhenSharingDisabled);
      document.removeEventListener("visibilitychange", stopWhenHidden);
      document.removeEventListener("focusout", stopOnComposerBlur);
      stop();
    };
  }, [input.conversationId, input.current, input.existing, input.sendSupported, input.readOnly, input.visible, input.sharingEnabled, input.bridge]);

  return { noteInput, noteSend: stop, state };
}
