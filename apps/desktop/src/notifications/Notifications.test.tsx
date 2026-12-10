import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { dismissibleNotifications, NotificationsView } from "./Notifications";
import { notificationKey } from "./notificationSections";
import { TOAST_DISMISS_MS } from "../notices/useNoticeDismissal";
import type { MirroredNotification, NotificationTarget } from "../bridge/bridge";

const POSTED_AT = Date.now();

const notification = (sourceDeviceId: string, packageName = "chat", overrides: Partial<MirroredNotification> = {}): MirroredNotification => ({
  target: { sourceDeviceId, notificationKey: `key-${sourceDeviceId}`, lifetime: "one" },
  packageName,
  appName: "Chat",
  title: `Title ${sourceDeviceId}`,
  text: "A readable notification body",
  postedAt: POSTED_AT,
  dismissible: true,
  seen: false,
  dismissalPending: false,
  ...overrides,
});

const props = (notifications: MirroredNotification[]) => ({
  notifications,
  filters: [],
  sources: [{ id: "phone-a", name: "Pixel" }, { id: "phone-b", name: "Tablet" }],
  locked: false,
  onDismiss: vi.fn(),
  onMute: vi.fn(),
  onSeen: vi.fn().mockResolvedValue(undefined),
  onCopyOneTimeCode: vi.fn().mockResolvedValue(undefined),
  onSettings: vi.fn(),
  onManageApps: vi.fn(),
  onDismissMany: vi.fn().mockResolvedValue(undefined),
  query: "",
  onClearQuery: vi.fn(),
  appFilter: null,
  onAppFilter: vi.fn(),
  displayTitle: (title: string) => title,
  onDismissActionNotice: vi.fn(),
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  localStorage.removeItem("peppy.notifications.v1");
  Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
});

describe("NotificationsView", () => {
  it("shows the action notice toast only while unlocked", () => {
    const notice = { kind: "error" as const, message: "Could not dismiss notification. offline" };
    const { rerender } = render(<NotificationsView {...props([])} actionNotice={notice} />);
    expect(document.getElementById("notifications-action-notice")).toHaveTextContent(notice.message);
    rerender(<NotificationsView {...props([])} locked actionNotice={notice} />);
    expect(document.getElementById("notifications-action-notice")).toBeNull();
  });

  it("auto-dismisses an info notice even while the view keeps re-rendering", () => {
    vi.useFakeTimers();
    try {
      const notice = { kind: "info" as const, message: "This notification is no longer available." };
      const view = props([notification("phone-a")]);
      const { rerender } = render(<NotificationsView {...view} actionNotice={notice} />);
      act(() => { vi.advanceTimersByTime(TOAST_DISMISS_MS - 1000); });
      rerender(<NotificationsView {...view} query="" actionNotice={notice} />);
      act(() => { vi.advanceTimersByTime(1000); });
      expect(view.onDismissActionNotice).toHaveBeenCalledOnce();
    } finally {
      vi.useRealTimers();
    }
  });

  it("focuses and highlights only the exact tuple before reporting success without marking it seen", () => {
    vi.useFakeTimers();
    const scroll = vi.fn();
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scroll });
    const target = { sourceDeviceId: "phone-a", notificationKey: "shared", lifetime: "one" };
    const view = props([
      notification("phone-b", "chat", { target: { ...target, sourceDeviceId: "phone-b" } }),
      notification("phone-a", "chat", { target: { ...target, lifetime: "two" } }),
      notification("phone-a", "chat", { target }),
    ]);
    const onFocusResult = vi.fn(() => {
      expect(screen.getAllByRole("article")[2]).toHaveFocus();
      expect(screen.getAllByRole("article")[2]).toHaveAttribute("data-activation-highlight", "true");
    });
    render(<NotificationsView {...view} focusRequest={{ requestId: "first", target }} onFocusResult={onFocusResult} />);
    expect(onFocusResult).toHaveBeenCalledWith("first", true);
    expect(scroll).toHaveBeenCalledWith({ block: "nearest", behavior: "instant" });
    expect(scroll.mock.contexts[0]).toBe(screen.getAllByRole("article")[2]);
    expect(view.onSeen).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(1600));
    expect(screen.getAllByRole("article")[2]).not.toHaveAttribute("data-activation-highlight");
  });

  it("waits while locked or no ready request is supplied and rejects replacement lifetimes and muted rows", () => {
    const item = notification("phone-a");
    const view = props([item]);
    const onFocusResult = vi.fn();
    const request = { requestId: "missing", target: { ...item.target, lifetime: "obsolete" } };
    const { rerender } = render(<NotificationsView {...view} onFocusResult={onFocusResult} />);
    expect(onFocusResult).not.toHaveBeenCalled();
    rerender(<NotificationsView {...view} locked focusRequest={request} onFocusResult={onFocusResult} />);
    expect(onFocusResult).not.toHaveBeenCalled();
    rerender(<NotificationsView {...view} focusRequest={request} onFocusResult={onFocusResult} />);
    expect(onFocusResult).toHaveBeenLastCalledWith("missing", false);
    rerender(<NotificationsView {...view} filters={[{ sourceDeviceId: "phone-a", packageName: "chat", appName: "Chat", muted: true }]} focusRequest={{ requestId: "muted", target: item.target }} onFocusResult={onFocusResult} />);
    expect(onFocusResult).toHaveBeenLastCalledWith("muted", false);
  });

  it("restarts repeated activations and clears highlights on supersession and unmount", () => {
    vi.useFakeTimers();
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
    const first = notification("phone-a");
    const second = notification("phone-b");
    const view = props([first, second]);
    const { rerender, unmount } = render(<NotificationsView {...view} focusRequest={{ requestId: "one", target: first.target }} />);
    act(() => vi.advanceTimersByTime(1000));
    rerender(<NotificationsView {...view} focusRequest={{ requestId: "two", target: first.target }} />);
    act(() => vi.advanceTimersByTime(600));
    expect(screen.getAllByRole("article")[0]).toHaveAttribute("data-activation-highlight", "true");
    rerender(<NotificationsView {...view} focusRequest={{ requestId: "three", target: second.target }} />);
    expect(screen.getAllByRole("article")[0]).not.toHaveAttribute("data-activation-highlight");
    expect(screen.getAllByRole("article")[1]).toHaveFocus();
    const activeRow = screen.getAllByRole("article")[1];
    unmount();
    expect(activeRow).not.toHaveAttribute("data-activation-highlight");
    act(() => vi.advanceTimersByTime(1600));
    expect(activeRow).not.toHaveAttribute("data-activation-highlight");
  });

  it("defers a valid locked request and focuses its exact row after unlock", () => {
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
    const item = notification("phone-a");
    const view = props([notification("phone-b"), item]);
    const focusRequest = { requestId: "unlock", target: item.target };
    const onFocusResult = vi.fn();
    const { rerender } = render(<NotificationsView {...view} locked focusRequest={focusRequest} onFocusResult={onFocusResult} />);
    expect(screen.queryByRole("article")).not.toBeInTheDocument();
    expect(onFocusResult).not.toHaveBeenCalled();

    rerender(<NotificationsView {...view} focusRequest={focusRequest} onFocusResult={onFocusResult} />);
    const row = screen.getByRole("article", { name: /Title phone-a/ });
    expect(row).toHaveFocus();
    expect(row).toHaveAttribute("data-activation-highlight", "true");
    expect(onFocusResult).toHaveBeenCalledExactlyOnceWith("unlock", true);
  });

  it.each(["lock", "withdrawal", "removal", "replacement", "mute"] as const)(
    "clears an active highlight on %s without focusing a replacement",
    (transition) => {
      vi.useFakeTimers();
      const scroll = vi.fn();
      Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scroll });
      const item = notification("phone-a");
      const view = props([item]);
      const focusRequest = { requestId: "active", target: item.target };
      const onFocusResult = vi.fn();
      const { rerender } = render(<NotificationsView {...view} focusRequest={focusRequest} onFocusResult={onFocusResult} />);
      const row = screen.getByRole("article");
      expect(row).toHaveAttribute("data-activation-highlight", "true");
      act(() => vi.advanceTimersByTime(500));

      rerender(<NotificationsView
        {...view}
        locked={transition === "lock"}
        focusRequest={transition === "withdrawal" ? undefined : focusRequest}
        notifications={transition === "removal" ? [] : transition === "replacement"
          ? [notification("phone-a", "chat", { target: { ...item.target, lifetime: "replacement" } })]
          : view.notifications}
        filters={transition === "mute" ? [{ sourceDeviceId: "phone-a", packageName: "chat", appName: "Chat", muted: true }] : []}
        onFocusResult={onFocusResult}
      />);

      expect(row).not.toHaveAttribute("data-activation-highlight");
      expect(scroll).toHaveBeenCalledTimes(1);
      if (transition === "removal" || transition === "replacement" || transition === "mute") {
        expect(onFocusResult).toHaveBeenLastCalledWith("active", false);
      } else {
        expect(onFocusResult).toHaveBeenCalledExactlyOnceWith("active", true);
      }
      if (transition === "replacement") {
        const replacement = screen.getByRole("article");
        expect(replacement).not.toBe(row);
        expect(replacement).not.toHaveFocus();
        expect(replacement).not.toHaveAttribute("data-activation-highlight");
      }
      act(() => vi.advanceTimersByTime(1600));
      expect(row).not.toHaveAttribute("data-activation-highlight");
      expect(document.querySelector('[data-activation-highlight="true"]')).toBeNull();
    },
  );

  it("does not refocus or extend the highlight when only the result callback identity changes", () => {
    vi.useFakeTimers();
    const scroll = vi.fn();
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scroll });
    const item = notification("phone-a");
    const view = props([item]);
    const focusRequest = { requestId: "stable", target: item.target };
    const onFocusResult = vi.fn();
    const { rerender } = render(<NotificationsView {...view} focusRequest={focusRequest} onFocusResult={onFocusResult} />);
    const row = screen.getByRole("article");
    act(() => vi.advanceTimersByTime(1000));
    const mute = screen.getByRole("button", { name: "Mute Chat" });
    mute.focus();
    const nextResult = vi.fn();
    rerender(<NotificationsView {...view} focusRequest={focusRequest} onFocusResult={nextResult} />);

    expect(mute).toHaveFocus();
    expect(scroll).toHaveBeenCalledTimes(1);
    expect(onFocusResult).toHaveBeenCalledExactlyOnceWith("stable", true);
    expect(nextResult).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(599));
    expect(row).toHaveAttribute("data-activation-highlight", "true");
    act(() => vi.advanceTimersByTime(1));
    expect(row).not.toHaveAttribute("data-activation-highlight");
  });

  it("keeps same-package apps isolated by phone and hides only the muted source", () => {
    const view = props([notification("phone-a"), notification("phone-b")]);
    const { rerender } = render(<NotificationsView {...view} />);
    expect(screen.getByRole("article", { name: /Title phone-a/ })).toBeInTheDocument();
    expect(screen.getByRole("article", { name: /Title phone-b/ })).toBeInTheDocument();
    rerender(<NotificationsView {...view} filters={[{ sourceDeviceId: "phone-a", packageName: "chat", appName: "Chat", muted: true }]} />);
    expect(screen.queryByRole("article", { name: /Title phone-a/ })).not.toBeInTheDocument();
    expect(screen.getByRole("article", { name: /Title phone-b/ })).toBeInTheDocument();
  });

  it("hides pending notifications behind the waiting control and keeps refused ones visible", () => {
    render(<NotificationsView {...props([
      notification("phone-a", "chat", { dismissalPending: true }),
      notification("phone-b", "mail", { dismissible: false, dismissalPending: true }),
    ])} />);
    expect(screen.queryByRole("article", { name: /Title phone-a/ })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "1 waiting for phone" })).toBeVisible();
    const refused = screen.getByRole("article", { name: /Title phone-b/ });
    expect(refused).toHaveAttribute("data-dismiss-state", "refused");
    expect(screen.queryByRole("button", { name: /Dismiss Title phone-b/ })).not.toBeInTheDocument();
    expect(refused).toHaveTextContent("Can't be dismissed. Chat now keeps it pinned on your phone.");
  });

  it("reveals locked waiting rows from the waiting control without a Dismiss button", () => {
    render(<NotificationsView {...props([notification("phone-a", "chat", { dismissalPending: true }), notification("phone-b", "mail")])} />);
    fireEvent.click(screen.getByRole("button", { name: "1 waiting for phone" }));
    const group = document.getElementById("notifications-waiting-groups")!;
    expect(group).toHaveAttribute("data-waiting-groups", "count");
    const waiting = within(group).getByRole("article");
    expect(waiting).toHaveAttribute("data-dismiss-state", "pending");
    expect(within(waiting).queryByRole("button", { name: /^Dismiss / })).not.toBeInTheDocument();
    expect(within(waiting).getByRole("button", { name: "Mute Chat" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "1 waiting for phone" })).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("article", { name: /Title phone-b/ })).toBeInTheDocument();
  });

  it("shows a failed dismissal in its row with Try again", () => {
    const onRetryDismiss = vi.fn();
    const failed = notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "failed", lifetime: "one" } });
    render(<NotificationsView
      {...props([failed])}
      failures={new Map([[notificationKey(failed.target), { message: "Peppy couldn't save this.", canRetry: true }]])}
      onRetryDismiss={onRetryDismiss}
    />);
    const row = screen.getByRole("article");
    expect(row).toHaveAttribute("data-dismiss-state", "failed");
    expect(row).toHaveAttribute("data-row-reason", "local-failure");
    expect(screen.getByRole("alert")).toHaveTextContent("Couldn't dismiss. Peppy couldn't save this.");
    fireEvent.click(screen.getByRole("button", { name: "Try again to dismiss Title phone-a from Chat" }));
    expect(onRetryDismiss).toHaveBeenCalledWith(notificationKey(failed.target));
  });

  it("groups a blocked phone's waiting rows under its banner, not under the waiting control", () => {
    const blocked = notification("phone-a", "chat", { dismissalPending: true });
    const other = notification("phone-b", "mail", { dismissalPending: true });
    render(<NotificationsView
      {...props([blocked, other])}
      dismissalBlocks={[{ sourceDeviceId: "phone-a", reason: "notificationAccessOff", observedAtMs: Date.now() - 120_000 }]}
    />);
    const banner = document.getElementById("phone-blocker-phone_2d_a")!;
    expect(banner).toHaveAttribute("data-blocker-reason", "notificationAccessOff");
    expect(banner).toHaveTextContent("Notification access is off on Pixel");
    expect(screen.getByRole("button", { name: "1 waiting for phone" })).toBeVisible();
    fireEvent.click(document.getElementById("phone-blocker-phone_2d_a-toggle")!);
    const group = document.getElementById("notifications-hidden-phone_2d_a")!;
    expect(group).toHaveAttribute("data-hidden-source", "blocker");
    expect(within(group).getByRole("article")).toHaveAttribute("data-dismiss-state", "pending");
    expect(document.querySelectorAll("#notifications-hidden-phone_2d_a")).toHaveLength(1);
    expect(document.getElementById("notifications-blocker-groups")).toContainElement(group);
  });

  it("collapses three or more blocked phones into one grouped banner", () => {
    const sources = [{ id: "phone-a", name: "Pixel" }, { id: "phone-b", name: "Tablet" }, { id: "phone-c", name: "Work" }];
    render(<NotificationsView
      {...props(["phone-a", "phone-b", "phone-c"].map(id => notification(id, "chat", { dismissalPending: true })))}
      sources={sources}
      dismissalBlocks={[
        { sourceDeviceId: "phone-a", reason: "mirroringOff", observedAtMs: Date.now() },
        { sourceDeviceId: "phone-b", reason: "waitingForWifi", observedAtMs: Date.now() },
        { sourceDeviceId: "phone-c", reason: "mirroringOff", observedAtMs: Date.now() },
      ]}
    />);
    const group = document.getElementById("phone-blockers-group")!;
    expect(group).toHaveAttribute("data-phone-blocker-group", "3");
    expect(group).toHaveTextContent("3 phones can't clear notifications");
    expect(document.getElementById("phone-blockers-list")).not.toBeVisible();
    fireEvent.click(document.getElementById("phone-blockers-group-toggle")!);
    expect(document.querySelectorAll("#phone-blockers-list > [data-phone-blocker]")).toHaveLength(3);
  });

  it("shows no banner for a blocked phone with nothing waiting, and leaves it out of the grouped count", () => {
    const { rerender } = render(<NotificationsView
      {...props([notification("phone-a")])}
      dismissalBlocks={[{ sourceDeviceId: "phone-a", reason: "mirroringOff", observedAtMs: Date.now() }]}
    />);
    expect(document.getElementById("notifications-phone-blockers")).toBeNull();

    const sources = [{ id: "phone-a", name: "Pixel" }, { id: "phone-b", name: "Tablet" }, { id: "phone-c", name: "Work" }];
    rerender(<NotificationsView
      {...props(["phone-a", "phone-b"].map(id => notification(id, "chat", { dismissalPending: true })))}
      sources={sources}
      dismissalBlocks={[
        { sourceDeviceId: "phone-a", reason: "mirroringOff", observedAtMs: Date.now() },
        { sourceDeviceId: "phone-b", reason: "mirroringOff", observedAtMs: Date.now() },
        { sourceDeviceId: "phone-c", reason: "mirroringOff", observedAtMs: Date.now() },
      ]}
    />);
    expect(document.getElementById("phone-blockers-group")).toBeNull();
    expect(document.querySelectorAll("[data-phone-blocker]")).toHaveLength(2);
    expect(document.querySelector("[data-phone-blocker-group]")).toBeNull();
  });

  it("ignores blocks for phones that are not known gateways", () => {
    render(<NotificationsView
      {...props([notification("phone-a")])}
      dismissalBlocks={[{ sourceDeviceId: "unknown-phone", reason: "mirroringOff", observedAtMs: Date.now() }]}
    />);
    expect(document.getElementById("notifications-phone-blockers")).toBeNull();
  });

  it("announces a show and a hide of the waiting group through the action announcer, not the search status", async () => {
    render(<NotificationsView {...props([notification("phone-a", "chat", { dismissalPending: true })])} />);
    fireEvent.click(screen.getByRole("button", { name: "1 waiting for phone" }));
    await waitFor(() => expect(document.getElementById("notifications-action-announcer")).toHaveTextContent("1 waiting notifications shown at the top of the list. They can't be undone."));
    expect(document.getElementById("notifications-announcer")).toBeEmptyDOMElement();
    fireEvent.click(screen.getByRole("button", { name: "1 waiting for phone" }));
    await waitFor(() => expect(document.getElementById("notifications-action-announcer")).toHaveTextContent("Waiting notifications hidden."));
  });

  it("keeps the search status in the announcer and only that", () => {
    render(<NotificationsView {...props([notification("phone-a")])} query="Title" />);
    expect(document.getElementById("notifications-announcer")).toHaveTextContent("1 notifications match “Title”");
    expect(document.getElementById("notifications-action-announcer")).toBeEmptyDOMElement();
  });

  it("re-announces a repeated message by clearing the action announcer before setting it again", async () => {
    const view = props([]);
    const { rerender } = render(<NotificationsView {...view} announcement={{ seq: 1, text: "Dismissed notification." }} />);
    await waitFor(() => expect(document.getElementById("notifications-action-announcer")).toHaveTextContent("Dismissed notification."));
    rerender(<NotificationsView {...view} announcement={{ seq: 2, text: "Dismissed notification." }} />);
    expect(document.getElementById("notifications-action-announcer")).toBeEmptyDOMElement();
    await waitFor(() => expect(document.getElementById("notifications-action-announcer")).toHaveTextContent("Dismissed notification."));
  });

  it("gives every aria-controls in the waiting and blocker controls a target in the page", () => {
    const sources = [{ id: "phone-a", name: "Pixel" }, { id: "phone-b", name: "Tablet" }, { id: "phone-c", name: "Work" }];
    render(<NotificationsView
      {...props(["phone-a", "phone-b", "phone-c"].map(id => notification(id, "chat", { dismissalPending: true })))}
      sources={sources}
      dismissalBlocks={[
        { sourceDeviceId: "phone-a", reason: "mirroringOff", observedAtMs: Date.now() },
        { sourceDeviceId: "phone-b", reason: "waitingForWifi", observedAtMs: Date.now() },
      ]}
    />);
    fireEvent.click(document.querySelector<HTMLElement>("#notifications-pending-toggle")!);
    const controls = [...document.querySelectorAll<HTMLElement>("[aria-controls]")];
    expect(controls.length).toBeGreaterThanOrEqual(3);
    for (const control of controls) {
      expect(document.getElementById(control.getAttribute("aria-controls")!), control.id).not.toBeNull();
    }
  });

  it("moves focus to the first row when the waiting control's count reaches zero while focus is on it", () => {
    const waiting = notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "waiting", lifetime: "one" }, dismissalPending: true });
    const normal = notification("phone-b", "mail", { target: { sourceDeviceId: "phone-b", notificationKey: "normal", lifetime: "one" } });
    const { rerender } = render(<NotificationsView {...props([waiting, normal])} />);
    document.querySelector<HTMLElement>("#notifications-pending-toggle")!.focus();
    rerender(<NotificationsView {...props([normal])} />);
    expect(document.querySelector("[data-notification-key='normal']")).toHaveFocus();
  });

  it("does not move focus when the waiting count reaches zero after focus left the control", () => {
    const waiting = notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "waiting", lifetime: "one" }, dismissalPending: true });
    const normal = notification("phone-b", "mail", { target: { sourceDeviceId: "phone-b", notificationKey: "normal", lifetime: "one" } });
    const { rerender } = render(<NotificationsView {...props([waiting, normal])} />);
    const toggle = document.querySelector<HTMLElement>("#notifications-pending-toggle")!;
    toggle.focus();
    toggle.blur();
    rerender(<NotificationsView {...props([normal])} />);
    expect(document.activeElement).toBe(document.body);
  });

  it("moves focus to the neighbouring row when a failed row's Try again runs", () => {
    const first = notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "first", lifetime: "one" } });
    const second = notification("phone-a", "mail", { target: { sourceDeviceId: "phone-a", notificationKey: "second", lifetime: "one" } });
    const failures = new Map([[notificationKey(first.target), { message: "Peppy couldn't save this.", canRetry: true }]]);
    const view = props([first, second]);
    const onRetryDismiss = vi.fn();
    const { rerender } = render(<NotificationsView {...view} failures={failures} onRetryDismiss={onRetryDismiss} />);
    fireEvent.click(within(screen.getAllByRole("article")[0]).getByRole("button", { name: /Try again/ }));
    expect(onRetryDismiss).toHaveBeenCalledWith(notificationKey(first.target));
    rerender(<NotificationsView {...view} failures={failures} onRetryDismiss={onRetryDismiss} hiddenKeys={new Set([notificationKey(first.target)])} />);
    expect(screen.getByRole("article")).toHaveFocus();
    expect(screen.getByRole("article")).toHaveAttribute("data-notification-key", "second");
  });

  it("moves focus to the neighbouring row when a bulk notice's Try again runs", () => {
    const first = notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "first", lifetime: "one" } });
    const second = notification("phone-a", "mail", { target: { sourceDeviceId: "phone-a", notificationKey: "second", lifetime: "one" } });
    const onAction = vi.fn();
    const view = props([first, second]);
    const notice = { kind: "error" as const, message: "Couldn't dismiss 1 notification.", keys: [notificationKey(first.target)], action: { label: "Try again", onAction } };
    const { rerender } = render(<NotificationsView {...view} actionNotice={notice} />);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(onAction).toHaveBeenCalledOnce();
    rerender(<NotificationsView {...view} actionNotice={undefined} hiddenKeys={new Set([notificationKey(first.target)])} />);
    expect(screen.getByRole("article")).toHaveFocus();
  });

  it("keeps a bulk notice's Try again disabled, with the paused description, while writes are paused", () => {
    const notice = { kind: "error" as const, message: "Couldn't dismiss 2 notifications.", keys: [], action: { label: "Try again", onAction: vi.fn() } };
    render(<NotificationsView {...props([notification("phone-a")])} actionNotice={notice} writesPaused />);
    const action = screen.getByRole("button", { name: "Try again" });
    expect(action).toBeDisabled();
    expect(action).toHaveAttribute("aria-describedby", "update-paused-description");
  });

  it("moves focus to Dismiss all when the notice's close control is used", () => {
    const notice = { kind: "error" as const, message: "Couldn't dismiss notification.", keys: [] };
    const dismissAll = { label: "Dismiss all", disabled: false, onDismissAll: vi.fn() };
    const view = props([notification("phone-a"), notification("phone-b", "mail")]);
    const { rerender } = render(<NotificationsView {...view} dismissAll={dismissAll} actionNotice={notice} />);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss notice" }));
    rerender(<NotificationsView {...view} dismissAll={dismissAll} actionNotice={undefined} />);
    expect(document.getElementById("notifications-dismiss-all")).toHaveFocus();
  });

  it("caps a stack's Dismiss N at the 100 newest rows", () => {
    localStorage.setItem("peppy.notifications.v1", JSON.stringify({ arrangement: "app" }));
    const items = Array.from({ length: 101 }, (_, index) => notification("phone-a", "chat", {
      target: { sourceDeviceId: "phone-a", notificationKey: `k${index}`, lifetime: "one" },
      postedAt: 1000 + index,
    }));
    const view = props(items);
    render(<NotificationsView {...view} />);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss up to 100" }));
    const sent = view.onDismissMany.mock.calls[0][0];
    expect(sent).toHaveLength(100);
    expect(sent[0].notificationKey).toBe("k100");
    expect(sent[99].notificationKey).toBe("k1");
    expect(sent.some((target: NotificationTarget) => target.notificationKey === "k0")).toBe(false);
  });

  it("binds the synced icon and derives a readable legacy package name", () => {
    render(<NotificationsView {...props([
      notification("phone-a", "com.example.inbox", { appName: "com.example.inbox", appIconPngBase64: "fixture-icon" }),
    ])} />);

    expect(document.querySelector('[data-notification-app-icon="image"]')).toHaveAttribute("src", "data:image/png;base64,fixture-icon");
    expect(screen.getByText("Inbox")).toBeVisible();
  });

  it("falls back to the app initial when the synced icon fails to load", () => {
    render(<NotificationsView {...props([
      notification("phone-a", "com.example.chat", { appIconPngBase64: "broken-icon" }),
    ])} />);

    fireEvent.error(document.querySelector('[data-notification-app-icon="image"]')!);
    expect(screen.getByText("C", { selector: ".notif-app-icon-fallback" })).toBeVisible();
  });

  it("recovers a failed icon when the same notification receives a replacement", () => {
    const view = props([notification("phone-a", "com.example.chat", { appIconPngBase64: "broken-icon" })]);
    const { rerender } = render(<NotificationsView {...view} />);

    fireEvent.error(document.querySelector('[data-notification-app-icon="image"]')!);
    rerender(<NotificationsView {...view} notifications={[notification("phone-a", "com.example.chat", { appIconPngBase64: "replacement-icon" })]} />);

    expect(document.querySelector('[data-notification-app-icon="image"]')).toHaveAttribute("src", "data:image/png;base64,replacement-icon");
  });

  it("preserves interleaved snapshot order and mutes the exact app source", () => {
    const view = props([
      notification("phone-b", "mail", { appName: "Mail" }),
      notification("phone-a", "chat", { appName: "Chat", target: { sourceDeviceId: "phone-a", notificationKey: "chat", lifetime: "one" } }),
      notification("phone-b", "chat", { appName: "Chat", target: { sourceDeviceId: "phone-b", notificationKey: "chat", lifetime: "one" } }),
    ]);
    render(<NotificationsView {...view} />);

    expect(screen.getAllByRole("article").map(row => row.dataset.notificationKey)).toEqual(["key-phone-b", "chat", "chat"]);
    fireEvent.click(screen.getByRole("button", { name: "Mute Chat on Pixel" }));
    expect(view.onMute).toHaveBeenCalledWith({ sourceDeviceId: "phone-a", packageName: "chat", appName: "Chat", muted: false });
  });

  it("expands an app stack during render so a focused fourth notification is found", () => {
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
    const items = ["one", "two", "three", "four"].map((notificationKey, index) =>
      notification("phone-a", "chat", {
        target: { sourceDeviceId: "phone-a", notificationKey, lifetime: "one" },
        postedAt: Date.now() - index,
      }),
    );
    const view = props(items);
    const { rerender } = render(<NotificationsView {...view} />);
    fireEvent.click(screen.getByRole("button", { name: "App" }));
    const onFocusResult = vi.fn();
    rerender(<NotificationsView {...view} focusRequest={{ requestId: "fourth", target: items[3].target }} onFocusResult={onFocusResult} />);

    expect(screen.getAllByRole("article", { name: /Title phone-a/ })[3]).toHaveFocus();
    expect(onFocusResult).toHaveBeenCalledWith("fourth", true);
  });

  it("moves focus to the next row when a dismissed row disappears", () => {
    const first = notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "first", lifetime: "one" } });
    const second = notification("phone-a", "mail", { target: { sourceDeviceId: "phone-a", notificationKey: "second", lifetime: "one" } });
    const view = props([first, second]);
    const { rerender } = render(<NotificationsView {...view} />);
    const dismiss = screen.getAllByRole("button", { name: /Dismiss Title phone-a from Chat/ })[0];
    dismiss.focus();
    fireEvent.click(dismiss);
    rerender(<NotificationsView {...view} notifications={[second]} />);

    expect(screen.getByRole("article")).toHaveFocus();
  });

  it("moves focus to the empty-state heading after the final dismissed row disappears", () => {
    const item = notification("phone-a");
    const view = props([item]);
    const { rerender } = render(<NotificationsView {...view} />);
    const dismiss = screen.getByRole("button", { name: /^Dismiss / });
    dismiss.focus();
    fireEvent.click(dismiss);
    rerender(<NotificationsView {...view} notifications={[]} />);

    expect(screen.getByRole("heading", { name: "No notifications yet" })).toHaveFocus();
  });

  it("does not mark an intersecting row seen after a query hides it", () => {
    let callback!: IntersectionObserverCallback;
    vi.stubGlobal("IntersectionObserver", class {
      constructor(next: IntersectionObserverCallback) { callback = next; }
      observe() {}
      disconnect() {}
      unobserve() {}
      takeRecords() { return []; }
      root = null;
      rootMargin = "0px";
      thresholds = [];
    });
    const view = props([notification("phone-a")]);
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    const { rerender } = render(<NotificationsView {...view} />);
    callback([{ target: screen.getByRole("article"), isIntersecting: true } as unknown as IntersectionObserverEntry], {} as IntersectionObserver);

    rerender(<NotificationsView {...view} query="missing" />);
    vi.mocked(document.hasFocus).mockReturnValue(true);
    fireEvent.focus(window);

    expect(view.onSeen).not.toHaveBeenCalled();
  });

  it("observes rows revealed by expanding an app stack", async () => {
    const callbacks: IntersectionObserverCallback[] = [];
    vi.stubGlobal("IntersectionObserver", class {
      constructor(next: IntersectionObserverCallback) { callbacks.push(next); }
      observe() {}
      disconnect() {}
      unobserve() {}
      takeRecords() { return []; }
      root = null;
      rootMargin = "0px";
      thresholds = [];
    });
    const items = ["one", "two", "three"].map((notificationKey, index) => notification("phone-a", "chat", {
      target: { sourceDeviceId: "phone-a", notificationKey, lifetime: "one" },
      postedAt: Date.now() - index,
    }));
    const view = props(items);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    render(<NotificationsView {...view} />);
    fireEvent.click(screen.getByRole("button", { name: "App" }));
    fireEvent.click(screen.getByRole("button", { name: "Show 1 more" }));
    const fourthRow = screen.getAllByRole("article")[2];
    callbacks.at(-1)!([{ target: fourthRow, isIntersecting: true } as unknown as IntersectionObserverEntry], {} as IntersectionObserver);

    await waitFor(() => expect(view.onSeen).toHaveBeenCalledWith([items[2].target]));
  });

  it("shows phone context for matching app stacks across multiple phones", () => {
    const view = props([
      notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "one", lifetime: "one" } }),
      notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "two", lifetime: "one" } }),
      notification("phone-b", "chat", { target: { sourceDeviceId: "phone-b", notificationKey: "three", lifetime: "one" } }),
      notification("phone-b", "chat", { target: { sourceDeviceId: "phone-b", notificationKey: "four", lifetime: "one" } }),
    ]);
    render(<NotificationsView {...view} />);
    fireEvent.click(screen.getByRole("button", { name: "App" }));

    expect(screen.getAllByRole("button", { name: "Mute Chat on Pixel" })).not.toHaveLength(0);
    expect(screen.getAllByRole("button", { name: "Mute Chat on Tablet" })).not.toHaveLength(0);
  });

  it("does not restore focus after a row action when focus moved outside the view", () => {
    const item = notification("phone-a");
    const view = props([item]);
    const { rerender } = render(<><input aria-label="Outside" /><NotificationsView {...view} /></>);
    const dismiss = screen.getByRole("button", { name: /^Dismiss / });
    dismiss.focus();
    fireEvent.click(dismiss);
    const outside = screen.getByRole("textbox", { name: "Outside" });
    outside.focus();
    rerender(<><input aria-label="Outside" /><NotificationsView {...view} notifications={[]} /></>);

    expect(outside).toHaveFocus();
  });

  it("cancels deferred row focus when focus moves to the toolbar", () => {
    const item = notification("phone-a");
    const view = props([item]);
    const { rerender } = render(<NotificationsView {...view} />);
    const dismiss = screen.getByRole("button", { name: /^Dismiss / });
    dismiss.focus();
    fireEvent.click(dismiss);
    const toolbarButton = screen.getByRole("button", { name: "Time" });
    toolbarButton.focus();
    rerender(<NotificationsView {...view} notifications={[]} />);

    expect(toolbarButton).toHaveFocus();
  });

  it("keeps All available when a selected app has no query matches", () => {
    const view = props([
      notification("phone-a", "chat", { appName: "Chat", title: "Chat title" }),
      notification("phone-a", "mail", { appName: "Mail", title: "Mail title" }),
    ]);
    const { rerender } = render(<NotificationsView {...view} appFilter="chat" />);
    rerender(<NotificationsView {...view} appFilter="chat" query="Mail" />);

    expect(screen.getByRole("group", { name: "Filter by app" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "All" })).toBeInTheDocument();
  });

  it("re-observes replacement rows when arrangement changes without changing rendered keys", () => {
    const observed: Element[] = [];
    vi.stubGlobal("IntersectionObserver", class {
      constructor(_callback: IntersectionObserverCallback) {}
      observe(target: Element) { observed.push(target); }
      disconnect() {}
      unobserve() {}
      takeRecords() { return []; }
      root = null;
      rootMargin = "0px";
      thresholds = [];
    });
    const view = props([notification("phone-a")]);
    render(<NotificationsView {...view} />);
    const timeRow = screen.getByRole("article");
    fireEvent.click(screen.getByRole("button", { name: "App" }));
    const appRow = screen.getByRole("article");

    expect(appRow).not.toBe(timeRow);
    expect(observed).toContain(appRow);
  });

  it("does not recreate the observer when only onSeen changes", () => {
    const disconnect = vi.fn();
    vi.stubGlobal("IntersectionObserver", class {
      constructor(_callback: IntersectionObserverCallback) {}
      observe() {}
      disconnect() { disconnect(); }
      unobserve() {}
      takeRecords() { return []; }
      root = null;
      rootMargin = "0px";
      thresholds = [];
    });
    const view = props([notification("phone-a")]);
    const { rerender } = render(<NotificationsView {...view} />);
    rerender(<NotificationsView {...view} onSeen={vi.fn().mockResolvedValue(undefined)} />);

    expect(disconnect).not.toHaveBeenCalled();
  });

  it("orders time-arranged rows newest first within a section", () => {
    const older = notification("phone-a", "chat", {
      title: "Older",
      target: { sourceDeviceId: "phone-a", notificationKey: "older", lifetime: "one" },
      postedAt: Date.now() - 1_000,
    });
    const newer = notification("phone-a", "mail", {
      title: "Newer",
      target: { sourceDeviceId: "phone-a", notificationKey: "newer", lifetime: "one" },
      postedAt: Date.now(),
    });
    render(<NotificationsView {...props([older, newer])} />);

    expect(screen.getAllByRole("article").map(row => row.textContent)).toEqual([
      expect.stringContaining("Newer"),
      expect.stringContaining("Older"),
    ]);
  });

  it("moves focus to the neighbouring row when a dismissal hides the row", () => {
    const first = notification("phone-a", "chat", { target: { sourceDeviceId: "phone-a", notificationKey: "first", lifetime: "one" } });
    const second = notification("phone-a", "mail", { target: { sourceDeviceId: "phone-a", notificationKey: "second", lifetime: "one" } });
    const view = props([first, second]);
    const { rerender } = render(<NotificationsView {...view} />);
    const dismiss = screen.getAllByRole("button", { name: /^Dismiss / })[0];
    dismiss.focus();
    fireEvent.click(dismiss);
    rerender(<NotificationsView {...view} hiddenKeys={new Set([notificationKey(first.target)])} />);

    expect(screen.getAllByRole("article")).toHaveLength(1);
    expect(screen.getByRole("article")).toHaveAttribute("data-notification-key", "second");
    expect(screen.getByRole("article")).toHaveFocus();
  });

  it("moves focus to the empty-state heading when a dismissal hides the last row and nothing else is listed", () => {
    const item = notification("phone-a");
    const view = props([item]);
    const { rerender } = render(<NotificationsView {...view} />);
    const dismiss = screen.getByRole("button", { name: /^Dismiss / });
    dismiss.focus();
    fireEvent.click(dismiss);
    rerender(<NotificationsView {...view} hiddenKeys={new Set([notificationKey(item.target)])} />);

    expect(document.querySelector("#notifications-empty-state h2")).toHaveFocus();
  });

  it("excludes locked, muted, pending, and nondismissible notifications from bulk eligibility", () => {
    const notifications = [
      notification("phone-a", "chat"),
      notification("phone-a", "mail", { dismissalPending: true }),
      notification("phone-b", "calendar", { dismissible: false }),
    ];

    const eligible = notification("phone-b", "messages");
    notifications.push(eligible);
    expect(dismissibleNotifications(notifications, [{ sourceDeviceId: "phone-a", packageName: "chat", appName: "Chat", muted: true }], false)).toEqual([eligible]);
    expect(dismissibleNotifications(notifications, [], true)).toEqual([]);
  });

  it("shows an unknown time instead of an elapsed age for a nonpositive post time", () => {
    render(<NotificationsView {...props([notification("phone-a", "chat", { postedAt: 0 })])} />);
    expect(screen.getByText("Unknown time")).toBeVisible();
  });

  it("marks rows seen after focus when they were already intersecting", async () => {
    let callback!: IntersectionObserverCallback;
    vi.stubGlobal("IntersectionObserver", class {
      constructor(next: IntersectionObserverCallback) { callback = next; }
      observe() {}
      disconnect() {}
      unobserve() {}
      takeRecords() { return []; }
      root = null;
      rootMargin = "0px";
      thresholds = [];
    });
    const view = props([notification("phone-a")]);
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    render(<NotificationsView {...view} />);
    const row = screen.getByRole("article");
    callback([{ target: row, isIntersecting: true } as unknown as IntersectionObserverEntry], {} as IntersectionObserver);
    expect(view.onSeen).not.toHaveBeenCalled();
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    fireEvent.focus(window);
    await waitFor(() => expect(view.onSeen).toHaveBeenCalledTimes(1));
  });

  it("keeps an unseen row tinted unread after onSeen resolves and the row reports seen", async () => {
    let callback!: IntersectionObserverCallback;
    vi.stubGlobal("IntersectionObserver", class {
      constructor(next: IntersectionObserverCallback) { callback = next; }
      observe() {}
      disconnect() {}
      unobserve() {}
      takeRecords() { return []; }
      root = null;
      rootMargin = "0px";
      thresholds = [];
    });
    const view = props([notification("phone-a")]);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const { rerender } = render(<NotificationsView {...view} />);
    expect(screen.getByRole("article")).toHaveAttribute("data-read-state", "unread");
    const row = screen.getByRole("article");
    act(() => callback([{ target: row, isIntersecting: true } as unknown as IntersectionObserverEntry], {} as IntersectionObserver));
    await waitFor(() => expect(view.onSeen).toHaveBeenCalledTimes(1));
    rerender(<NotificationsView {...view} notifications={[notification("phone-a", "chat", { seen: true })]} />);
    expect(screen.getByRole("article")).toHaveAttribute("data-read-state", "unread");
  });

  it("retains the new indicator when a seen item is muted and later unmuted", () => {
    const view = props([notification("phone-a", "chat", { seen: false })]);
    const { rerender } = render(<NotificationsView {...view} />);
    expect(screen.getByRole("article")).toHaveAttribute("data-read-state", "unread");

    rerender(
      <NotificationsView
        {...view}
        notifications={[notification("phone-a", "chat", { seen: true })]}
        filters={[{ sourceDeviceId: "phone-a", packageName: "chat", appName: "Chat", muted: true }]}
      />,
    );
    expect(screen.queryByRole("article")).toBeNull();

    rerender(
      <NotificationsView
        {...view}
        notifications={[notification("phone-a", "chat", { seen: true })]}
        filters={[]}
      />,
    );
    expect(screen.getByRole("article")).toHaveAttribute("data-read-state", "unread");
  });

  describe("seen tracking after rows leave the feed (L11)", () => {
    let callbacks: IntersectionObserverCallback[];

    beforeEach(() => {
      callbacks = [];
      vi.stubGlobal("IntersectionObserver", class {
        constructor(next: IntersectionObserverCallback) { callbacks.push(next); }
        observe() {}
        disconnect() {}
        unobserve() {}
        takeRecords() { return []; }
        root = null;
        rootMargin = "0px";
        thresholds = [];
      });
    });

    const intersect = (callback: IntersectionObserverCallback, rows: Element[]) => act(() => {
      callback(rows.map(target => ({ target, isIntersecting: true }) as unknown as IntersectionObserverEntry), {} as IntersectionObserver);
    });
    const seenKeys = (onSeen: ReturnType<typeof props>["onSeen"]) =>
      (onSeen.mock.calls as [NotificationTarget[]][]).flatMap(([targets]) => targets.map(target => target.notificationKey));
    const rowFor = (sourceDeviceId: string) =>
      document.querySelector(`[data-notification-key="key-${sourceDeviceId}"]`)!;

    it.each([
      ["removed", (view: ReturnType<typeof props>) => ({ ...view, notifications: [view.notifications[1]] })],
      ["muted", (view: ReturnType<typeof props>) => ({ ...view, filters: [{ sourceDeviceId: "phone-a", packageName: "chat", appName: "Chat", muted: true }] })],
    ])("never marks a visible row seen on focus after it is %s while unfocused", async (_change, change) => {
      const view = props([notification("phone-a"), notification("phone-b", "mail")]);
      vi.spyOn(document, "hasFocus").mockReturnValue(false);
      const { rerender } = render(<NotificationsView {...view} />);
      intersect(callbacks.at(-1)!, [rowFor("phone-a"), rowFor("phone-b")]);
      expect(view.onSeen).not.toHaveBeenCalled();

      rerender(<NotificationsView {...change(view)} />);
      expect(screen.queryByRole("article", { name: /Chat on Pixel/ })).not.toBeInTheDocument();
      intersect(callbacks.at(-1)!, [rowFor("phone-b")]);
      vi.mocked(document.hasFocus).mockReturnValue(true);
      fireEvent.focus(window);

      await waitFor(() => expect(view.onSeen).toHaveBeenCalled());
      expect(seenKeys(view.onSeen)).toEqual(["key-phone-b"]);
    });

    it("does not let a previous observer generation resurrect a removed row", async () => {
      const removed = notification("phone-a");
      const view = props([removed, notification("phone-b", "mail")]);
      vi.spyOn(document, "hasFocus").mockReturnValue(false);
      const { rerender } = render(<NotificationsView {...view} />);
      const previousGeneration = callbacks.at(-1)!;
      const removedRow = rowFor("phone-a");

      rerender(<NotificationsView {...view} notifications={[view.notifications[1]]} />);
      intersect(callbacks.at(-1)!, [rowFor("phone-b")]);
      intersect(previousGeneration, [removedRow]);
      vi.mocked(document.hasFocus).mockReturnValue(true);
      fireEvent.focus(window);

      await waitFor(() => expect(view.onSeen).toHaveBeenCalled());
      expect(seenKeys(view.onSeen)).toEqual(["key-phone-b"]);
    });
  });
});

describe("NotificationsView one-time codes", () => {
  it("shows the copy button only for rows that carry a one-time code", () => {
    render(<NotificationsView {...props([
      notification("phone-a", "chat", { text: "Your code is 839201", oneTimeCode: "839201" }),
      notification("phone-b", "mail", { text: "No code here" }),
    ])} />);

    expect(screen.getByRole("button", { name: "Copy code 839201 from Chat" })).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: /^Copy code/ })).toHaveLength(1);
  });

  it("passes the notification target and code to onCopyOneTimeCode once per click", async () => {
    const view = props([notification("phone-a", "chat", { oneTimeCode: "839201" })]);
    render(<NotificationsView {...view} />);

    fireEvent.click(screen.getByRole("button", { name: "Copy code 839201 from Chat" }));

    await waitFor(() => expect(view.onCopyOneTimeCode).toHaveBeenCalledTimes(1));
    expect(view.onCopyOneTimeCode).toHaveBeenCalledWith({ kind: "notification", target: view.notifications[0].target }, "839201");
  });

  it("keeps Mute and Dismiss as separate controls next to the copy button", () => {
    render(<NotificationsView {...props([notification("phone-a", "chat", { oneTimeCode: "839201" })])} />);

    expect(screen.getByRole("button", { name: "Mute Chat" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Dismiss / })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy code 839201 from Chat" })).toBeInTheDocument();
  });
});
