import { describe, expect, it } from "vitest";
import { MAX_IMAGE_BYTES, MAX_REWRITTEN_TREE_BYTES, MAX_TREE_DEPTH, MAX_TREE_NODES, validateUiTree } from "./validateTree";

const tree = (root: unknown) => ({ version: 1, root });
const PNG = "data:image/png;base64,iVBORw0KGgo=";

describe("validateUiTree", () => {
  it("accepts a tree with every node type", () => {
    const result = validateUiTree(
      tree({
        type: "stack",
        children: [
          { type: "heading", level: 2, text: "Notes" },
          { type: "text", text: "Line one\nLine two", muted: true },
          { type: "row", align: "between", children: [{ type: "badge", text: "New", tone: "info" }] },
          { type: "list", items: [{ id: "a", title: "Ada", actionId: "open" }] },
          { type: "table", columns: [{ id: "c", label: "Count", align: "end" }], rows: [{ id: "r", cells: { c: "3" } }] },
          { type: "keyValue", items: [{ label: "Phone", value: "+15550001111" }] },
          { type: "button", id: "save", label: "Save", variant: "primary" },
          { type: "link", url: "https://example.com", label: "Docs" },
          { type: "textInput", id: "note", label: "Note", multiline: true, maxLength: 200 },
          { type: "select", id: "pick", label: "Pick", options: [{ value: "a", label: "A" }], value: "a" },
          { type: "switch", id: "on", label: "On", checked: true },
          { type: "form", id: "f", submitLabel: "Send", children: [{ type: "textInput", id: "q", label: "Q" }] },
          { type: "divider" },
          { type: "empty", title: "Nothing", text: "Yet" },
          { type: "image", src: PNG, alt: "" },
        ],
      }),
    );
    expect(result.ok).toBe(true);
  });

  it("rejects a wrong version and a non-object", () => {
    expect(validateUiTree({ version: 2, root: { type: "divider" } }).ok).toBe(false);
    expect(validateUiTree(null).ok).toBe(false);
  });

  it("rejects image sources other than data URLs of png, jpeg or webp", () => {
    for (const src of ["assets/icon.png", "data:image/gif;base64,R0lGOD", "https://example.com/a.png", "data:image/svg+xml;base64,PHN2Zz4="]) {
      expect(validateUiTree(tree({ type: "image", src, alt: "" })).ok).toBe(false);
    }
  });

  it("rejects links that are not https", () => {
    expect(validateUiTree(tree({ type: "link", url: "http://example.com", label: "x" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "link", url: "javascript:alert(1)", label: "x" })).ok).toBe(false);
  });

  it("refuses script, data and srcdoc navigation or embedding on links and images", () => {
    expect(validateUiTree(tree({ type: "link", url: "data:text/html,<b>x</b>", label: "x" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "link", url: "JavaScript:alert(1)", label: "x" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "link", url: "https://example.com", label: "x", srcdoc: "<b>x</b>" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "image", src: "data:text/html;base64,PGI+eDwvYj4=", alt: "" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "image", src: PNG, alt: "", srcdoc: "<b>x</b>" })).ok).toBe(false);
  });

  it("rejects control characters outside body text and allows line breaks in body text", () => {
    expect(validateUiTree(tree({ type: "heading", level: 3, text: "a\u0007b" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "heading", level: 3, text: "a\nb" })).ok).toBe(true);
    expect(validateUiTree(tree({ type: "text", text: "a\u0007b" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "text", text: "a\tb\nc" })).ok).toBe(true);
  });

  it("enforces the node count and depth caps", () => {
    const children = Array.from({ length: MAX_TREE_NODES }, () => ({ type: "divider" }));
    expect(validateUiTree(tree({ type: "stack", children })).ok).toBe(false);
    let deep: unknown = { type: "divider" };
    for (let depth = 1; depth < MAX_TREE_DEPTH; depth += 1) deep = { type: "stack", children: [deep] };
    expect(validateUiTree(tree(deep)).ok).toBe(true);
    expect(validateUiTree(tree({ type: "stack", children: [deep] })).ok).toBe(false);
  });

  it("rejects duplicate control ids and a list actionId that equals a control id", () => {
    expect(validateUiTree(tree({ type: "stack", children: [{ type: "button", id: "x", label: "a" }, { type: "button", id: "x", label: "b" }] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "stack", children: [{ type: "button", id: "x", label: "a" }, { type: "list", items: [{ id: "i", title: "t", actionId: "x" }] }] })).ok).toBe(false);
  });

  it("rejects a form nested in a form and submit labels that are empty", () => {
    expect(validateUiTree(tree({ type: "form", id: "a", submitLabel: "Go", children: [{ type: "form", id: "b", submitLabel: "Go", children: [] }] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "form", id: "a", submitLabel: "", children: [] })).ok).toBe(false);
  });

  it("rejects a select whose value is not an option", () => {
    expect(validateUiTree(tree({ type: "select", id: "s", label: "S", options: [{ value: "a", label: "A" }], value: "b" })).ok).toBe(false);
  });

  it("rejects unknown node types", () => {
    expect(validateUiTree(tree({ type: "iframe", src: "https://example.com" })).ok).toBe(false);
  });

  it("rejects a carriage return in body text but keeps line feeds and tabs", () => {
    expect(validateUiTree(tree({ type: "text", text: "a\rb" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "heading", level: 2, text: "a\rb" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "empty", title: "t", text: "a\rb" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "text", text: "a\r\nb" })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "text", text: "a\n\tb" })).ok).toBe(true);
  });

  it("rejects unknown fields on every node, list item, table column, row, key value and option", () => {
    expect(validateUiTree(tree({ type: "text", text: "a", extra: true })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "divider", extra: 1 })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "stack", children: [{ type: "heading", level: 2, text: "a", extra: 1 }] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "list", items: [{ id: "a", title: "t", extra: 1 }] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "list", items: [{ id: "a", title: "t", badge: { text: "b", extra: 1 } }] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "table", columns: [{ id: "c", label: "C", extra: 1 }], rows: [] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "table", columns: [{ id: "c", label: "C" }], rows: [{ id: "r", cells: {}, extra: 1 }] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "keyValue", items: [{ label: "a", value: "b", extra: 1 }] })).ok).toBe(false);
    expect(validateUiTree(tree({ type: "select", id: "s", label: "S", options: [{ value: "a", label: "A", extra: 1 }] })).ok).toBe(false);
    expect(validateUiTree({ version: 1, root: { type: "divider" }, extra: 1 }).ok).toBe(false);
  });

  it("rejects a plugin field whose name matches a prototype property", () => {
    expect(validateUiTree(tree({ type: "constructor" })).ok).toBe(false);
  });

  it("accepts a 512 KiB image and rejects one byte more", () => {
    const atLimit = "data:image/png;base64," + "A".repeat(699_051) + "=";
    const overLimit = "data:image/png;base64," + "A".repeat(699_052);
    expect(MAX_IMAGE_BYTES).toBe(512 * 1024);
    expect(validateUiTree(tree({ type: "image", src: atLimit, alt: "" })).ok).toBe(true);
    expect(validateUiTree(tree({ type: "image", src: overLimit, alt: "" })).ok).toBe(false);
  });

  it("rejects a tree over 4 MiB after image rewrite, while image bytes do not count toward the 256 KiB pre-rewrite cap", () => {
    const image = "data:image/png;base64," + "A".repeat(666_668);
    const images = Array.from({ length: 6 }, () => ({ type: "image", src: image, alt: "" }));
    expect(validateUiTree(tree({ type: "stack", children: images })).ok).toBe(true);
    const tooMany = Array.from({ length: 7 }, () => ({ type: "image", src: image, alt: "" }));
    const result = validateUiTree(tree({ type: "stack", children: tooMany }));
    expect(result).toEqual({ ok: false, reason: "tree exceeds 4 MiB after image rewrite" });
    expect(MAX_REWRITTEN_TREE_BYTES).toBe(4 * 1024 * 1024);
  });

  it("counts text bytes, not image bytes, against the 256 KiB cap", () => {
    const text = Array.from({ length: 70 }, () => ({ type: "text", text: "x".repeat(4000) }));
    const result = validateUiTree(tree({ type: "stack", children: text }));
    expect(result.ok ? "" : result.reason).toBe("tree exceeds 256 KiB");
  });
});
