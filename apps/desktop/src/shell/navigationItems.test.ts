import { expect, it } from "vitest";
import { notificationContext } from "./navigationItems";

it("maps plugin views to settings for notification routing", () => {
  expect(notificationContext("plugin:one/view")).toBe("settings");
  expect(notificationContext("conversations")).toBe("conversations");
  expect(notificationContext("notifications")).toBe("notifications");
});
