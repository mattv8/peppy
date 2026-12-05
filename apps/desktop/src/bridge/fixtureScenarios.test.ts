import { describe, expect, it } from "vitest";
import { parseFixtureScenario } from "./fixtureScenarios";

describe("parseFixtureScenario", () => {
  it("reads a connector and a sign-in scenario from the query string", () => {
    expect(parseFixtureScenario("?connector=waiting&signin=code")).toEqual({ connector: "waiting", signin: "code" });
  });

  it("reads each documented connector value", () => {
    for (const connector of ["waiting", "not-owner", "not-configured", "load-error", "readonly", "logout-error", "consent-error"]) {
      expect(parseFixtureScenario(`?connector=${connector}`)).toEqual({ connector });
    }
  });

  it("reads each documented sign-in value", () => {
    for (const signin of ["choose", "code", "input", "failed"]) {
      expect(parseFixtureScenario(`?signin=${signin}`)).toEqual({ signin });
    }
  });

  it("ignores unknown values and keeps the known ones", () => {
    expect(parseFixtureScenario("?connector=bogus&signin=code")).toEqual({ signin: "code" });
    expect(parseFixtureScenario("?connector=Waiting")).toEqual({});
  });

  it("reads each documented plugin scenario from the query string", () => {
    expect(parseFixtureScenario("?plugins=stopped")).toEqual({ plugins: "stopped" });
    expect(parseFixtureScenario("?plugins=errors")).toEqual({ plugins: "errors" });
    expect(parseFixtureScenario("?connector=readonly&plugins=errors")).toEqual({ connector: "readonly", plugins: "errors" });
  });

  it("ignores an unknown plugin scenario", () => {
    expect(parseFixtureScenario("?plugins=crashed")).toEqual({});
    expect(parseFixtureScenario("?plugins=Stopped")).toEqual({});
  });

  it("is empty without a parameter, so the default fixture stays as it is", () => {
    expect(parseFixtureScenario("")).toEqual({});
    expect(parseFixtureScenario("?unrelated=1")).toEqual({});
  });
});
