import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PluginOverflowMenu } from "./PluginOverflowMenu";
import type { PluginViewEntry } from "./pluginSlots";

afterEach(cleanup);

const entries: PluginViewEntry[] = [
  { target: "plugin:com.example.notes:tags", pluginId: "com.example.notes", pluginName: "Notes", viewId: "tags", title: "Tags" },
  { target: "plugin:org.other.tool:home", pluginId: "org.other.tool", pluginName: "Tool", viewId: "home", title: "Home", icon: "inbox" },
];

function anchorButton() {
  const anchor = document.createElement("button");
  anchor.setAttribute("data-rail-item", "plugin-overflow");
  document.body.appendChild(anchor);
  anchor.focus();
  return anchor;
}

describe("plugin overflow menu", () => {
  it("lists the overflow views as menu items with their hook and label", () => {
    const anchor = anchorButton();
    render(<PluginOverflowMenu entries={entries} anchor={anchor} onSelect={vi.fn()} onClose={vi.fn()} />);
    expect(screen.getByRole("menu", { name: "More plugin views" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Tags (Notes)" })).toHaveAttribute("data-rail-plugin-view", "com.example.notes/tags");
    expect(screen.getByRole("menuitem", { name: "Home (Tool)" })).toBeInTheDocument();
    anchor.remove();
  });

  it("moves focus with the arrow keys and Home and End", () => {
    const anchor = anchorButton();
    render(<PluginOverflowMenu entries={entries} anchor={anchor} onSelect={vi.fn()} onClose={vi.fn()} />);
    const menu = screen.getByRole("menu", { name: "More plugin views" });
    expect(screen.getByRole("menuitem", { name: "Tags (Notes)" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "ArrowDown" });
    expect(screen.getByRole("menuitem", { name: "Home (Tool)" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "ArrowDown" });
    expect(screen.getByRole("menuitem", { name: "Tags (Notes)" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "End" });
    expect(screen.getByRole("menuitem", { name: "Home (Tool)" })).toHaveFocus();
    fireEvent.keyDown(menu, { key: "Home" });
    expect(screen.getByRole("menuitem", { name: "Tags (Notes)" })).toHaveFocus();
    anchor.remove();
  });

  it("selects an item and closes on Escape, returning focus to the overflow button", () => {
    const anchor = anchorButton();
    const onSelect = vi.fn();
    const onClose = vi.fn();
    render(<PluginOverflowMenu entries={entries} anchor={anchor} onSelect={onSelect} onClose={onClose} />);
    fireEvent.click(screen.getByRole("menuitem", { name: "Home (Tool)" }));
    expect(onSelect).toHaveBeenCalledWith("plugin:org.other.tool:home");
    fireEvent.keyDown(screen.getByRole("menu"), { key: "Escape" });
    expect(onClose).toHaveBeenCalled();
    expect(anchor).toHaveFocus();
    anchor.remove();
  });
});
