import "@testing-library/jest-dom/vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PluginFrame } from "./PluginFrame";

afterEach(cleanup);

const handlers = () => ({ onReload: vi.fn(), onOpenSettings: vi.fn(), onRemove: vi.fn() });

describe("PluginFrame settings variant", () => {
  it("draws a heading row with the settings title id, icon and menu, and leaves the hooks to the card", () => {
    const { container } = render(
      <PluginFrame pluginId="com.example.notes" pluginName="Notes" surface="settings" surfaceId="settings" title="Notes settings" status="ready" variant="settings" {...handlers()}>
        <p>Settings body</p>
      </PluginFrame>,
    );
    const title = document.getElementById("settings-plugin-com_example_notes-title");
    expect(title?.tagName).toBe("H2");
    expect(title).toHaveTextContent("Notes settings");
    const row = title!.closest(".settings-heading-row");
    expect(row).not.toBeNull();
    expect(row!.querySelector("[data-plugin-frame-menu-button]")).toHaveAccessibleName("Notes options");
    expect(row!.querySelector("svg, img")).toHaveAttribute("width", "16");
    expect(container.querySelector("[data-plugin-frame]")).toBeNull();
    expect(container.querySelector("[data-plugin-state]")).toBeNull();
    expect(screen.getByText("Settings body")).toBeInTheDocument();
  });
});
