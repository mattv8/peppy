/** Production stand-in for `../fixtureScenarios.ts` (see fixtureBridge.stub.ts). No page URL is read. */
import type * as scenarios from "../fixtureScenarios";

export const FIXTURE_CONNECTOR_SCENARIOS: readonly never[] = [];
export const FIXTURE_SIGNIN_SCENARIOS: readonly never[] = [];
export const FIXTURE_PLUGIN_SCENARIOS: readonly never[] = [];
export const parseFixtureScenario: typeof scenarios.parseFixtureScenario = () => ({});
export const currentFixtureScenario: typeof scenarios.currentFixtureScenario = () => ({});
