// Copies the generated contract types into types/peppy.d.ts and appends the
// hand-written peppy global. Run after changing packages/generated/src/plugins.ts.
import { readFileSync, writeFileSync } from "node:fs";
import { composeTypes } from "./compose-types.mjs";

const generated = readFileSync(new URL("../../generated/src/plugins.ts", import.meta.url), "utf8");
const globalPart = readFileSync(new URL("./peppy-global.txt", import.meta.url), "utf8");

writeFileSync(new URL("../types/peppy.d.ts", import.meta.url), composeTypes(generated, globalPart));
console.log("wrote types/peppy.d.ts");
