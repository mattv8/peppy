import { mkdtempSync, readFileSync, rmSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { runCli, type CliStreams } from "./cli.js";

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
    expect(runCli(["pack", exampleDir, "--out", first], capture())).toBe(0);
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

  it("prints usage for unknown commands", () => {
    const streams = capture();
    expect(runCli(["publish"], streams)).toBe(2);
    expect(streams.stderr).toContain("Usage");
  });
});
