import { afterEach, describe, expect, it, vi } from "vitest";

type FixtureModule = typeof import("./fixtureBridge");

/** Loads a fresh fixture whose startup read sees `search`, as the dev server does with the page URL. */
async function fixtureAt(search: string): Promise<FixtureModule["fixtureBridge"]> {
  window.history.replaceState(null, "", `/${search}`);
  vi.resetModules();
  return (await import("./fixtureBridge")).fixtureBridge;
}

afterEach(() => {
  window.history.replaceState(null, "", "/");
});

describe("fixture scenarios", () => {
  it("shows a waiting connector with two devices still to update", async () => {
    const bridge = await fixtureAt("?connector=waiting");
    const status = await bridge.connectors_status!();

    expect(status.status).toBe("waiting_for_devices");
    expect(status.enabled).toBe(true);
    expect(status.waitingDevices.map(device => device.name)).toEqual(["Pixel 8", "Peppy MCP"]);
  });

  it("starts a pairing-code sign-in with a code step", async () => {
    const bridge = await fixtureAt("?signin=code");
    const { loginId } = await bridge.connector_login_start!({ network: "whatsapp", flow: "qr" });
    const { steps } = await bridge.connector_login_steps!({ loginId, after: 0 });

    expect(steps[0]?.step).toMatchObject({ type: "display_code", code: expect.stringMatching(/^[A-Z0-9]{8}$/) });
  });

  it("keeps the default fixture unchanged without a parameter", async () => {
    const bridge = await fixtureAt("");
    const status = await bridge.connectors_status!();
    const { loginId } = await bridge.connector_login_start!({ network: "whatsapp", flow: "qr" });
    const { steps } = await bridge.connector_login_steps!({ loginId, after: 0 });

    expect(status.status).toBe("ready");
    expect(status.networks[0]?.loginFlows).toEqual([]);
    expect(steps[0]?.step.type).toBe("display_qr");
  });

  it("offers several sign-in flows with choose, and starts the flow picked", async () => {
    const bridge = await fixtureAt("?signin=choose");
    const status = await bridge.connectors_status!();
    expect(status.networks[0]?.loginFlows?.map(flow => flow.kind)).toEqual(["qr", "code", "input"]);

    const { loginId } = await bridge.connector_login_start!({ network: "whatsapp", flow: "code" });
    const { steps } = await bridge.connector_login_steps!({ loginId, after: 0 });
    expect(steps[0]?.step.type).toBe("display_code");
  });

  it("releases a failure step for signin=failed", async () => {
    const bridge = await fixtureAt("?signin=failed");
    const { loginId } = await bridge.connector_login_start!({ network: "whatsapp", flow: "qr" });
    const { steps } = await bridge.connector_login_steps!({ loginId, after: 0 });

    expect(steps[0]?.step).toEqual({ type: "failed", code: "expired" });
  });

  it("lists WhatsApp rows among the carrier rows, with Ana second", async () => {
    const bridge = await fixtureAt("");
    const ids = (await bridge.load_state()).conversations.map(conversation => conversation.id);

    expect(ids[0]).toBe("conv-aurora");
    expect(ids[1]).toBe("conv-wa-ana");
    expect(ids.indexOf("conv-wa-weekend")).toBeGreaterThan(ids.indexOf("conv-river"));
    expect(ids.indexOf("conv-wa-bakery")).toBeGreaterThan(ids.indexOf("conv-wa-weekend"));
    expect(ids.indexOf("conv-wa-bakery")).toBeLessThan(ids.length - 1);
  });
});
