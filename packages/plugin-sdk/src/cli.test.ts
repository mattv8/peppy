import { chmodSync, lstatSync, mkdtempSync, readFileSync, rmSync, writeFileSync, mkdirSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { runCli, type CliStreams } from "./cli.js";

const cleanupFailure = vi.hoisted(() => ({ enabled: false }));
vi.mock("node:fs", async (importOriginal) => {
  const fs = await importOriginal<typeof import("node:fs")>();
  return {
    ...fs,
    rmSync(path: string, options?: { recursive?: boolean; force?: boolean }) {
      if (cleanupFailure.enabled && path.includes(".peppy-pack-")) throw new Error("cleanup failed");
      return fs.rmSync(path, options);
    },
  };
});

const exampleDir = fileURLToPath(new URL("../examples/hello", import.meta.url));

function capture(): CliStreams & { stdout: string; stderr: string } {
  const streams = {
    stdout: "",
    stderr: "",
    out(text: string) {
      streams.stdout += text;
    },
    err(text: string) {
      streams.stderr += text;
    },
  };
  return streams;
}

let work: string;

beforeEach(() => {
  work = mkdtempSync(join(tmpdir(), "peppy-plugin-sdk-"));
});

afterEach(() => {
  rmSync(work, { recursive: true, force: true });
});

describe("peppy-plugin CLI", () => {
  it("checks the hello example", () => {
    const streams = capture();
    expect(runCli(["check", exampleDir], streams)).toBe(0);
    expect(streams.stdout).toMatch(/^ok: dev\.peppy\.hello 0\.1\.0/);
    expect(streams.stderr).toContain("trusted source only");
  });

  it("reports manifest problems with exit code 1", () => {
    const dir = join(work, "bad");
    mkdirSync(dir);
    writeFileSync(join(dir, "peppy-plugin.json"), JSON.stringify({ id: "bad", main: "main.js" }));
    writeFileSync(join(dir, "main.js"), "peppy.register({});");
    const streams = capture();
    expect(runCli(["check", dir], streams)).toBe(1);
    expect(streams.stderr).toContain("manifest.id");
  });

  it("refuses a main.js whose registration does not match the manifest", () => {
    const dir = join(work, "mismatch");
    mkdirSync(dir);
    writeFileSync(
      join(dir, "peppy-plugin.json"),
      JSON.stringify({
        id: "dev.example.mismatch",
        name: "Mismatch",
        version: "1.0.0",
        apiVersion: 1,
        main: "main.js",
        permissions: [],
        origins: [],
        contributes: { views: [{ id: "inbox", title: "Inbox" }] },
      }),
    );
    writeFileSync(join(dir, "main.js"), "peppy.register({});");
    const streams = capture();
    expect(runCli(["check", dir], streams)).toBe(1);
    expect(streams.stderr).toContain("main.js");
  });

  it("packs the hello example deterministically with peppy-plugin.json at the root", () => {
    const first = join(work, "one", "hello.zip");
    const second = join(work, "two", "hello.zip");
    const streams = capture();
    expect(runCli(["pack", exampleDir, "--out", first], streams)).toBe(0);
    expect(streams.stderr).toContain("trusted source only");
    expect(runCli(["pack", exampleDir, "--out", second], capture())).toBe(0);
    const bytes = readFileSync(first);
    expect(bytes.toString("latin1").includes("peppy-plugin.json")).toBe(true);
    expect(bytes.equals(readFileSync(second))).toBe(true);
  });

  it("refuses to write the ZIP inside the plugin folder", () => {
    const streams = capture();
    expect(runCli(["pack", exampleDir, "--out", join(exampleDir, "hello.zip")], streams)).toBe(2);
    expect(streams.stderr).toContain("outside");
  });

  it("does not write through an output symlink", () => {
    const sentinel = join(work, "sentinel");
    const output = join(work, "out.zip");
    writeFileSync(sentinel, "unchanged");
    symlinkSync(sentinel, output);
    expect(runCli(["pack", exampleDir, "--out", output], capture())).toBe(0);
    expect(lstatSync(output).isSymbolicLink()).toBe(false);
    expect(readFileSync(sentinel, "utf8")).toBe("unchanged");
  });

  it("refuses an output parent alias into the package", () => {
    const root = join(work, "plugin");
    mkdirSync(root);
    writeFileSync(join(root, "peppy-plugin.json"), readFileSync(join(exampleDir, "peppy-plugin.json")));
    writeFileSync(join(root, "main.js"), readFileSync(join(exampleDir, "main.js")));
    const alias = join(work, "alias");
    symlinkSync(root, alias);
    const streams = capture();
    expect(runCli(["pack", root, "--out", join(alias, "out.zip")], streams)).toBe(2);
    expect(streams.stderr).toContain("outside");
  });

  it("preserves restrictive permissions on an existing archive", () => {
    const output = join(work, "out.zip");
    writeFileSync(output, "old");
    chmodSync(output, 0o600);
    expect(runCli(["pack", exampleDir, "--out", output], capture())).toBe(0);
    expect(lstatSync(output).mode & 0o777).toBe(0o600);
  });

  it("returns the write failure even if temporary cleanup also fails", () => {
    const output = join(work, "existing-directory");
    mkdirSync(output);
    const streams = capture();
    cleanupFailure.enabled = true;
    try {
      expect(runCli(["pack", exampleDir, "--out", output], streams)).toBe(1);
      expect(streams.stderr).toContain("cannot write ZIP");
      expect(streams.stderr).toContain("could not remove");
    } finally {
      cleanupFailure.enabled = false;
    }
  });

  it("prints usage for unknown commands", () => {
    const streams = capture();
    expect(runCli(["publish"], streams)).toBe(2);
    expect(streams.stderr).toContain("Usage");
  });
});
