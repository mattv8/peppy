import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { InlineStatus, type InlineStatusItem } from "./InlineStatus";
import { UPDATE_PAUSED_DESCRIPTION } from "./updatePausedCopy";

afterEach(cleanup);

/** Opens the item's popover, where its actions are, the way a keyboard user does. */
function openActions(item: InlineStatusItem) {
  render(<InlineStatus items={[item]} />);
  const trigger = screen.getByRole("button", { name: item.message });
  trigger.focus();
  fireEvent.keyDown(trigger, { key: "Enter" });
  fireEvent.click(trigger, { detail: 0 });
}

const itemWith = (action: NonNullable<InlineStatusItem["actions"]>[number]): InlineStatusItem => ({
  key: "held",
  tone: "info",
  message: "Waiting for the phone.",
  actions: [action],
});

describe("InlineStatus action titles", () => {
  it("shows an action's own reason as its title, not the paused sentence, when it waits for something else", () => {
    openActions(itemWith({ id: "send", label: "Send to updated group", onAction() {}, disabled: true, describedBy: "composer-group-member-sending", title: "Waiting for your phone to update the group…" }));
    expect(document.getElementById("send")).toHaveAttribute("title", "Waiting for your phone to update the group…");
  });

  it("keeps the paused sentence as the title of an action disabled by writes paused", () => {
    openActions(itemWith({ id: "send", label: "Send to updated group", onAction() {}, disabled: true, describedBy: "update-paused-description" }));
    expect(document.getElementById("send")).toHaveAttribute("title", UPDATE_PAUSED_DESCRIPTION);
  });

  it("gives an action with a description and no reason no title, rather than the paused sentence", () => {
    openActions(itemWith({ id: "send", label: "Send to updated group", onAction() {}, disabled: true, describedBy: "composer-group-member-sending" }));
    expect(document.getElementById("send")).not.toHaveAttribute("title");
  });
});
