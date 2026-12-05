/**
 * Production stand-in for `../fixtureBridge.ts`. `vite.config.ts` aliases the fixture modules to these stubs for
 * `vite build` only, so production chunks carry no fixture code or data. Names and types match the real exports.
 * `bridge.ts` never selects the fixture in production, so `fixtureBridge` is an empty object that is never called.
 */
import type * as fixture from "../fixtureBridge";

export const fixtureBridge = {} as typeof fixture.fixtureBridge;
export const fixtureWhatsAppConversations: typeof fixture.fixtureWhatsAppConversations = [];
export const fixtureReactionConversations: typeof fixture.fixtureReactionConversations = [];
export const addFixtureMessageForTests: typeof fixture.addFixtureMessageForTests = () => undefined;
export const mergeFixtureConversation: typeof fixture.mergeFixtureConversation = () => () => undefined;
export const setFixtureContactDeleteGateForTests: typeof fixture.setFixtureContactDeleteGateForTests = () => undefined;
export const resetFixtureDiagnosticsForTests: typeof fixture.resetFixtureDiagnosticsForTests = () => undefined;
