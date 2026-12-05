// The exact text of types/peppy.d.ts: a header, the generated contract types, then the hand-written
// peppy global. Shared by sync-types.mjs and the drift test, so both agree on the expected form.
export const TYPES_HEADER =
  "// Copied from packages/generated/src/plugins.ts by scripts/sync-types.mjs. Do not edit by hand.\n" +
  "// The peppy global section below is hand-written (scripts/peppy-global.txt).\n";

/** Returns the full declaration file for the given generated source and global section. */
export function composeTypes(generated, globalPart) {
  return TYPES_HEADER + generated + "\n" + globalPart;
}
