import "@testing-library/jest-dom/vitest";
import { cleanup, render, waitFor, act, fireEvent } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PluginsSettings } from "../settings/PluginsSettings";
import { usePlugins } from "./usePlugins";

type UsePluginsResult = ReturnType<typeof usePlugins>;

/*
 * Fixture-host e2e (spec §7, W4-P-HARD): the real settings card and plugin store over the
 * fixture bridge. Flow: add from folder → consent → the installed plugin's view renders → a
 * composer action runs → remove with confirmation. Everything is in-memory; no native host.
 */

/*
 * The fixture bridge has no render tree for the package it installs in this test, so the bridge
 * answers for that one plugin: a view tree with a sort button, and a notice for its click. Every
 * other plugin still goes to the fixture bridge unchanged.
 */
vi.mock("../bridge/bridge", async () => {
  const { fixtureBridge } = await import("../bridge/fixtureBridge");
  const installedTables = "org.sample.tables";
  return {
    bridge: {
      ...fixtureBridge,
      plugin_render: async (request: { pluginId: string }) =>
        request.pluginId === installedTables
          ? { status: "ok", tree: { version: 1, root: { type: "stack", children: [{ type: "text", text: "Tables from the new plugin" }, { type: "button", id: "sort", label: "Sort" }] } } }
          : fixtureBridge.plugin_render!(request as never),
      plugin_action: async (request: { pluginId: string }) =>
        request.pluginId === installedTables
          ? { status: "ok", result: { kind: "notice", tone: "info", text: "Sorted" } }
          : fixtureBridge.plugin_action!(request as never),
    },
  };
});

const TABLES_ID = "org.sample.tables";
const TABLES_DOM = "org_sample_tables";

let api: UsePluginsResult | undefined;

function Harness() {
  const plugins = usePlugins({ sessionKey: "fixture-session" });
  api = plugins;
  return <PluginsSettings plugins={plugins} locked={false} />;
}

const $ = <T extends Element = HTMLElement>(selector: string): T => {
  const found = document.querySelector<T>(selector);
  if (!found) throw new Error(`missing ${selector}`);
  return found;
};

afterEach(() => {
  cleanup();
  api = undefined;
});

describe("plugins in fixture mode (install → consent → view → action → remove)", () => {
  it("runs the whole lifecycle through the settings card", async () => {
    render(<Harness />);
    await waitFor(() => expect(document.querySelector("[data-plugin-row='com.example.notes']")).not.toBeNull());

    // Install: the source menu offers a folder; the fixture returns a new sample package.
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

    // Render the view of the plugin just installed, then act on its sort button.
    expect(api).toBeDefined();
    const view = await api!.render({ pluginId: TABLES_ID, surface: { kind: "view", id: "tables" } });
    expect(view).toMatchObject({ status: "ok", tree: { version: 1 } });
    expect(JSON.stringify(view)).toContain("Tables from the new plugin");
    const action = await api!.action({
      pluginId: TABLES_ID,
      surface: { kind: "view", id: "tables" },
      event: { type: "click", id: "sort" },
    });
    expect(action).toEqual({ status: "ok", result: { kind: "notice", tone: "info", text: "Sorted" } });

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
