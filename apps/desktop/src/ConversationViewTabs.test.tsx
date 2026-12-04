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
