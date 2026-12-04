import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { checkPackage } from "./package.js";

const manifest = {
  id: "dev.example.icons",
  name: "Icons",
  version: "1.0.0",
  apiVersion: 1,
  main: "main.js",
  icon: "assets/icon.png",
  permissions: [],
  origins: [],
  contributes: { views: [{ id: "inbox", title: "Inbox" }] },
};

const source = `peppy.register({ views: { inbox: {
  render() { return { version: 1, root: { type: "divider" } }; },
  action() { return { kind: "none" }; }
} } });`;

const PNG_HEADER = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);

let dir: string;

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "peppy-plugin-package-"));
  mkdirSync(join(dir, "assets"));
  writeFileSync(join(dir, "peppy-plugin.json"), JSON.stringify(manifest));
  writeFileSync(join(dir, "main.js"), source);
});

afterEach(() => {
  rmSync(dir, { recursive: true, force: true });
});

describe("checkPackage image rules", () => {
  it("accepts an icon whose bytes are a PNG", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    expect(checkPackage(dir).issues).toEqual([]);
  });

  it("refuses an icon with an image extension but other bytes", () => {
    writeFileSync(join(dir, "assets/icon.png"), "<svg xmlns='http://www.w3.org/2000/svg'/>");
    expect(checkPackage(dir).issues.join(" ")).toContain("icon is not a PNG, JPEG or WebP image");
  });

  it("refuses an asset whose bytes are not an image", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    writeFileSync(join(dir, "assets/logo.jpg"), "not an image");
    expect(checkPackage(dir).issues.join(" ")).toContain("assets/logo.jpg: asset is not a PNG, JPEG or WebP image");
  });
});
