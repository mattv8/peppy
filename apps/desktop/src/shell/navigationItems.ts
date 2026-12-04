import type { NavigationTarget, NavigationView } from "@peppy/desktop-ui";

export function notificationContext(view: NavigationTarget): NavigationView {
  return view.startsWith("plugin:") ? "settings" : view as NavigationView;
}
