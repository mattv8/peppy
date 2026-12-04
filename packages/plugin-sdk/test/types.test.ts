import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { composeTypes } from "../scripts/compose-types.mjs";

const read = (path: string): string => readFileSync(fileURLToPath(new URL(path, import.meta.url)), "utf8");

// types/peppy.d.ts must be exactly the generated contract plus the hand-written global. If this fails,
// run `pnpm --filter @peppy/plugin-sdk sync-types` after changing packages/generated/src/plugins.ts or
// scripts/peppy-global.txt, and review the diff.
describe("types/peppy.d.ts drift", () => {
  it("is exactly the generated contract types followed by the hand-written peppy global", () => {
    const expected = composeTypes(read("../../generated/src/plugins.ts"), read("../scripts/peppy-global.txt"));
    expect(read("../types/peppy.d.ts")).toBe(expected);
  });

  it("declares the peppy global and PeppyHostError", () => {
    const types = read("../types/peppy.d.ts");
    expect(types).toContain("const peppy: PeppyGlobal;");
    expect(types).toContain("class PeppyHostError extends Error");
  });
});
