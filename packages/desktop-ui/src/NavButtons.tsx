import type { ReactElement, ReactNode } from "react";
import { Bell, MessageCircle, Settings, Users } from "lucide-react";

export type NavigationView = "conversations" | "notifications" | "settings" | "contacts";
export type NavigationTarget = NavigationView | `plugin:${string}`;
export type NavigationItem = { id: string; label: string; icon: ReactNode; badge?: number };
/** The More button for plugin views that do not fit the navigation. Only this id is non-plugin. */
export type NavigationOverflowTarget = "plugin-overflow";
export type NavigationExtraItem = Omit<NavigationItem, "id"> & { id: `plugin:${string}` | NavigationOverflowTarget };
export type NavigationPosition = "side-rail" | "title-bar";
export function isNavigationPosition(value: unknown): value is NavigationPosition {
  return value === "side-rail" || value === "title-bar";
}

export function NavButtons({
  orientation,
  activeView,
  onView,
  onToggleList,
  listCollapsed,
  threadListId,
  notificationUnread = 0,
  contactsPending = 0,
  extraItems = [],
}: {
  orientation: "rail" | "titlebar";
  activeView: NavigationTarget;
  onView(view: NavigationTarget | NavigationOverflowTarget): void;
  onToggleList?(): void;
  listCollapsed?: boolean;
  threadListId?: string;
  notificationUnread?: number;
  contactsPending?: number;
  extraItems?: NavigationExtraItem[];
}): ReactElement {
  const iconSize = orientation === "rail" ? 20 : 16;
  return <nav id={orientation === "titlebar" ? "titlebar-navigation" : undefined} aria-label="Main navigation" data-orientation={orientation}>
    <button
      type="button"
      data-rail-item="conversations"
      aria-label="Conversations"
      title="Conversations"
      aria-current={activeView === "conversations" ? "page" : undefined}
      aria-expanded={activeView === "conversations" ? !listCollapsed : undefined}
      aria-controls={activeView === "conversations" ? threadListId : undefined}
      onClick={() => activeView === "conversations" ? onToggleList?.() : onView("conversations")}
    >
      <MessageCircle size={iconSize} strokeWidth={1.75} aria-hidden />
    </button>
    <button type="button" data-rail-item="contacts" aria-label={contactsPending ? `Contacts, ${contactsPending} pending` : "Contacts"} title="Contacts" aria-current={activeView === "contacts" ? "page" : undefined} onClick={() => onView("contacts")}>
      <Users size={iconSize} strokeWidth={1.75} aria-hidden />
      {contactsPending > 0 && <span className="rail-notif-badge" aria-hidden>{contactsPending > 99 ? "99+" : contactsPending}</span>}
    </button>
    <button
      type="button"
      data-rail-item="notifications"
      aria-label={notificationUnread ? `Notifications, ${notificationUnread} unread` : "Notifications"}
      title="Notifications"
      aria-current={activeView === "notifications" ? "page" : undefined}
      onClick={() => onView("notifications")}
    >
      <Bell size={iconSize} strokeWidth={1.75} aria-hidden />
      {notificationUnread > 0 && <span className="rail-notif-badge" aria-hidden>{notificationUnread > 99 ? "99+" : notificationUnread}</span>}
    </button>
    {extraItems.map(item => <button key={item.id} type="button" data-rail-item={item.id} aria-label={item.label} title={item.label} aria-current={activeView === item.id ? "page" : undefined} onClick={() => onView(item.id)}>
      {item.icon}
      {item.badge !== undefined && item.badge > 0 && <span className="rail-notif-badge" aria-hidden>{item.badge > 99 ? "99+" : item.badge}</span>}
    </button>)}
    <button
      type="button"
      data-rail-item="settings"
      aria-label="Settings"
      title="Settings"
      aria-current={activeView === "settings" ? "page" : undefined}
      onClick={() => onView("settings")}
    >
      <Settings size={iconSize} strokeWidth={1.75} aria-hidden />
    </button>
  </nav>;
}
