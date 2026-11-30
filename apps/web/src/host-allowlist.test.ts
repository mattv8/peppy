import ts from "@peppy/typescript-ast";
import { BROWSER_ERROR_CODES, INVOCATIONS } from "@peppy/browser-runtime/host";
import { describe, expect, it } from "vitest";

const BRIDGE_SOURCE = "./browser-bridge.ts";
const HOST_SOURCE = "../../../packages/browser-runtime/src/host.ts";
const DESKTOP_ERROR_FIXTURE = "../../../packages/contracts/fixtures/bridge-error-codes.json";
const WORKER_PRIVATE_PREFIX = "_worker_";

/** Browser-emittable codes that the desktop fixture does not list. Adding one must be a deliberate edit here. */
const BROWSER_ONLY_ERROR_CODES = [
  "already-open", "busy", "device-revoked", "epoch-mismatch", "http-401", "http-403",
  "identity-exists", "identity-unavailable", "invalid-rotation", "request-too-large", "unavailable", "unknown-command",
];

function sourceAt(relativePath: string): string {
  const path = decodeURIComponent(new URL(relativePath, import.meta.url).pathname);
  return ts.sys.readFile(path) ?? "";
}

function bridgeCommandNames(): string[] {
  return [...sourceAt(BRIDGE_SOURCE).matchAll(/\b(?:call|mediaOpen)\(\s*"([^"]+)"/g)].map(match => match[1]!);
}

describe("renderer command allowlist", () => {
  it("handles every command the browser bridge sends", () => {
    const names = [...new Set(bridgeCommandNames())];
    const host = sourceAt(HOST_SOURCE);
    expect(names.length).toBeGreaterThan(90);
    expect(names.filter(name => !host.includes(`"${name}"`))).toEqual([]);
  });

  it("never routes renderer commands to worker-private core commands", () => {
    const renderer = [...Object.keys(INVOCATIONS), ...bridgeCommandNames()];
    expect(renderer.filter(name => name.startsWith(WORKER_PRIVATE_PREFIX))).toEqual([]);
    expect(Object.values(INVOCATIONS).map(invocation => invocation.coreCommand).filter(command => command.startsWith(WORKER_PRIVATE_PREFIX))).toEqual([]);
  });
});

describe("browser error-code allowlist", () => {
  it("is the single source of renderer codes, and differs from the desktop fixture only by the listed browser-only codes", () => {
    const desktopCodes: string[] = JSON.parse(sourceAt(DESKTOP_ERROR_FIXTURE));
    const browserOnly = [...BROWSER_ERROR_CODES].filter(code => !desktopCodes.includes(code)).sort();
    expect(browserOnly).toEqual(BROWSER_ONLY_ERROR_CODES);
  });

  it("keeps the desktop codes the browser maps to their own category", () => {
    for (const code of ["stale-draft", "draft-moved", "invalid-request", "media-pending", "contact-book-deleted"]) {
      expect(BROWSER_ERROR_CODES.has(code)).toBe(true);
    }
  });
});
