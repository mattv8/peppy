import { describe, expect, it } from "vitest";
import { ui } from "./ui.js";
import { validateUiTree } from "./validate.js";

describe("ui builders", () => {
  it("omit unset optional fields so the JSON stays minimal", () => {
    expect(ui.stack([ui.divider()])).toEqual({ type: "stack", children: [{ type: "divider" }] });
    expect(ui.button("save", "Save")).toEqual({ type: "button", id: "save", label: "Save" });
    expect(ui.empty("Nothing")).toEqual({ type: "empty", title: "Nothing" });
  });

  it("build a tree that passes the validator", () => {
    const tree = ui.tree(
      ui.stack([
        ui.heading(2, "Inbox"),
        ui.row([ui.badge("3", "info"), ui.button("refresh", "Refresh", { variant: "secondary" })], { gap: "small", align: "between" }),
        ui.textInput("search", "Search", { placeholder: "Name", maxLength: 40 }),
        ui.switch("muted", "Mute", false, "Silence banners"),
        ui.select("sort", "Sort", [{ value: "recent", label: "Recent" }], "recent"),
        ui.form("compose", "Send", [ui.textInput("body", "Message", { multiline: true })]),
        ui.image("assets/logo.png", "Logo", { width: 64 }),
        ui.link("https://example.com", "Docs"),
      ]),
    );
    expect(validateUiTree(tree)).toEqual([]);
  });
});
