import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { UiEvent, UiNode, UiTree } from "@peppy/generated/plugins";
import { PluginTree } from "./PluginTree";
import { controlDomId, domId, frameIds } from "./domId";

const SCOPE = "plugin-com_example_notes__inbox-view";

afterEach(cleanup);

function renderTree(root: UiNode, handlers: { onEvent?(event: UiEvent): void; openExternal?(url: string): void } = {}) {
  const tree: UiTree = { version: 1, root };
  return render(<PluginTree tree={tree} scope={SCOPE} {...handlers} />);
}

describe("PluginTree", () => {
  it("renders plugin text as text, never as markup", () => {
    const { container } = renderTree({ type: "text", text: "<img src=x onerror=alert(1)><b>bold</b>" });
    expect(screen.getByText("<img src=x onerror=alert(1)><b>bold</b>")).toBeInTheDocument();
    expect(container.querySelector("img")).toBeNull();
    expect(container.querySelector("b")).toBeNull();
  });

  it("sends a click with the control's raw id and a DOM id under the scope", () => {
    const onEvent = vi.fn();
    renderTree({ type: "button", id: "save", label: "Save", variant: "primary" }, { onEvent });
    const button = screen.getByRole("button", { name: "Save" });
    expect(button).toHaveAttribute("id", `${SCOPE}-save`);
    expect(button).toHaveAttribute("data-plugin-control-id", "save");
    expect(button).toHaveClass("primary-button");
    fireEvent.click(button);
    expect(onEvent).toHaveBeenCalledWith({ type: "click", id: "save" });
  });

  it("disables a disabled button", () => {
    const onEvent = vi.fn();
    renderTree({ type: "button", id: "save", label: "Save", disabled: true }, { onEvent });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(onEvent).not.toHaveBeenCalled();
  });

  it("sends list item clicks with the action id and the item id", () => {
    const onEvent = vi.fn();
    renderTree({ type: "list", items: [{ id: "row-1", title: "Ada", subtitle: "Last week", trailing: "2", actionId: "open" }, { id: "row-2", title: "Plain" }] }, { onEvent });
    fireEvent.click(screen.getByRole("button", { name: /Ada/ }));
    expect(onEvent).toHaveBeenCalledWith({ type: "click", id: "open", itemId: "row-1" });
    expect(screen.getByText("Plain").closest("button")).toBeNull();
    expect(screen.getByText("Ada").closest("li")).toHaveAttribute("data-plugin-list-item", "row-1");
    expect(screen.getByText("Plain").closest("li")).toHaveAttribute("data-plugin-list-item", "row-2");
  });

  it("marks info badges with their filled accent style", () => {
    renderTree({ type: "badge", text: "2", tone: "info" });
    expect(screen.getByText("2")).toHaveClass("plugin-ui-badge-info");
  });

  it("sends change events for a switch and a select outside a form, and nothing for a text input", () => {
    const onEvent = vi.fn();
    renderTree(
      {
        type: "stack",
        children: [
          { type: "switch", id: "on", label: "On", checked: false },
          { type: "select", id: "pick", label: "Pick", options: [{ value: "a", label: "A" }, { value: "b", label: "B" }], value: "a" },
          { type: "textInput", id: "note", label: "Note" },
        ],
      },
      { onEvent },
    );
    fireEvent.click(screen.getByRole("switch", { name: "On" }));
    expect(onEvent).toHaveBeenLastCalledWith({ type: "change", id: "on", value: true });
    fireEvent.change(screen.getByLabelText("Pick"), { target: { value: "b" } });
    expect(onEvent).toHaveBeenLastCalledWith({ type: "change", id: "pick", value: "b" });
    fireEvent.change(screen.getByLabelText("Note"), { target: { value: "typed" } });
    expect(onEvent).toHaveBeenCalledTimes(2);
  });

  it("submits every input in a form with its values", () => {
    const onEvent = vi.fn();
    renderTree(
      {
        type: "form",
        id: "details",
        submitLabel: "Send",
        children: [
          { type: "textInput", id: "name", label: "Name", value: "Ada" },
          { type: "switch", id: "urgent", label: "Urgent", checked: false },
          { type: "select", id: "lane", label: "Lane", options: [{ value: "x", label: "X" }, { value: "y", label: "Y" }] },
        ],
      },
      { onEvent },
    );
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Grace" } });
    fireEvent.click(screen.getByRole("switch", { name: "Urgent" }));
    fireEvent.change(screen.getByLabelText("Lane"), { target: { value: "y" } });
    expect(onEvent).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(onEvent).toHaveBeenCalledWith({ type: "submit", id: "details", values: { name: "Grace", urgent: true, lane: "y" } });
  });

  it("opens links only through the injected opener, and only for https", () => {
    const openExternal = vi.fn();
    renderTree({ type: "link", url: "https://example.com/docs", label: "Guide" }, { openExternal });
    fireEvent.click(screen.getByRole("button", { name: /Guide/ }));
    expect(openExternal).toHaveBeenCalledWith("https://example.com/docs");
    expect(screen.getByRole("button", { name: /Guide/ })).toHaveTextContent("(opens in your browser)");
  });

  it("disables a link when no opener is injected", () => {
    renderTree({ type: "link", url: "https://example.com", label: "Guide" });
    expect(screen.getByRole("button", { name: /Guide/ })).toBeDisabled();
  });

  it("draws only data URL images", () => {
    const { container } = renderTree({ type: "stack", children: [{ type: "image", src: "data:image/png;base64,iVBORw0KGgo=", alt: "Chart" }, { type: "image", src: "https://example.com/x.png", alt: "Remote" }] });
    const images = container.querySelectorAll("img");
    expect(images).toHaveLength(1);
    expect(images[0]).toHaveAttribute("alt", "Chart");
  });

  it("renders a heading at level 3 as h3 and level 2 as h2", () => {
    const { container } = renderTree({ type: "stack", children: [{ type: "heading", level: 2, text: "Top" }, { type: "heading", level: 3, text: "Sub" }] });
    expect(container.querySelector("h2")).toHaveTextContent("Top");
    expect(container.querySelector("h3")).toHaveTextContent("Sub");
  });

  it("renders a table with column scopes and only declared cells", () => {
    renderTree({ type: "table", columns: [{ id: "name", label: "Name" }, { id: "count", label: "Count", align: "end" }], rows: [{ id: "r1", cells: { name: "Ada", count: "3" } }] });
    expect(screen.getByRole("columnheader", { name: "Count" })).toHaveAttribute("scope", "col");
    expect(screen.getByRole("cell", { name: "3" })).toBeInTheDocument();
  });
});

describe("DOM hooks", () => {
  it("builds stable plugin ids", () => {
    expect(domId("com.example.notes")).toBe("com_example_notes");
    expect(domId("com.example.notes", "notes")).toBe("com_example_notes__notes");
    expect(frameIds("com.example.notes", "conversationTab", "notes").frameId).toBe("plugin-frame-com_example_notes__notes-conversationTab");
    expect(frameIds("com.example.notes", "settings", "settings").frameId).toBe("plugin-frame-com_example_notes-settings");
    expect(controlDomId("plugin-x-view", "save")).toBe("plugin-x-view-save");
  });

  it("submits an input whose id is __proto__ as an ordinary value", () => {
    const onEvent = vi.fn();
    renderTree({ type: "form", id: "f", submitLabel: "Send", children: [{ type: "textInput", id: "__proto__", label: "Proto", value: "x" }] }, { onEvent });
    fireEvent.change(screen.getByLabelText("Proto"), { target: { value: "y" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    const submit = onEvent.mock.calls[0][0] as { values: Record<string, unknown> };
    expect(Object.keys(submit.values)).toEqual(["__proto__"]);
    expect(submit.values["__proto__"]).toBe("y");
  });

  it("gives the form submit button a data hook keyed by the form id, not a duplicate DOM id", () => {
    const { container } = renderTree({ type: "form", id: "details", submitLabel: "Send", children: [] });
    const button = container.querySelector("[data-plugin-form-submit]");
    expect(button).toHaveAttribute("data-plugin-form-submit", "details");
    expect(button).not.toHaveAttribute("id");
  });

  it("gives lists and tables stable hooks, with ids derived from the action id when there is one", () => {
    const { container } = renderTree({
      type: "stack",
      children: [
        { type: "list", items: [{ id: "a", title: "A", actionId: "open-note" }] },
        { type: "table", columns: [{ id: "c", label: "C" }], rows: [] },
      ],
    });
    expect(container.querySelector("[data-plugin-list]")).toHaveAttribute("id", `${SCOPE}-list-open-note`);
    expect(container.querySelector("[data-plugin-table]")).toHaveAttribute("id", `${SCOPE}-table-1`);
  });
});
