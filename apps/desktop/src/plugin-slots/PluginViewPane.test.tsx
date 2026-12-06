import "@testing-library/jest-dom/vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { frameIds } from "@peppy/desktop-ui/plugin-ui";
import type { PluginSummary } from "@peppy/generated/plugins";
import { PluginViewPane } from "./PluginViewPane";

afterEach(cleanup);

const plugin: PluginSummary = {
  id: "com.example.notes",
  name: "Notes",
  version: "1.0.0",
  state: "enabled",
  permissions: [],
  origins: [],
  contributes: { views: [{ id: "inbox", title: "Inbox" }] },
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "f".repeat(64),
  source: { kind: "file" },
};

describe("PluginViewPane", () => {
  it("labels the view section with the frame title", async () => {
    const calls = { render: vi.fn(async () => ({ status: "ok" as const, tree: { version: 1 as const, root: { type: "text" as const, text: "Inbox body" } } })), action: vi.fn(), reload: vi.fn(async () => plugin) };
    render(<PluginViewPane plugin={plugin} viewId="inbox" title="Inbox" calls={calls} onOpenSettings={vi.fn()} onRemove={vi.fn()} onOpenConversation={vi.fn()} />);
    const section = document.getElementById("plugin-view")!;
    await waitFor(() => expect(screen.getByText("Inbox body")).toBeInTheDocument());
    expect(section).toHaveAttribute("aria-labelledby", frameIds(plugin.id, "view", "inbox").titleId);
    expect(document.getElementById(frameIds(plugin.id, "view", "inbox").titleId)).toHaveTextContent("Inbox");
  });
});
