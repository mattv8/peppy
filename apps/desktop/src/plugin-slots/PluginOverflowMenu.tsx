import { useEffect, useRef, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";
import { pluginIcon } from "@peppy/desktop-ui/plugin-ui";
import "./plugin-slots.css";
import type { PluginViewEntry } from "./pluginSlots";

export type PluginOverflowMenuProps = {
  entries: PluginViewEntry[];
  /** The More button. The menu opens beside it in the rail, or below it in the title bar. */
  anchor: HTMLElement;
  onSelect(target: PluginViewEntry["target"]): void;
  /** Escape or an outside click. Focus is already back on the anchor when this runs for Escape. */
  onClose(): void;
};

const ITEM = "[role=menuitem]";
const GAP_PX = 6;

/** Where the menu sits, from the anchor: beside the rail, or under the title bar. */
function placement(anchor: HTMLElement): { left: number; top: number } {
  const box = anchor.getBoundingClientRect();
  return anchor.closest("#desktop-rail")
    ? { left: box.right + GAP_PX, top: box.top }
    : { left: box.left, top: box.bottom + GAP_PX };
}

/** Plugin views beyond the navigation limit. Keyboard: arrows, Home and End move; Escape closes and returns focus. */
export function PluginOverflowMenu({ entries, anchor, onSelect, onClose }: PluginOverflowMenuProps) {
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    menuRef.current?.querySelector<HTMLElement>(ITEM)?.focus();
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!menuRef.current?.contains(target) && !anchor.contains(target)) onClose();
    };
    document.addEventListener("pointerdown", onPointerDown);
    return () => document.removeEventListener("pointerdown", onPointerDown);
  }, [anchor, onClose]);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      anchor.focus();
      onClose();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLElement>(ITEM) ?? []);
    const index = items.indexOf(document.activeElement as HTMLElement);
    event.preventDefault();
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : index + (event.key === "ArrowDown" ? 1 : -1);
    items[(next + items.length) % items.length]?.focus();
  };

  return createPortal(
    <div ref={menuRef} id="rail-plugin-overflow-menu" className="rail-plugin-overflow-menu" role="menu" aria-label="More plugin views" style={placement(anchor)} onKeyDown={onKeyDown}>
      {entries.map(entry => {
        const Icon = pluginIcon(entry.icon);
        return <button key={entry.target} type="button" role="menuitem" data-rail-plugin-view={`${entry.pluginId}/${entry.viewId}`} onClick={() => onSelect(entry.target)}>
          <Icon size={16} strokeWidth={1.75} aria-hidden />
          <span>{`${entry.title} (${entry.pluginName})`}</span>
        </button>;
      })}
    </div>,
    document.body,
  );
}
