import { linkSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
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
  it("rejects uppercase manifest icons while accepting uppercase assets", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    writeFileSync(join(dir, "assets/extra.PNG"), PNG_HEADER);
    expect(checkPackage(dir).issues).toEqual([]);
    writeFileSync(join(dir, "peppy-plugin.json"), JSON.stringify({ ...manifest, icon: "assets/extra.PNG" }));
    expect(checkPackage(dir).issues).not.toEqual([]);
  });

  it("rejects invalid registration entries", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    writeFileSync(join(dir, "main.js"), "peppy.register({ views: { inbox: 1 } });");
    expect(checkPackage(dir).issues).not.toEqual([]);
  });

  it("checks manifest semver through the package entry point", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    writeFileSync(join(dir, "peppy-plugin.json"), JSON.stringify({ ...manifest, version: "1.0.0-01" }));
    expect(checkPackage(dir).issues).not.toEqual([]);
    writeFileSync(join(dir, "peppy-plugin.json"), JSON.stringify({ ...manifest, version: `1.0.0-${"a".repeat(100)}` }));
    expect(checkPackage(dir).issues).toEqual([]);
  });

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

describe("checkPackage input safety", () => {
  it("rejects a UTF-8 BOM at the start of the manifest", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    writeFileSync(join(dir, "peppy-plugin.json"), `\uFEFF${JSON.stringify(manifest)}`);
    expect(checkPackage(dir).zip).toBeUndefined();
    expect(checkPackage(dir).issues.join(" ")).toContain("peppy-plugin.json");
  });

  it("rejects a multiply linked file", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    linkSync(join(dir, "main.js"), join(dir, "copy.js"));
    expect(checkPackage(dir).issues.join(" ")).toContain("hard links");
  });

  it("rejects invalid UTF-8 source", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    writeFileSync(join(dir, "main.js"), Buffer.from([0xff]));
    expect(checkPackage(dir).issues.join(" ")).toContain("UTF-8");
  });

  it("rejects an oversized file before packaging", () => {
    writeFileSync(join(dir, "assets/icon.png"), PNG_HEADER);
    writeFileSync(join(dir, "large.bin"), Buffer.alloc(4 * 1024 * 1024 + 1));
    const result = checkPackage(dir);
    expect(result.issues.join(" ")).toContain("size limit");
    expect(result.zip).toBeUndefined();
  });

  it("rejects a symlink as the package root", () => {
    const alias = `${dir}-alias`;
    symlinkSync(dir, alias);
    try {
      expect(checkPackage(alias).issues.join(" ")).toContain("symbolic links");
    } finally {
      rmSync(alias);
    }
  });
});
