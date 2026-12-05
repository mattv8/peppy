/** Fixture-only translations for the Translate plugin, keyed by fixture message id. A message without an entry can't be translated in the fixture. */
export type FixtureTranslation = { from: string; to: string; text: string };

export const FIXTURE_TRANSLATIONS: Record<string, FixtureTranslation> = {
  "reaction-own-sent": { from: "English", to: "Spanish", text: "¡Sí, nos vemos allí!" },
};
