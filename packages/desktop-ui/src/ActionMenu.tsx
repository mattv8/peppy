import { useEffect, useLayoutEffect, useRef, type KeyboardEvent, type ReactPortal } from "react";
import { createPortal } from "react-dom";
import type { LucideIcon } from "lucide-react";
import "./ConversationRowMenu.css";

const VIEWPORT_MARGIN = 8;
const MENU_GAP = 4;
const THEME_SHELL = ".theme-light, .theme-dark, .theme-system";

/** A mouse right-click opens at the pointer; the keyboard, the ⋯ button and touch open under the ⋯. */
export type ActionMenuAnchor = { kind: "point"; x: number; y: number } | { kind: "button"; element: HTMLElement };
export type ActionMenuDismissal = "escape" | "tab" | "outside";
export type ActionMenuItem = { action: string; label: string; Icon: LucideIcon; opensDialog?: boolean; /** Keeps the item's button, and its focus, when the action changes in place (Pin becoming Unpin). Defaults to the action. */ slot?: string; disabledReason?: string };
export type ActionMenuEntry<T extends ActionMenuItem = ActionMenuItem> = T | "separator";
export type ActionMenuProps<T extends ActionMenuItem = ActionMenuItem> = {
  id: string;
  label: string;
  entries: ActionMenuEntry<T>[];
  anchor: ActionMenuAnchor;
  /** The row's ⋯ button. Presses on it are not outside presses, and the menu portals into its theme shell. */
  trigger: HTMLElement;
  noteId: string;
  /** While set, every item is disabled and this text shows at the top and describes each item. */
  unavailableReason?: string;
  focusLast?: boolean;
  restoreFocusOnEscape?: boolean;
  /** Tab closes the menu and leaves focus on the trigger, so the browser's Tab continues from there. The row menu does not set it. */
  restoreFocusOnTab?: boolean;
  onSelect(item: T): void;
  onDismiss(reason: ActionMenuDismissal): void;
  rootAttributes?: Record<`data-${string}`, string>;
  itemAttribute?: `data-${string}`;
};

const clamp = (value: number, min: number, max: number) => Math.max(min, Math.min(value, max));
/** At the pointer (flipping left or up when it would overflow) or right-aligned under the ⋯ (flipping above), then clamped to the viewport. */
export function actionMenuPosition(anchor: ActionMenuAnchor, width: number, height: number): { left: number; top: number } {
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

export function ActionMenu<T extends ActionMenuItem>({ id, label, entries, anchor, trigger, noteId, unavailableReason, focusLast = false, restoreFocusOnEscape = false, restoreFocusOnTab = false, onSelect, onDismiss, rootAttributes, itemAttribute = "data-action-menu-item" }: ActionMenuProps<T>): ReactPortal {
  const menuRef = useRef<HTMLDivElement>(null);
  const latest = useRef({ onSelect, onDismiss });
  useLayoutEffect(() => { latest.current = { onSelect, onDismiss }; });
  const itemButtons = () => Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? []);
  // Global pause wins. Otherwise the first disabled item's reason is shown once at the top, and items sharing it describe it there.
  const firstDisabledReason = entries.find((entry): entry is T => entry !== "separator" && Boolean(entry.disabledReason))?.disabledReason;
  const globalNote = unavailableReason || undefined;
  const noteReason = globalNote ?? firstDisabledReason;
  // Re-measure when the note or the items change the menu's size; focus stays where it is.
  const contentKey = [noteReason ?? "", ...entries.map((entry) => entry === "separator" ? "-" : `${entry.label}:${entry.disabledReason ?? ""}`)].join("\n");
  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!menu) return;
    const { left, top } = actionMenuPosition(anchor, menu.offsetWidth, menu.offsetHeight);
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
      if (restoreFocusOnEscape) trigger.focus({ preventScroll: true });
      latest.current.onDismiss("escape");
      return;
    }
    if (event.key === "Tab") {
      // No preventDefault: the browser's Tab moves on from wherever focus is. Focus is on the trigger when the caller asks for it.
      event.stopPropagation();
      if (restoreFocusOnTab) trigger.focus({ preventScroll: true });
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
  return createPortal(<div {...rootAttributes} ref={menuRef} id={id} data-action-menu role="menu" aria-label={label} onKeyDown={onKeyDown} onContextMenu={(event) => event.preventDefault()}>
    {noteReason && <><div id={noteId} data-action-menu-note role="none">{noteReason}</div><div role="separator" /></>}
    {entries.map((entry, index) => {
      if (entry === "separator") return <div key={`separator-${index}`} role="separator" />;
      // A distinct reason from the note gets its own hidden description; the note's own reason points at the note.
      const ownNote = Boolean(globalNote) || entry.disabledReason === noteReason;
      return <button
        key={entry.slot ?? entry.action} type="button" role="menuitem" tabIndex={-1}
        {...{ [itemAttribute]: entry.action }}
        aria-haspopup={entry.opensDialog ? "dialog" : undefined}
        aria-disabled={globalNote || entry.disabledReason ? true : undefined}
        aria-describedby={globalNote || (entry.disabledReason && ownNote) ? noteId : entry.disabledReason ? `${noteId}-${entry.action}` : undefined}
        onPointerMove={(event) => { if (document.activeElement !== event.currentTarget) event.currentTarget.focus({ preventScroll: true }); }}
        onClick={() => { if (!globalNote && !entry.disabledReason) latest.current.onSelect(entry); }}
      ><entry.Icon size={14} aria-hidden /><span>{entry.label}</span>{entry.disabledReason && !globalNote && !ownNote && <span id={`${noteId}-${entry.action}`} className="sr-only">{entry.disabledReason}</span>}</button>;
    })}
  </div>, trigger.closest<HTMLElement>(THEME_SHELL) ?? document.body);
}
