import "@testing-library/jest-dom/vitest";
import { cleanup, render, waitFor, act, fireEvent } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PluginsSettings } from "../settings/PluginsSettings";
import { usePlugins } from "./usePlugins";

/*
 * Fixture-host e2e: install, consent, and removal through the settings card and fixture bridge.
 * Everything is in-memory; no native host.
 */
vi.mock("../bridge/bridge", async () => {
  const { fixtureBridge } = await import("../bridge/fixtureBridge");
  return { bridge: fixtureBridge };
});

const TABLES_ID = "org.sample.tables";
const TABLES_DOM = "org_sample_tables";

function Harness() {
  const plugins = usePlugins({ sessionKey: "fixture-session" });
  return <PluginsSettings plugins={plugins} locked={false} />;
}

const $ = <T extends Element = HTMLElement>(selector: string): T => {
  const found = document.querySelector<T>(selector);
  if (!found) throw new Error(`missing ${selector}`);
  return found;
};

afterEach(() => {
  cleanup();
});

describe("plugins in fixture mode", () => {
  it("installs with consent and removes a plugin through the settings card", async () => {
    render(<Harness />);
    await waitFor(() => expect(document.querySelector("[data-plugin-row='com.example.notes']")).not.toBeNull());

    // Install: the developer-folder source only appears after the session toggle is on; the fixture returns a new sample package.
    const devFolders = await waitFor(() => $<HTMLInputElement>("#plugin-dev-folders-switch"));
    expect(devFolders.checked).toBe(false);
    fireEvent.click(devFolders);
    await waitFor(() => expect($<HTMLInputElement>("#plugin-dev-folders-switch").checked).toBe(true));
    fireEvent.click($("#plugins-add"));
    fireEvent.click($("#plugins-add-folder"));

    // Consent: the reviewer must tick the box before the install button enables.
    await waitFor(() => expect($("#plugin-install-consent")).toBeInTheDocument());
    expect($("#plugin-install-identity").textContent).toContain("Table tools");
    const confirm = $<HTMLButtonElement>("#plugin-install-confirm");
    expect(confirm.disabled).toBe(true);
    fireEvent.click($("#plugin-install-check"));
    expect(confirm.disabled).toBe(false);
    await act(async () => {
      fireEvent.click(confirm);
    });
    await waitFor(() => expect(document.querySelector(`[data-plugin-row='${TABLES_ID}']`)).not.toBeNull());
    await waitFor(() => expect(document.querySelector("#plugin-install-consent")).toBeNull());

    // Remove: details → remove → confirm; the row goes away.
    fireEvent.click($(`#plugin-details-open-${TABLES_DOM}`));
    fireEvent.click($("#plugin-details-remove-open"));
    expect($("#plugin-remove-confirm-text").textContent).toContain("Table tools");
    await act(async () => {
      fireEvent.click($("#plugin-remove-confirm-button"));
    });
    await waitFor(() => expect(document.querySelector(`[data-plugin-row='${TABLES_ID}']`)).toBeNull());
  });
});
