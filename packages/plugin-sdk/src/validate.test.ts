import { describe, expect, it } from "vitest";
import { checkRelativePath, imageMime, validateActionResult, validateManifest, validateUiTree } from "./validate.js";

const validManifest = {
  id: "com.example.notes",
  name: "Notes",
  version: "1.0.0",
  apiVersion: 1,
  main: "main.js",
  permissions: ["storage"],
  origins: ["https://api.example.com"],
  contributes: { views: [{ id: "inbox", title: "Inbox", icon: "inbox" }] },
};

function withManifest(changes: Record<string, unknown>): unknown {
  return { ...validManifest, ...changes };
}

function treeOf(root: unknown): unknown {
  return { version: 1, root };
}

describe("runtime output boundaries", () => {
  it("requires image alt but permits empty alt", () => {
    expect(validateUiTree(treeOf({ type: "image", src: "a.png" }))).not.toEqual([]);
    expect(validateUiTree(treeOf({ type: "image", src: "a.png", alt: "" }))).toEqual([]);
  });

  it("requires action fields and enforces byte-sized identifiers and basenames", () => {
    for (const result of [
      { kind: "notice", text: "ok" },
      { kind: "attach", name: "x", bytesBase64: "" },
      ...[".", "..", "é".repeat(128)].map((name) => ({ kind: "attach", name, mediaType: "image/png", bytesBase64: "" })),
      { kind: "open", conversationId: "é".repeat(128) },
    ]) expect(validateActionResult(result)).not.toEqual([]);
    expect(validateActionResult({ kind: "open", conversationId: "é".repeat(127) })).toEqual([]);
  });
});

describe("validateManifest", () => {
  it("requires phone:rules when phone:sends is granted", () => {
    expect(validateManifest(withManifest({ permissions: ["phone:rules"] }))).toEqual([]);
    expect(validateManifest(withManifest({ permissions: ["phone:rules", "phone:sends"] }))).toEqual([]);
    expect(validateManifest(withManifest({ permissions: ["phone:sends"] }))).not.toEqual([]);
    expect(validateManifest(withManifest({ permissions: ["phone:status"] }))).not.toEqual([]);
  });

  it("accepts Rust semver boundaries and rejects invalid core and prerelease numbers", () => {
    for (const version of [
      "18446744073709551615.0.0",
      "0.18446744073709551615.0",
      "0.0.18446744073709551615",
      `1.0.0-${"a".repeat(3994)}`,
      "1.2.3-0.01a.18446744073709551616",
    ]) expect(validateManifest(withManifest({ version })), version).toEqual([]);
    for (const version of [
      "18446744073709551616.0.0", "0.18446744073709551616.0", "0.0.18446744073709551616",
      "1.2.3-01", "1.2.3-a.00", "01.2.3", "1.2.3+build", `1.0.0-${"a".repeat(3995)}`,
    ]) expect(validateManifest(withManifest({ version })), version.slice(0, 40)).not.toEqual([]);
  });

  it("requires lower-case extensions on manifest icons", () => {
    expect(validateManifest(withManifest({ icon: "assets/icon.png" }))).toEqual([]);
    expect(validateManifest(withManifest({ icon: "assets/icon.PNG" }))).not.toEqual([]);
  });

  it("validates conversation tab networks", () => {
    const manifest = (networks: unknown) => withManifest({ contributes: { conversationTabs: [{ id: "info", title: "Info", networks }] } });
    expect(validateManifest(manifest(["whatsapp", "phone"]))).toEqual([]);
    for (const networks of [[], ["phone", "phone"], ["Bad"], ["a", "b", "c", "d", "e", "f", "g", "h", "i"], null]) {
      expect(validateManifest(manifest(networks))).not.toEqual([]);
    }
  });
  it("accepts a minimal valid manifest", () => {
    expect(validateManifest(validManifest)).toEqual([]);
  });

  it("rejects a manifest without contributions", () => {
    expect(validateManifest(withManifest({ contributes: {} }))).not.toEqual([]);
    expect(validateManifest(withManifest({ contributes: { views: [] } }))).not.toEqual([]);
  });

  it("rejects an id without two labels or with capitals", () => {
    expect(validateManifest(withManifest({ id: "notes" }))).not.toEqual([]);
    expect(validateManifest(withManifest({ id: "Com.example.notes" }))).not.toEqual([]);
  });

  it("rejects an apiVersion other than 1, a non-semver version and build metadata", () => {
    expect(validateManifest(withManifest({ apiVersion: 2 }))).not.toEqual([]);
    expect(validateManifest(withManifest({ version: "1.0" }))).not.toEqual([]);
    expect(validateManifest(withManifest({ version: "1.0.0+build" }))).not.toEqual([]);
  });

  it("rejects unknown fields", () => {
    expect(validateManifest(withManifest({ surprise: true }))).toEqual([
      "manifest.surprise: is not a known field",
    ]);
  });

  it("rejects permissions outside the list and duplicates", () => {
    expect(validateManifest(withManifest({ permissions: ["messages:send"] }))).not.toEqual([]);
    expect(validateManifest(withManifest({ permissions: ["storage", "storage"] }))).not.toEqual([]);
  });

  it("accepts only https origins without paths, uppercase or IP literals", () => {
    for (const origin of ["http://api.example.com", "https://API.example.com", "https://10.0.0.1", "https://api.example.com/x", "https://[::1]"]) {
      expect(validateManifest(withManifest({ origins: [origin] }))).not.toEqual([]);
    }
    expect(validateManifest(withManifest({ origins: ["https://api.example.com:8443"] }))).toEqual([]);
  });

  it("caps contributions and titles", () => {
    const views = Array.from({ length: 4 }, (_, index) => ({ id: `v${index}`, title: "View" }));
    expect(validateManifest(withManifest({ contributes: { views } }))).not.toEqual([]);
    expect(validateManifest(withManifest({ contributes: { views: [{ id: "inbox", title: "x".repeat(33) }] } }))).not.toEqual([]);
  });

  it("rejects a main that is not a .js file or escapes the package", () => {
    expect(validateManifest(withManifest({ main: "main.ts" }))).not.toEqual([]);
    expect(validateManifest(withManifest({ main: "../main.js" }))).not.toEqual([]);
  });

  it("requires a PNG, JPEG or WebP icon", () => {
    expect(validateManifest(withManifest({ icon: "assets/icon.gif" }))).not.toEqual([]);
    expect(validateManifest(withManifest({ icon: "assets/icon.webp" }))).toEqual([]);
  });
});

describe("checkRelativePath", () => {
  it("refuses traversal, absolute, backslash and reserved names", () => {
    expect(checkRelativePath("../x.js")).toBeDefined();
    expect(checkRelativePath("/x.js")).toBeDefined();
    expect(checkRelativePath("a\\b.js")).toBeDefined();
    expect(checkRelativePath("CON.txt")).toBeDefined();
    expect(checkRelativePath("assets/icon.png")).toBeUndefined();
  });
});

describe("validateUiTree", () => {
  it("accepts a tree with each node type", () => {
    const tree = treeOf({
      type: "stack",
      children: [
        { type: "heading", level: 2, text: "Title" },
        { type: "text", text: "Line one\nLine two", tone: "info" },
        { type: "badge", text: "New" },
        { type: "button", id: "save", label: "Save", variant: "primary" },
        { type: "textInput", id: "name", label: "Name", maxLength: 20 },
        { type: "switch", id: "on", label: "On", checked: true },
        { type: "select", id: "pick", label: "Pick", options: [{ value: "a", label: "A" }], value: "a" },
        { type: "keyValue", items: [{ label: "k", value: "v" }] },
        { type: "table", columns: [{ id: "c", label: "C" }], rows: [{ id: "r", cells: { c: "1" } }] },
        { type: "list", items: [{ id: "i", title: "Item", actionId: "open" }] },
        { type: "divider" },
        { type: "empty", title: "Nothing" },
        { type: "link", url: "https://example.com", label: "Example" },
        { type: "image", src: "assets/logo.png", alt: "Logo", width: 32 },
        { type: "form", id: "f", submitLabel: "Send", children: [{ type: "switch", id: "s", label: "S", checked: false }] },
      ],
    });
    expect(validateUiTree(tree)).toEqual([]);
  });

  it("rejects an unknown node type and unknown fields", () => {
    expect(validateUiTree(treeOf({ type: "iframe", src: "x" }))).not.toEqual([]);
    expect(validateUiTree(treeOf({ type: "divider", onClick: "x" }))).not.toEqual([]);
  });

  it("enforces depth 12 and the 2,000-node limit", () => {
    let deep: unknown = { type: "divider" };
    for (let index = 0; index < 12; index += 1) {
      deep = { type: "stack", children: [deep] };
    }
    expect(validateUiTree(treeOf(deep)).join(" ")).toContain("depth");

    const wide = { type: "stack", children: Array.from({ length: 2001 }, () => ({ type: "divider" })) };
    expect(validateUiTree(treeOf(wide)).join(" ")).toContain("2,000 nodes");
  });

  it("rejects duplicate ids and a form nested in a form", () => {
    const duplicate = { type: "stack", children: [{ type: "button", id: "a", label: "A" }, { type: "button", id: "a", label: "B" }] };
    expect(validateUiTree(treeOf(duplicate))).not.toEqual([]);
    const nested = { type: "form", id: "outer", submitLabel: "Go", children: [{ type: "form", id: "inner", submitLabel: "Go", children: [] }] };
    expect(validateUiTree(treeOf(nested)).join(" ")).toContain("nested");
  });

  it("requires select values to be one of the options", () => {
    const select = { type: "select", id: "pick", label: "Pick", options: [{ value: "a", label: "A" }], value: "z" };
    expect(validateUiTree(treeOf(select))).not.toEqual([]);
  });

  it("rejects a list actionId that equals another node id", () => {
    const tree = treeOf({
      type: "stack",
      children: [
        { type: "button", id: "open", label: "Open" },
        { type: "list", items: [{ id: "i", title: "Item", actionId: "open" }] },
      ],
    });
    expect(validateUiTree(tree).join(" ")).toContain("actionId");
  });

  it("refuses images and links outside the rules", () => {
    expect(validateUiTree(treeOf({ type: "image", src: "https://example.com/a.png", alt: "x" }))).not.toEqual([]);
    expect(validateUiTree(treeOf({ type: "link", url: "http://example.com", label: "x" }))).not.toEqual([]);
  });

  it("requires non-empty labels and headings", () => {
    expect(validateUiTree(treeOf({ type: "heading", level: 2, text: "" }))).not.toEqual([]);
    expect(validateUiTree(treeOf({ type: "button", id: "b", label: "" }))).not.toEqual([]);
  });

  it("rejects control characters outside text bodies", () => {
    expect(validateUiTree(treeOf({ type: "heading", level: 2, text: "a\u0007b" }))).not.toEqual([]);
    expect(validateUiTree(treeOf({ type: "text", text: "a\tb\nc" }))).toEqual([]);
  });
});

describe("validateActionResult", () => {
  it("accepts each result kind", () => {
    expect(validateActionResult({ kind: "none" })).toEqual([]);
    expect(validateActionResult({ kind: "insert", text: "Hello" })).toEqual([]);
    expect(validateActionResult({ kind: "notice", tone: "info", text: "Saved" })).toEqual([]);
    expect(validateActionResult({ kind: "copy", text: "code" })).toEqual([]);
    expect(validateActionResult({ kind: "open", conversationId: "c1" })).toEqual([]);
    expect(validateActionResult({ kind: "attach", name: "a.png", mediaType: "image/png", bytesBase64: "iVBORw==" })).toEqual([]);
    expect(validateActionResult({ kind: "render", tree: treeOf({ type: "divider" }) })).toEqual([]);
  });

  it("rejects unknown kinds, a path as an attachment name and bad base64", () => {
    expect(validateActionResult({ kind: "send", text: "x" })).not.toEqual([]);
    expect(validateActionResult({ kind: "attach", name: "dir/a.png", mediaType: "image/png", bytesBase64: "iVBORw==" })).not.toEqual([]);
    expect(validateActionResult({ kind: "attach", name: "a.png", mediaType: "image/png", bytesBase64: "not base64!" })).not.toEqual([]);
  });

  it("requires notice text to be 1 to 280 characters with no control characters", () => {
    expect(validateActionResult({ kind: "notice", tone: "info", text: "x".repeat(280) })).toEqual([]);
    expect(validateActionResult({ kind: "notice", tone: "info", text: "" }).join(" ")).toContain("1 to 280");
    expect(validateActionResult({ kind: "notice", tone: "info", text: "x".repeat(281) }).join(" ")).toContain("1 to 280");
    for (const text of ["a\u0000b", "a\tb", "a\nb", "a\u001bb", "a\u007fb"]) {
      expect(validateActionResult({ kind: "notice", tone: "info", text }).join(" ")).toContain("control");
    }
  });

  it("allows only tab and newline among control characters in insert and copy text", () => {
    expect(validateActionResult({ kind: "insert", text: "line1\nline2\tend" })).toEqual([]);
    expect(validateActionResult({ kind: "copy", text: "line1\nline2\tend" })).toEqual([]);
    expect(validateActionResult({ kind: "insert", text: "a\u0000b" }).join(" ")).toContain("control");
    expect(validateActionResult({ kind: "insert", text: "\u001b[31mred\u001b[0m" }).join(" ")).toContain("control");
    expect(validateActionResult({ kind: "copy", text: "a\u007fb" }).join(" ")).toContain("control");
    expect(validateActionResult({ kind: "copy", text: "\r\n" }).join(" ")).toContain("control");
    expect(validateActionResult({ kind: "insert", text: "x".repeat(4000) })).toEqual([]);
    expect(validateActionResult({ kind: "copy", text: "x".repeat(4001) }).join(" ")).toContain("4000");
  });
});

describe("Rust parity rules", () => {
  it("rejects an origin whose port the URL parser refuses instead of throwing", () => {
    const issues = validateManifest(withManifest({ origins: ["https://api.example.com:99999"] }));
    expect(issues.join(" ")).toContain("port");
    expect(validateManifest(withManifest({ origins: ["https://api.example.com:08"] }))).not.toEqual([]);
  });

  it("caps list item titles and labels at 120 characters", () => {
    const list = (title: string) => treeOf({ type: "list", items: [{ id: "i", title }] });
    expect(validateUiTree(list("x".repeat(120)))).toEqual([]);
    expect(validateUiTree(list("x".repeat(121)))).not.toEqual([]);
    expect(validateUiTree(treeOf({ type: "keyValue", items: [{ label: "", value: "v" }] }))).not.toEqual([]);
  });

  it("refuses names with characters Windows forbids, long names and extra reserved names", () => {
    expect(checkRelativePath("a:b.js")).toBeDefined();
    expect(checkRelativePath('a"b.js')).toBeDefined();
    expect(checkRelativePath("x".repeat(256) + ".js")).toBeDefined();
    expect(checkRelativePath(`assets/${"é".repeat(200)}.png`)).toBeDefined();
    expect(checkRelativePath("LPT1.js")).toBeDefined();
    expect(checkRelativePath("COM0.js")).toBeUndefined();
    expect(checkRelativePath("a".repeat(1025))).toBeDefined();
  });

  it("refuses an action result above 1.5 MiB serialized", () => {
    expect(validateActionResult({ kind: "none", padding: "x".repeat(1.6 * 1024 * 1024) }).join(" ")).toContain("1.5 MiB");
  });

  it("refuses an attachment that decodes to more than 1 MiB", () => {
    const bytes = Buffer.alloc(1024 * 1024 + 1).toString("base64");
    expect(validateActionResult({ kind: "attach", name: "a.png", mediaType: "image/png", bytesBase64: bytes }).join(" ")).toContain("decodes to more than 1 MiB");
  });
});

describe("imageMime", () => {
  it("recognizes PNG, JPEG and WebP magic numbers only", () => {
    expect(imageMime(Buffer.from("\x89PNG\r\n\x1a\nxx", "latin1"))).toBe("image/png");
    expect(imageMime(Buffer.from([0xff, 0xd8, 0xff, 0xe0]))).toBe("image/jpeg");
    expect(imageMime(Buffer.from("RIFF\0\0\0\0WEBPVP8 ", "latin1"))).toBe("image/webp");
    expect(imageMime(Buffer.from("<svg/>"))).toBeUndefined();
    expect(imageMime(Buffer.from("RIFF\0\0\0\0WAVE", "latin1"))).toBeUndefined();
  });
});
