import { linkSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { collectFiles } from "./package.js";

const closeFailure = vi.hoisted(() => ({ enabled: false }));
const fileChange = vi.hoisted(() => ({ enabled: false, stats: 0 }));

vi.mock("node:fs", async (importOriginal) => {
  const fs = await importOriginal<typeof import("node:fs")>();
  return {
    ...fs,
    fstatSync(fd: number) {
      const stats = fs.fstatSync(fd);
      if (fileChange.enabled && ++fileChange.stats === 2) stats.mtimeMs += 1;
      return stats;
    },
    closeSync(fd: number) {
      fs.closeSync(fd);
      if (closeFailure.enabled) throw new Error("injected close failure");
    },
  };
});

let dir: string;
afterEach(() => {
  closeFailure.enabled = false;
  fileChange.enabled = false;
  fileChange.stats = 0;
  rmSync(dir, { recursive: true, force: true });
});

describe("collectFiles changed files", () => {
  it("rejects a file whose metadata changes during reading", () => {
    dir = mkdtempSync(join(tmpdir(), "peppy-change-"));
    writeFileSync(join(dir, "file.txt"), "contents");
    fileChange.enabled = true;
    const { files, issues } = collectFiles(dir);
    expect(fileChange.stats).toBe(2);
    expect(files).toEqual([]);
    expect(issues).toEqual(["file.txt: file changed while reading"]);
  });
});

describe("collectFiles close failures", () => {
  it("retains a read file when closing it fails", () => {
    dir = mkdtempSync(join(tmpdir(), "peppy-close-"));
    writeFileSync(join(dir, "file.txt"), "contents");
    closeFailure.enabled = true;
    const { files, issues } = collectFiles(dir);
    expect(files.map(({ path, bytes }) => [path, bytes.toString()])).toEqual([["file.txt", "contents"]]);
    expect(issues).toEqual([".: cannot read the folder (injected close failure)"]);
  });

  it("records the file issue before a close failure", () => {
    dir = mkdtempSync(join(tmpdir(), "peppy-close-"));
    writeFileSync(join(dir, "file.txt"), "contents");
    linkSync(join(dir, "file.txt"), join(dir, "link.txt"));
    closeFailure.enabled = true;
    const { files, issues } = collectFiles(dir);
    expect(files).toEqual([]);
    expect(issues).toHaveLength(2);
    expect(issues[0]).toMatch(/^(file|link)\.txt: hard links are not allowed$/);
    expect(issues[1]).toBe(".: cannot read the folder (injected close failure)");
  });
});
