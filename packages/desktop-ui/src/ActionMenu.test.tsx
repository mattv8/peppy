import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { UserPlus } from "lucide-react";
import { afterEach, expect, it, vi } from "vitest";
import { ActionMenu } from "./ActionMenu";

afterEach(() => { cleanup(); document.body.replaceChildren(); });

it("keeps a disabled action focusable and prevents selection", () => {
  const trigger = document.body.appendChild(document.createElement("button"));
  const onSelect = vi.fn();
  const onDismiss = vi.fn();
  render(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} anchor={{ kind: "button", element: trigger }} itemAttribute="data-add-people-action" entries={[{ action: "this-group", label: "Add", Icon: UserPlus, disabledReason: "Unavailable" }]} onSelect={onSelect} onDismiss={onDismiss} />);
  const item = screen.getByRole("menuitem", { name: /Add/ });
  expect(item).toHaveFocus();
  expect(item).toHaveAccessibleDescription("Unavailable");
  expect(document.getElementById(item.getAttribute("aria-describedby")!)).toHaveTextContent("Unavailable");
  expect(item).toHaveAttribute("data-add-people-action", "this-group");
  fireEvent.click(item);
  expect(onSelect).not.toHaveBeenCalled();
  fireEvent.keyDown(item, { key: "Escape" });
  expect(onDismiss).toHaveBeenCalledWith("escape");
});

it("wraps keyboard navigation and returns focus on Escape", () => {
  const trigger = document.body.appendChild(document.createElement("button"));
  const onDismiss = vi.fn();
  render(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} restoreFocusOnEscape anchor={{ kind: "button", element: trigger }} entries={[{ action: "first", label: "First", Icon: UserPlus }, { action: "last", label: "Last", Icon: UserPlus }]} onSelect={() => {}} onDismiss={onDismiss} />);
  const first = screen.getByRole("menuitem", { name: "First" });
  const last = screen.getByRole("menuitem", { name: "Last" });
  fireEvent.keyDown(first, { key: "ArrowUp" });
  expect(last).toHaveFocus();
  fireEvent.keyDown(last, { key: "ArrowDown" });
  expect(first).toHaveFocus();
  fireEvent.keyDown(first, { key: "End" });
  expect(last).toHaveFocus();
  fireEvent.keyDown(last, { key: "Home" });
  expect(first).toHaveFocus();
  fireEvent.keyDown(first, { key: "Escape" });
  expect(trigger).toHaveFocus();
  expect(onDismiss).toHaveBeenCalledWith("escape");
});

it("leaves focus restoration to the parent by default", () => {
  const trigger = document.body.appendChild(document.createElement("button"));
  const onDismiss = vi.fn();
  render(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} anchor={{ kind: "button", element: trigger }} entries={[{ action: "first", label: "First", Icon: UserPlus }]} onSelect={() => {}} onDismiss={onDismiss} />);
  const item = screen.getByRole("menuitem");
  fireEvent.keyDown(item, { key: "Escape" });
  expect(item).toHaveFocus();
  expect(onDismiss).toHaveBeenCalledWith("escape");
});

it("dismisses on Tab and outside pointerdown", () => {
  const trigger = document.body.appendChild(document.createElement("button"));
  const onDismiss = vi.fn();
  render(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} anchor={{ kind: "button", element: trigger }} entries={[{ action: "first", label: "First", Icon: UserPlus }]} onSelect={() => {}} onDismiss={onDismiss} />);
  fireEvent.keyDown(screen.getByRole("menuitem"), { key: "Tab" });
  expect(onDismiss).toHaveBeenCalledWith("tab");
  fireEvent.pointerDown(document.body);
  expect(onDismiss).toHaveBeenCalledWith("outside");
});
