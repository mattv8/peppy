import { useEffect, useLayoutEffect, useRef, type KeyboardEvent, type ReactPortal } from "react";
import { createPortal } from "react-dom";
import type { LucideIcon } from "lucide-react";
import "./ConversationRowMenu.css";

export const CONVERSATION_ROW_MENU_ID = "conversation-row-menu";
const CONVERSATION_ROW_MENU_NOTE_ID = "conversation-row-menu-note";
const VIEWPORT_MARGIN = 8;
const MENU_GAP = 4;
const THEME_SHELL = ".theme-light, .theme-dark, .theme-system";

export type ConversationRowMenuAction = "pin" | "unpin" | "archive" | "restore" | "spam" | "not-spam";
export type ConversationRowMenuItem = {
  action: ConversationRowMenuAction; label: string; Icon: LucideIcon; opensDialog: boolean;
  /** Keeps the item's button, and its focus, when the action changes in place (Pin becoming Unpin). Defaults to the action. */
  slot?: string;
};
export type ConversationRowMenuEntry = ConversationRowMenuItem | "separator";
/** A mouse right-click opens at the pointer; the keyboard, the ⋯ button and touch open under the ⋯. */
export type ConversationRowMenuAnchor = { kind: "point"; x: number; y: number } | { kind: "button"; element: HTMLElement };
export type ConversationRowMenuDismissal = "escape" | "tab" | "outside";

export type ConversationRowMenuProps = {
  conversationId: string;
  conversationName: string;
  entries: ConversationRowMenuEntry[];
  anchor: ConversationRowMenuAnchor;
  /** The row's ⋯ button. Presses on it are not outside presses, and the menu portals into its theme shell. */
  trigger: HTMLElement;
  /** While set, every item is disabled and this text shows at the top and describes each item. */
  unavailableReason?: string;
  focusLast?: boolean;
  onSelect(item: ConversationRowMenuItem): void;
  onDismiss(reason: ConversationRowMenuDismissal): void;
};

const clamp = (value: number, min: number, max: number) => Math.max(min, Math.min(value, max));

/** At the pointer (flipping left or up when it would overflow) or right-aligned under the ⋯ (flipping above), then clamped to the viewport. */
export function conversationRowMenuPosition(anchor: ConversationRowMenuAnchor, width: number, height: number): { left: number; top: number } {
  const right = window.innerWidth - VIEWPORT_MARGIN;
  const bottom = window.innerHeight - VIEWPORT_MARGIN;
  let left: number;
  let top: number;
  if (anchor.kind === "point") {
    left = anchor.x + width > right ? anchor.x - width : anchor.x;
    top = anchor.y + height > bottom ? anchor.y - height : anchor.y;
  } else {
    const button = anchor.element.getBoundingClientRect();
    left = button.right - width;
    top = button.bottom + MENU_GAP + height > bottom ? button.top - MENU_GAP - height : button.bottom + MENU_GAP;
  }
  return { left: clamp(left, VIEWPORT_MARGIN, right - width), top: clamp(top, VIEWPORT_MARGIN, bottom - height) };
}

function nextIndex(key: string, current: number, count: number): number | undefined {
  if (key === "Home") return 0;
  if (key === "End") return count - 1;
  if (key === "ArrowDown") return current < 0 ? 0 : (current + 1) % count;
  if (key === "ArrowUp") return current < 0 ? count - 1 : (current - 1 + count) % count;
  return undefined;
}

export function ConversationRowMenu({ conversationId, conversationName, entries, anchor, trigger, unavailableReason, focusLast = false, onSelect, onDismiss }: ConversationRowMenuProps): ReactPortal {
  const menuRef = useRef<HTMLDivElement>(null);
  const latest = useRef({ onSelect, onDismiss });
  useLayoutEffect(() => {
    latest.current = { onSelect, onDismiss };
  });
  const itemButtons = () => Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? []);

  // Re-measure when the note or the items change the menu's size; focus stays where it is.
  const contentKey = [unavailableReason ?? "", ...entries.map((entry) => (entry === "separator" ? "-" : entry.label))].join("\n");

  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!menu) return;
    const { left, top } = conversationRowMenuPosition(anchor, menu.offsetWidth, menu.offsetHeight);
    menu.style.left = `${left}px`;
    menu.style.top = `${top}px`;
  }, [anchor, contentKey]);

  useLayoutEffect(() => {
    const buttons = itemButtons();
    // preventScroll: a scroll event would dismiss the menu it just opened. No ring for a menu opened with the mouse.
    (focusLast ? buttons[buttons.length - 1] : buttons[0])?.focus({ preventScroll: true, focusVisible: anchor.kind !== "point" });
  }, [anchor, focusLast]);

  useEffect(() => {
    const dismissOutside = (event: Event) => {
      const target = event.target;
      if (target instanceof Node && (menuRef.current?.contains(target) || trigger.contains(target))) return;
      latest.current.onDismiss("outside");
    };
    const dismiss = () => latest.current.onDismiss("outside");
    document.addEventListener("pointerdown", dismissOutside, true);
    document.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("blur", dismiss);
    return () => {
      document.removeEventListener("pointerdown", dismissOutside, true);
      document.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("blur", dismiss);
    };
  }, [trigger]);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      latest.current.onDismiss("escape");
      return;
    }
    if (event.key === "Tab") {
      // No preventDefault: the parent focuses the ⋯ and the browser's Tab moves on from there.
      event.stopPropagation();
      latest.current.onDismiss("tab");
      return;
    }
    const buttons = itemButtons();
    const next = nextIndex(event.key, buttons.indexOf(document.activeElement as HTMLButtonElement), buttons.length);
    if (next === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    buttons[next]?.focus();
  };

  return createPortal(
    <div
      ref={menuRef}
      id={CONVERSATION_ROW_MENU_ID}
      data-conversation-menu-for={conversationId}
      role="menu"
      aria-label={`Actions for ${conversationName}`}
      onKeyDown={onKeyDown}
      onContextMenu={(event) => event.preventDefault()}
    >
      {unavailableReason && <>
        <div id={CONVERSATION_ROW_MENU_NOTE_ID} role="none">{unavailableReason}</div>
        <div role="separator" />
      </>}
      {entries.map((entry, index) => entry === "separator"
        ? <div key={`separator-${index}`} role="separator" />
        : <button
          key={entry.slot ?? entry.action}
          type="button"
          role="menuitem"
          tabIndex={-1}
          data-conversation-menu-action={entry.action}
          aria-haspopup={entry.opensDialog ? "dialog" : undefined}
          aria-disabled={unavailableReason ? true : undefined}
          aria-describedby={unavailableReason ? CONVERSATION_ROW_MENU_NOTE_ID : undefined}
          onPointerMove={(event) => { if (document.activeElement !== event.currentTarget) event.currentTarget.focus({ preventScroll: true }); }}
          onClick={() => { if (!unavailableReason) latest.current.onSelect(entry); }}
        >
          <entry.Icon size={14} aria-hidden />
          <span>{entry.label}</span>
        </button>)}
    </div>,
    trigger.closest<HTMLElement>(THEME_SHELL) ?? document.body,
  );
}
