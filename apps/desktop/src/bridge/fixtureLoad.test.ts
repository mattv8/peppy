import { afterEach, describe, expect, it, vi } from "vitest";

// The page URL carries every fixture scenario. Production bundles import the fixture bridge statically,
// so reading the URL must wait for a fixture bridge call, never for import.
const PAGE_SEARCH = "?connector=consent-error&plugins=errors";

/**
 * Lists the query strings that URLSearchParams parses while `run` executes. jsdom will not let a test
 * replace `window.location.search`, so the parser is the observable point where the page URL gets read.
 */
async function recordParsedSearches(run: () => Promise<unknown>): Promise<string[]> {
  const parsed: string[] = [];
  const RealSearchParams = URLSearchParams;
  vi.stubGlobal("URLSearchParams", class extends RealSearchParams {
    constructor(init?: ConstructorParameters<typeof RealSearchParams>[0]) {
      super(init);
      parsed.push(String(init ?? ""));
    }
  });
  try {
    await run();
  } finally {
    vi.unstubAllGlobals();
  }
  return parsed;
}

afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, "", "/");
});

describe("fixture load", () => {
  it("does not read the page URL while the bridge module is imported", async () => {
    window.history.replaceState(null, "", `/${PAGE_SEARCH}`);
    vi.resetModules();
    const parsed = await recordParsedSearches(() => import("./bridge"));
    expect(parsed).not.toContain(PAGE_SEARCH);
  });

  it("reads the page URL on the first fixture bridge call, and only once", async () => {
    window.history.replaceState(null, "", `/${PAGE_SEARCH}`);
    vi.resetModules();
    const { fixtureBridge } = await import("./fixtureBridge");
    const parsed = await recordParsedSearches(async () => {
      await fixtureBridge.connectors_status!();
      await fixtureBridge.plugin_render!({ pluginId: "com.example.notes", surface: { kind: "view", id: "inbox" }, locale: "en-US", theme: "light" });
    });
    expect(parsed.filter(search => search === PAGE_SEARCH)).toHaveLength(1);
  });
});
