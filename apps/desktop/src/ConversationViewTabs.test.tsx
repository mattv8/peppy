import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ConversationViewTabs } from "./ConversationViewTabs";

afterEach(cleanup);

it("cycles through all supplied tabs and supports Home and End", () => {
  const onChange = vi.fn();
  const tabs = [
    { id: "messages", label: "Messages" },
    { id: "media", label: "Media" },
    { id: "plugin-notes", label: "Notes" },
  ];
  const { rerender } = render(<ConversationViewTabs value="media" onChange={onChange} tabs={tabs} />);
  fireEvent.keyDown(screen.getByRole("tablist"), { key: "ArrowRight" });
  expect(onChange).toHaveBeenLastCalledWith("plugin-notes");
  expect(screen.getByRole("tab", { name: "Notes" })).toHaveFocus();
  rerender(<ConversationViewTabs value="plugin-notes" onChange={onChange} tabs={tabs} />);
  fireEvent.keyDown(screen.getByRole("tablist"), { key: "ArrowRight" });
  expect(onChange).toHaveBeenLastCalledWith("messages");
  fireEvent.keyDown(screen.getByRole("tablist"), { key: "End" });
  expect(onChange).toHaveBeenLastCalledWith("plugin-notes");
  fireEvent.keyDown(screen.getByRole("tablist"), { key: "Home" });
  expect(onChange).toHaveBeenLastCalledWith("messages");
});

it("gives contributed tabs a semantic hook and the full label as title", () => {
  const label = "Notes and follow up plan";
  expect(label).toHaveLength(24);
  render(<ConversationViewTabs value="messages" onChange={vi.fn()} tabs={[
    { id: "messages", label: "Messages" },
    { id: "media", label: "Media" },
    { id: "plugin-notes", label },
  ]} />);
  const contributed = screen.getByRole("tab", { name: label });
  expect(contributed).toHaveAttribute("data-conversation-tab", "plugin-notes");
  expect(contributed).toHaveAttribute("title", label);
  expect(screen.getByRole("tab", { name: "Messages" })).not.toHaveAttribute("data-conversation-tab");
  expect(screen.getByRole("tab", { name: "Media" })).not.toHaveAttribute("data-conversation-tab");
});

it("gives plugin tabs DOM ids from their domId, a plugin hook and their icon", () => {
  render(<ConversationViewTabs value="messages" onChange={vi.fn()} tabs={[
    { id: "messages", label: "Messages" },
    { id: "media", label: "Media" },
    { id: "plugin:com.example.notes:notes", label: "Notes (Notes)", domId: "plugin-com_example_notes__notes", pluginTab: "com.example.notes/notes", icon: <svg data-testid="plugin-tab-icon" /> },
  ]} />);
  const tab = screen.getByRole("tab", { name: "Notes (Notes)" });
  expect(tab.id).toBe("tab-plugin-com_example_notes__notes");
  expect(tab).toHaveAttribute("aria-controls", "tabpanel-plugin-com_example_notes__notes");
  expect(tab).toHaveAttribute("data-plugin-tab", "com.example.notes/notes");
  expect(screen.getByTestId("plugin-tab-icon")).toBeInTheDocument();
});

it("appends extra tabs after the built-in tabs and cycles through them", () => {
  const onChange = vi.fn();
  render(<ConversationViewTabs value="media" onChange={onChange} extraTabs={[{ id: "plugin:a.b:notes", label: "Notes (B)", domId: "plugin-a_b__notes" }]} />);
  const tabs = screen.getAllByRole("tab");
  expect(tabs.map(tab => tab.id)).toEqual(["tab-messages", "tab-media", "tab-plugin-a_b__notes"]);
  fireEvent.keyDown(screen.getByRole("tablist"), { key: "ArrowRight" });
  expect(onChange).toHaveBeenLastCalledWith("plugin:a.b:notes");
});
