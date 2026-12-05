/**
 * Fixture-only scenario selectors (`?connector=…`, `?signin=…`, `?plugins=…`). Read on the first fixture bridge call.
 * Only `fixtureBridge.ts` imports this module; no production code path reads these values.
 */
export const FIXTURE_CONNECTOR_SCENARIOS = ["waiting", "not-owner", "not-configured", "load-error", "readonly", "logout-error", "consent-error"] as const;
export const FIXTURE_SIGNIN_SCENARIOS = ["choose", "code", "input", "failed"] as const;
/** `stopped`: the notes and translate plugins report a stopped runtime. `errors`: their render and action calls fail. */
export const FIXTURE_PLUGIN_SCENARIOS = ["stopped", "errors"] as const;

export type FixtureConnectorScenario = (typeof FIXTURE_CONNECTOR_SCENARIOS)[number];
export type FixtureSigninScenario = (typeof FIXTURE_SIGNIN_SCENARIOS)[number];
export type FixturePluginScenario = (typeof FIXTURE_PLUGIN_SCENARIOS)[number];
export type FixtureScenario = { connector?: FixtureConnectorScenario; signin?: FixtureSigninScenario; plugins?: FixturePluginScenario };

/** Keeps only the documented values; anything else is ignored, so a typo gives the default fixture. */
export function parseFixtureScenario(search: string): FixtureScenario {
  const params = new URLSearchParams(search);
  const connector = FIXTURE_CONNECTOR_SCENARIOS.find(value => value === params.get("connector"));
  const signin = FIXTURE_SIGNIN_SCENARIOS.find(value => value === params.get("signin"));
  const plugins = FIXTURE_PLUGIN_SCENARIOS.find(value => value === params.get("plugins"));
  return { ...(connector ? { connector } : {}), ...(signin ? { signin } : {}), ...(plugins ? { plugins } : {}) };
}

let pageScenario: FixtureScenario | undefined;

/**
 * The scenario from the page URL. It is read on the first call from a fixture bridge method and kept after that,
 * never at import: production bundles import the fixture bridge statically, and must not read the URL.
 */
export function currentFixtureScenario(): FixtureScenario {
  pageScenario ??= parseFixtureScenario(typeof window === "undefined" ? "" : window.location.search);
  return pageScenario;
}
