import type { ReactNode } from "react";
import { NavButtons, type NavigationExtraItem, type NavigationOverflowTarget, type NavigationTarget } from "./NavButtons";
import { StatusPopover, type PanelStatus } from "./StatusPopover";

export function Panel({
  children,
  activeView,
  onView,
  status,
  onToggleList,
  listCollapsed,
  threadListId,
  notificationUnread = 0,
  contactsPending = 0,
  extraItems,
}: {
  children?: ReactNode;
  activeView: NavigationTarget;
  onView(view: NavigationTarget | NavigationOverflowTarget): void;
  status?: PanelStatus;
  onToggleList?(): void;
  listCollapsed?: boolean;
  threadListId?: string;
  notificationUnread?: number;
  contactsPending?: number;
  extraItems?: NavigationExtraItem[];
}) {
  return (
    <aside id="desktop-rail" aria-label="Navigation rail">
      <NavButtons
        orientation="rail"
        activeView={activeView}
        onView={onView}
        onToggleList={onToggleList}
        listCollapsed={listCollapsed}
        threadListId={threadListId}
        notificationUnread={notificationUnread}
        contactsPending={contactsPending}
        extraItems={extraItems}
      />
      <div className="rail-spacer" />
      {status && <StatusPopover tone={status.tone} summary={status.summary}>{status.details}</StatusPopover>}
      {children}
    </aside>
  );
}
