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

it("shows one note for the first disabled reason and lets a global pause win", () => {
  const trigger = document.body.appendChild(document.createElement("button"));
  const { rerender } = render(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} anchor={{ kind: "button", element: trigger }} entries={[{ action: "everyone", label: "Everyone", Icon: UserPlus, disabledReason: "Offline" }, { action: "me", label: "Me", Icon: UserPlus }, { action: "other", label: "Other", Icon: UserPlus, disabledReason: "Busy" }]} onSelect={() => {}} onDismiss={() => {}} />);
  const note = document.querySelector("[data-action-menu-note]")!;
  expect(note).toHaveTextContent("Offline");
  expect(note).toHaveAttribute("id", "people-note");
  expect(screen.getByRole("menuitem", { name: "Everyone" })).toHaveAttribute("aria-describedby", "people-note");
  expect(screen.getByRole("menuitem", { name: /Other/ })).toHaveAttribute("aria-describedby", "people-note-other");
  expect(screen.getByRole("menuitem", { name: "Me" })).not.toHaveAttribute("aria-disabled");
  rerender(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} unavailableReason="Paused" anchor={{ kind: "button", element: trigger }} entries={[{ action: "everyone", label: "Everyone", Icon: UserPlus, disabledReason: "Offline" }]} onSelect={() => {}} onDismiss={() => {}} />);
  expect(document.querySelectorAll("[data-action-menu-note]")).toHaveLength(1);
  expect(document.querySelector("[data-action-menu-note]")).toHaveTextContent("Paused");
});

it("treats an empty global unavailableReason as no pause", () => {
  const trigger = document.body.appendChild(document.createElement("button"));
  const entries = [{ action: "first", label: "First", Icon: UserPlus }];
  const { rerender } = render(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} unavailableReason="" anchor={{ kind: "button", element: trigger }} entries={entries} onSelect={() => {}} onDismiss={() => {}} />);
  expect(document.querySelector("[data-action-menu-note]")).toBeNull();
  expect(screen.getByRole("menuitem", { name: "First" })).not.toHaveAttribute("aria-disabled");
  expect(screen.getByRole("menuitem", { name: "First" })).not.toHaveAttribute("aria-describedby");
  rerender(<ActionMenu id="people-menu" label="People" noteId="people-note" trigger={trigger} unavailableReason="Paused" anchor={{ kind: "button", element: trigger }} entries={entries} onSelect={() => {}} onDismiss={() => {}} />);
  expect(screen.getByRole("menuitem", { name: "First" })).toHaveAttribute("aria-describedby", "people-note");
  expect(screen.getByRole("menuitem", { name: "First" })).toHaveAttribute("aria-disabled", "true");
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
