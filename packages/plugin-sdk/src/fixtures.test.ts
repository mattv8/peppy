import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { validateActionResult, validateManifest, validateUiTree } from "./validate.js";

// The shared boundary fixtures in packages/contracts/fixtures. crates/plugin-api/tests/fixtures_contract.rs
// runs the same manifest/tree cases against the Rust validators, and crates/plugin-runtime/tests/action_result_contract.rs
// runs the action cases, so both sides must agree on every one.
interface InvalidCase {
  name: string;
  target: "manifest" | "tree" | "action";
  value: unknown;
}

function fixture<T>(name: string): T {
  return JSON.parse(readFileSync(new URL(`../../contracts/fixtures/${name}`, import.meta.url), "utf8")) as T;
}

const invalid = fixture<{ cases: InvalidCase[] }>("plugin-invalid.json").cases;

describe("shared boundary fixtures", () => {
  it("accepts the valid manifest and tree fixtures", () => {
    expect(validateManifest(fixture("plugin-manifest-valid.json"))).toEqual([]);
    expect(validateUiTree(fixture("plugin-tree-valid.json"))).toEqual([]);
  });

  it.each(invalid.map((item) => [item.name, item] as const))("rejects %s", (_name, item) => {
    const issues =
      item.target === "manifest"
        ? validateManifest(item.value)
        : item.target === "tree"
          ? validateUiTree(item.value)
          : validateActionResult(item.value);
    expect(issues).not.toEqual([]);
  });
});
