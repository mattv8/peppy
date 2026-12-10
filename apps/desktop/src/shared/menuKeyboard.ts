import type { KeyboardEvent } from "react";

const MENU_ITEM = "[role=menuitem]";
const NAVIGATION_KEYS = ["ArrowDown", "ArrowUp", "Home", "End"] as const;

export type MenuKeyOptions = {
  /** Menu item selector. Defaults to `[role=menuitem]`. */
  itemSelector?: string;
  /** Keys that move focus between items. Defaults to arrows, Home and End. */
  navigationKeys?: readonly string[];
  /** Escape closes the menu. The caller decides how focus and propagation are handled. */
  onEscape?(event: KeyboardEvent<HTMLElement>): void;
  /** Tab leaves the menu. */
  onTab?(): void;
};

/**
 * Keyboard handling for a `role="menu"` element whose `onKeyDown` is this handler. Arrow keys
 * wrap around the menu items; Home and End jump to the first and last item.
 */
export function handleMenuKeyDown(event: KeyboardEvent<HTMLElement>, options: MenuKeyOptions = {}): void {
  const { itemSelector = MENU_ITEM, navigationKeys = NAVIGATION_KEYS, onEscape, onTab } = options;
  if (event.key === "Escape") {
    onEscape?.(event);
    return;
  }
  if (event.key === "Tab") {
    onTab?.();
    return;
  }
  if (!navigationKeys.includes(event.key)) return;
  const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(itemSelector));
  const index = items.indexOf(document.activeElement as HTMLElement);
  event.preventDefault();
  const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : index + (event.key === "ArrowDown" ? 1 : -1);
  items[(next + items.length) % items.length]?.focus();
}
