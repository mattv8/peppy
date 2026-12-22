import "@testing-library/jest-dom/vitest";
import { readFileSync } from "node:fs";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PluginPhoneRules } from "@peppy/desktop-ui/bridge-contracts";
import type { InstallPreview, PluginSummary } from "@peppy/generated/plugins";
import type { PluginSettingsRequest, PluginsApi } from "./PluginsSettings";
import { PluginSettingsSection, PluginsSettings } from "./PluginsSettings";

const bridgeMock = vi.hoisted(() => ({
  bridge: { open_external_url: vi.fn(async (_url: string) => undefined), plugin_phone_rules: vi.fn(async (): Promise<PluginPhoneRules[]> => []) } as { open_external_url: ReturnType<typeof vi.fn<(url: string) => Promise<undefined>>>; plugin_phone_rules: ReturnType<typeof vi.fn<() => Promise<PluginPhoneRules[]>>>; plugins_developer_folders_status?: () => Promise<boolean>; plugins_set_developer_folders?: (enabled: boolean) => Promise<boolean> },
}));
vi.mock("../bridge/bridge", () => ({ bridge: bridgeMock.bridge }));

const summary = (id: string, overrides: Partial<PluginSummary> = {}): PluginSummary => ({
  id,
  name: "Conversation notes",
  version: "1.2.0",
  author: "Example Labs",
  description: "Keep private notes and reply templates for each conversation.",
  state: "enabled",
  permissions: ["messages:read:open", "storage"],
  origins: [],
  contributes: { views: [{ id: "inbox", title: "All notes" }] },
  installedAt: "2026-12-04T00:00:00.000Z",
  updatedAt: "2026-12-04T00:00:00.000Z",
  treeHash: "a".repeat(64),
  source: { kind: "file" },
  ...overrides,
});

const notes = summary("com.example.notes");
const digest = summary("org.sample.digest", { name: "Weekly digest", version: "2.0.1", state: "stopped", stopReason: "timeout", description: undefined });
const contacts = summary("org.sample.contacts", { name: "Contact import", version: "0.3.0", state: "needs_approval", description: undefined });
const quick = summary("org.sample.quickreplies", { name: "Quick replies", version: "0.9.0", state: "disabled", description: "Short answers." });

const REPO_URL = "https://github.com/mattv8/peppy-plugins#whatsapp";
const linkSource = (checkUpdates = true, lastCheckedAt?: string): PluginSummary["source"] => ({
  kind: "link",
  url: REPO_URL,
  checkUpdates,
  ...(lastCheckedAt ? { lastCheckedAt } : {}),
});
/** A link plugin with an available update, as a row or details shows it. */
const linked = summary("com.example.notes", { source: linkSource(), updateAvailable: { version: "1.3.0", tag: "whatsapp-v1.3.0" } });

const preview = (overrides: Partial<InstallPreview> = {}): InstallPreview => ({
  previewId: "preview-1",
  kind: "new",
  manifest: {
    id: "org.sample.tables",
    name: "Table tools",
    version: "1.0.0",
    apiVersion: 1,
    author: "Sample Org",
    description: "Sort and total tables in messages.",
    main: "main.js",
    permissions: ["messages:read:open"],
    origins: [],
    contributes: { views: [{ id: "tables", title: "Tables" }] },
  },
  fileCount: 3,
  byteSize: 1000,
  treeHash: "b".repeat(64),
  added: { permissions: [], origins: [], contributions: [] },
  removed: { permissions: [], origins: [], contributions: [] },
  requiresApproval: true,
  warnings: ["unsigned"],
  ...overrides,
});

function fakePlugins(overrides: Partial<PluginsApi> = {}): PluginsApi {
  return {
    supported: true,
    loading: false,
    loadFailed: false,
    plugins: [notes, digest, quick],
    render: vi.fn(),
    action: vi.fn(),
    refresh: vi.fn(async () => []),
    install: vi.fn(async () => summary("org.sample.tables", { name: "Table tools", version: "1.0.0" })),
    pick: vi.fn(async () => null),
    setEnabled: vi.fn(async (id: string, enabled: boolean) => summary(id, { state: enabled ? "enabled" : "disabled" })),
    reload: vi.fn(async (id: string) => summary(id)),
    remove: vi.fn(async () => undefined),
    resolveLink: vi.fn(async () => null),
    fetchUpdate: vi.fn(async () => null),
    checkUpdates: vi.fn(async (id: string) => summary(id)),
    setUpdateChecks: vi.fn(async (id: string, enabled: boolean) => summary(id, { source: linkSource(enabled) })),
    ...overrides,
  } as PluginsApi;
}

const deferred = <T,>() => {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => {
    resolve = done;
  });
  return { promise, resolve };
};

const renderCard = (plugins: PluginsApi, props: { locked?: boolean; pluginRequest?: PluginSettingsRequest } = {}) => render(<PluginsSettings plugins={plugins} locked={props.locked ?? false} pluginRequest={props.pluginRequest} />);
/** Opens the Add plugin source menu and picks one source, as the person does. */
/** The host confirms developer folders are on: the folder sources and the switch are offered. */
const developerFoldersOn = () => {
  bridgeMock.bridge.plugins_developer_folders_status = vi.fn(async () => true);
  bridgeMock.bridge.plugins_set_developer_folders = vi.fn(async enabled => enabled);
};
const chooseFrom = (source: "folder" | "zip") => {
  fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
  fireEvent.click(document.getElementById(`plugins-add-${source}`) as HTMLElement);
};
const status = () => document.getElementById("plugins-status")?.textContent ?? "";
const dialogTitle = () => document.querySelector("dialog[open] h2")?.textContent ?? "";

it("hides developer folders without host support", () => {
  renderCard(fakePlugins());
  fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
  expect(screen.queryByRole("menuitem", { name: "Developer folder…" })).toBeNull();
  expect(screen.queryByRole("switch", { name: "Run unsigned plugin folders" })).toBeNull();
});

it("uses the host's confirmed developer folder state", async () => {
  bridgeMock.bridge.plugins_developer_folders_status = vi.fn(async () => false);
  bridgeMock.bridge.plugins_set_developer_folders = vi.fn(async enabled => enabled);
  const plugins = fakePlugins();
  renderCard(plugins);
  const toggle = await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle).toBeChecked());
  fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
  fireEvent.click(screen.getByRole("menuitem", { name: "Developer folder…" }));
  await waitFor(() => expect(plugins.pick).toHaveBeenCalledWith("folder"));
});

it("keeps developer folders off when the native confirmation is cancelled", async () => {
  bridgeMock.bridge.plugins_developer_folders_status = vi.fn(async () => false);
  bridgeMock.bridge.plugins_set_developer_folders = vi.fn(async () => false);
  renderCard(fakePlugins());
  const toggle = await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
  fireEvent.click(toggle);
  await waitFor(() => expect(bridgeMock.bridge.plugins_set_developer_folders).toHaveBeenCalledWith(true));
  await waitFor(() => expect(toggle).not.toBeDisabled());
  expect(toggle).not.toBeChecked();
});

it("refreshes developer state after a failed request", async () => {
  bridgeMock.bridge.plugins_developer_folders_status = vi.fn(async () => false);
  bridgeMock.bridge.plugins_set_developer_folders = vi.fn(async () => { throw new Error("failed"); });
  renderCard(fakePlugins());
  const toggle = await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
  fireEvent.click(toggle);
  await screen.findByRole("alert");
  await waitFor(() => expect(toggle).not.toBeDisabled());
  expect(toggle).not.toBeChecked();
  expect(bridgeMock.bridge.plugins_developer_folders_status).toHaveBeenCalledTimes(2);
});

it("hides developer folders when host status fails", async () => {
  bridgeMock.bridge.plugins_developer_folders_status = vi.fn(async () => { throw new Error("unsupported"); });
  bridgeMock.bridge.plugins_set_developer_folders = vi.fn(async enabled => enabled);
  renderCard(fakePlugins());
  await waitFor(() => expect(bridgeMock.bridge.plugins_developer_folders_status).toHaveBeenCalled());
  expect(screen.queryByRole("switch", { name: "Run unsigned plugin folders" })).toBeNull();
});

it("distinguishes approval from disabled plugin rows", () => {
  renderCard(fakePlugins({ plugins: [contacts, quick] }));
  expect(document.getElementById("plugin-row-org_sample_contacts")).toHaveAttribute("data-plugin-state", "approval");
  expect(document.getElementById("plugin-row-org_sample_quickreplies")).toHaveAttribute("data-plugin-state", "disabled");
});

it("keeps inactive row badges and warning text outside dimmed elements", () => {
  const style = document.createElement("style");
  const pluginStyles = readFileSync("src/settings/plugins.css", "utf8");
  style.textContent = (pluginStyles.match(/[^{}]+\{[^{}]*opacity\s*:[^{}]*\}/g) ?? []).join("\n");
  document.head.append(style);
  try {
    renderCard(fakePlugins({ plugins: [contacts, quick] }));
    const dimmed = (element: Element) => Array.from(style.sheet?.cssRules ?? []).some(rule =>
      rule instanceof CSSStyleRule && Number(rule.style.opacity) < 1 && element.matches(rule.selectorText),
    );
    for (const element of document.querySelectorAll("[data-plugin-badge], [data-plugin-status], [data-plugin-description]")) {
      for (let ancestor: Element | null = element; ancestor; ancestor = ancestor.parentElement) {
        expect(dimmed(ancestor)).toBe(false);
      }
    }
    expect(dimmed(document.querySelector('[data-plugin-state="approval"] [data-plugin-name]')!)).toBe(true);
  } finally {
    style.remove();
  }
});

afterEach(() => {
  cleanup();
  delete bridgeMock.bridge.plugins_developer_folders_status;
  delete bridgeMock.bridge.plugins_set_developer_folders;
  bridgeMock.bridge.plugin_phone_rules.mockResolvedValue([]);
});

describe("PluginsSettings", () => {
  it("renders nothing when the host has no plugin methods", () => {
    const { container } = renderCard(fakePlugins({ supported: false }));
    expect(container).toBeEmptyDOMElement();
  });

  it("lists rows with version, stopped reason and off badge, and only the stopped row has Reload", () => {
    renderCard(fakePlugins());
    expect(document.getElementById("plugin-row-com_example_notes")).toHaveAttribute("data-plugin-state", "enabled");
    expect(document.querySelector("#plugin-row-com_example_notes [data-plugin-version]")).toHaveTextContent("1.2.0");
    expect(document.getElementById("plugin-status-org_sample_digest")).toHaveTextContent("Stopped. It took too long to respond.");
    expect(document.getElementById("plugin-reload-org_sample_digest")).toBeInTheDocument();
    expect(document.getElementById("plugin-reload-com_example_notes")).toBeNull();
    expect(document.querySelector("#plugin-row-org_sample_quickreplies [data-plugin-badge='off']")).toBeInTheDocument();
    expect(document.getElementById("plugin-details-open-com_example_notes")).toHaveAccessibleName("Conversation notes details");
  });

  it("marks a plugin whose rules this computer wrote on a phone, and not the others", async () => {
    bridgeMock.bridge.plugin_phone_rules.mockResolvedValueOnce([{ pluginId: "com.example.notes", phones: [{ gatewayId: "gw-pixel", label: "Pixel 8", status: "running" }] }]);
    renderCard(fakePlugins());
    await waitFor(() => expect(document.querySelector("#plugin-row-com_example_notes [data-plugin-badge='phone']")).toHaveTextContent("Rules on a phone"));
    expect(document.querySelector("#plugin-row-org_sample_digest [data-plugin-badge='phone']")).toBeNull();
  });

  it("re-reads the phone rules when details opens, so a rule set written since the list loaded shows there", async () => {
    renderCard(fakePlugins());
    await waitFor(() => expect(bridgeMock.bridge.plugin_phone_rules).toHaveBeenCalled());
    const reads = bridgeMock.bridge.plugin_phone_rules.mock.calls.length;
    bridgeMock.bridge.plugin_phone_rules.mockResolvedValue([{ pluginId: "com.example.notes", phones: [{ gatewayId: "gw-pixel", label: "Pixel 8", status: "running" }] }]);
    openDetails("com_example_notes");
    await waitFor(() => expect(document.querySelector("#plugin-details-facts [data-phone-id='gw-pixel']")).toBeInTheDocument());
    expect(bridgeMock.bridge.plugin_phone_rules.mock.calls.length).toBe(reads + 1);
  });

  it("keeps the newer phone rules when an older read for another plugin lands last", async () => {
    const older = deferred<PluginPhoneRules[]>();
    const newer = deferred<PluginPhoneRules[]>();
    renderCard(fakePlugins());
    await waitFor(() => expect(bridgeMock.bridge.plugin_phone_rules).toHaveBeenCalled());
    bridgeMock.bridge.plugin_phone_rules.mockImplementationOnce(() => older.promise);
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-close") as HTMLElement);
    bridgeMock.bridge.plugin_phone_rules.mockImplementationOnce(() => newer.promise);
    openDetails("org_sample_digest");
    await act(async () => newer.resolve([{ pluginId: "org.sample.digest", phones: [{ gatewayId: "gw-digest", label: "Pixel 8", status: "running" }] }]));
    await waitFor(() => expect(document.querySelector("#plugin-details-facts [data-phone-id='gw-digest']")).toBeInTheDocument());
    await act(async () => older.resolve([{ pluginId: "com.example.notes", phones: [{ gatewayId: "gw-notes", label: "Galaxy Tab", status: "running" }] }]));
    expect(document.querySelector("#plugin-details-facts [data-phone-id='gw-digest']")).toBeInTheDocument();
    expect(document.querySelector("#plugin-details-facts [data-phone-id='gw-notes']")).toBeNull();
  });

  it("gives each phone its own line in the details, so an invalid phone does not hide a running one", async () => {
    bridgeMock.bridge.plugin_phone_rules.mockResolvedValue([{ pluginId: "com.example.notes", phones: [
      { gatewayId: "gw-pixel", label: "Pixel 8", status: "invalid" },
      { gatewayId: "gw-tab", label: "Galaxy Tab", status: "running" },
    ] }]);
    renderCard(fakePlugins());
    openDetails("com_example_notes");
    await waitFor(() => expect(document.querySelector("#plugin-details-facts [data-phone-id='gw-tab']")).toBeInTheDocument());
    const invalid = document.querySelector("#plugin-details-facts [data-phone-id='gw-pixel']");
    expect(invalid).toHaveAttribute("data-phone-status", "invalid");
    expect(invalid?.textContent).toBe("Pixel 8 couldn't use these rules. Update this plugin.");
    const running = document.querySelector("#plugin-details-facts [data-phone-id='gw-tab']");
    expect(running).toHaveAttribute("data-phone-status", "running");
    expect(running?.textContent).toBe("Running on Galaxy Tab");
  });

  it("words off, pending and running phones, and names an unnamed phone generically", async () => {
    bridgeMock.bridge.plugin_phone_rules.mockResolvedValue([{ pluginId: "com.example.notes", phones: [
      { gatewayId: "gw-off", label: "Pixel 8", status: "off" },
      { gatewayId: "gw-wait", label: null, status: "pending" },
      { gatewayId: "gw-bad", label: null, status: "invalid" },
      { gatewayId: "gw-on", label: null, status: "running" },
    ] }]);
    renderCard(fakePlugins());
    openDetails("com_example_notes");
    await waitFor(() => expect(document.querySelector("#plugin-details-facts [data-phone-id='gw-on']")).toBeInTheDocument());
    const lines = Array.from(document.querySelectorAll("#plugin-details-facts [data-phone-id]"));
    expect(lines.map(line => line.textContent)).toEqual([
      "Your phone couldn't use these rules. Update this plugin.",
      "Not running on Pixel 8. Check Plugin rules on that phone.",
      "Sent to your phone, not confirmed yet",
      "Running on a phone",
    ]);
  });

  it("orders phone lines invalid, off, pending, running, keeping the received order within each status", async () => {
    bridgeMock.bridge.plugin_phone_rules.mockResolvedValue([{ pluginId: "com.example.notes", phones: [
      { gatewayId: "gw-run-1", label: "Pixel 8", status: "running" },
      { gatewayId: "gw-bad", label: "Galaxy Tab", status: "invalid" },
      { gatewayId: "gw-wait", label: "Pixel 6", status: "pending" },
      { gatewayId: "gw-off", label: "Pixel 4", status: "off" },
      { gatewayId: "gw-run-2", label: "Pixel 9", status: "running" },
    ] }]);
    renderCard(fakePlugins());
    openDetails("com_example_notes");
    await waitFor(() => expect(document.querySelector("#plugin-details-facts [data-phone-id='gw-run-2']")).toBeInTheDocument());
    const lines = Array.from(document.querySelectorAll("#plugin-details-facts [data-phone-id]"));
    expect(lines.map(line => line.getAttribute("data-phone-id"))).toEqual(["gw-bad", "gw-off", "gw-wait", "gw-run-1", "gw-run-2"]);
  });

  it("turns a plugin off through its switch and reports the result", async () => {
    const plugins = fakePlugins();
    renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-enabled-com_example_notes") as HTMLElement);
    await waitFor(() => expect(status()).toBe("Conversation notes turned off."));
    expect(plugins.setEnabled).toHaveBeenCalledWith("com.example.notes", false);
  });

  it("shows the row error when a switch change fails", async () => {
    renderCard(fakePlugins({ setEnabled: vi.fn(async () => Promise.reject(new Error("boom"))) }));
    fireEvent.click(document.getElementById("plugin-enabled-com_example_notes") as HTMLElement);
    expect(await screen.findByText("Couldn't turn Conversation notes off. Try again.")).toHaveAttribute("role", "alert");
  });

  it("adds a new plugin only after the person checks the box and confirms", async () => {
    const plugins = fakePlugins({ pick: vi.fn(async () => preview()) });
    renderCard(plugins);
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    const confirm = document.getElementById("plugin-install-confirm") as HTMLButtonElement;
    expect(confirm).toBeDisabled();
    expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-install-mode", "add");
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    expect(confirm).toBeEnabled();
    fireEvent.click(confirm);
    await waitFor(() => expect(status()).toBe("Table tools added."));
    expect(plugins.install).toHaveBeenCalledWith("preview-1");
    expect(document.querySelector("dialog[open]")).toBeNull();
  });

  it("reports an already added, unchanged package without opening consent", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => preview({ kind: "same", requiresApproval: false })) }));
    chooseFrom("zip");
    await waitFor(() => expect(status()).toBe("Table tools 1.0.0 is already added and unchanged."));
    expect(document.querySelector("dialog[open]")).toBeNull();
  });

  it("requires consent for a same-tree package needing approval", async () => {
    const plugins = fakePlugins({ pick: vi.fn(async () => preview({ kind: "same", requiresApproval: true })) });
    renderCard(plugins);
    chooseFrom("zip");
    await screen.findByRole("dialog");
    fireEvent.click(document.getElementById("plugin-install-cancel") as HTMLElement);
    expect(plugins.install).not.toHaveBeenCalled();
    chooseFrom("zip");
    await screen.findByRole("dialog");
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(plugins.install).toHaveBeenCalledWith("preview-1"));
  });

  it("requires consent for a same-tree link update needing approval", async () => {
    const plugins = fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => preview({ kind: "same", requiresApproval: true })) });
    renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await screen.findByRole("dialog");
    fireEvent.click(document.getElementById("plugin-install-cancel") as HTMLElement);
    expect(plugins.install).not.toHaveBeenCalled();
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await screen.findByRole("dialog");
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(plugins.install).toHaveBeenCalledWith("preview-1"));
  });

  it("installs an update that adds no access directly", async () => {
    const plugins = fakePlugins({
      pick: vi.fn(async () => preview({ kind: "update", requiresApproval: false, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } })),
      install: vi.fn(async () => summary("com.example.notes", { version: "1.3.0" })),
    });
    renderCard(plugins);
    chooseFrom("zip");
    await waitFor(() => expect(status()).toBe("Conversation notes updated to 1.3.0."));
    expect(document.querySelector("dialog[open]")).toBeNull();
  });

  it("shows update consent with the new access marked and says so when cancelled", async () => {
    const update = preview({
      kind: "update",
      requiresApproval: true,
      manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0", permissions: [], origins: ["https://api.notes.example"] },
      current: { version: "1.2.0", permissions: [], origins: [], contributes: {} },
      added: { permissions: [], origins: ["https://api.notes.example"], contributions: [] },
    });
    renderCard(fakePlugins({ pick: vi.fn(async () => update) }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-egress", "connects");
    expect(document.querySelector("#plugin-install-origins [data-origin]")).toHaveTextContent("https://api.notes.example");
    expect(document.querySelector("#plugin-install-origins [data-origin]")).toHaveAttribute("data-grant-new");
    expect(document.getElementById("plugin-install-warning")).toHaveAttribute("data-tone", "warning");
    fireEvent.click(document.getElementById("plugin-install-cancel") as HTMLElement);
    await waitFor(() => expect(status()).toBe("Conversation notes wasn't updated."));
  });

  it("shows the pending install in add mode and disables its actions", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => preview()), install: vi.fn(() => new Promise<PluginSummary>(() => undefined)) }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    expect(await screen.findByText("Adding Table tools…")).toHaveAttribute("id", "plugin-install-progress");
    expect(document.getElementById("plugin-install-confirm")).toBeDisabled();
    expect(document.getElementById("plugin-install-cancel")).toBeDisabled();
  });

  it("shows the pending install in update mode and disables its actions", async () => {
    const update = preview({ kind: "update", requiresApproval: true, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    renderCard(fakePlugins({ pick: vi.fn(async () => update), install: vi.fn(() => new Promise<PluginSummary>(() => undefined)) }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    expect(await screen.findByText("Updating Conversation notes…")).toHaveAttribute("id", "plugin-install-progress");
    expect(document.getElementById("plugin-install-confirm")).toBeDisabled();
    expect(document.getElementById("plugin-install-cancel")).toBeDisabled();
  });

  it("shows an update failure in the consent body and keeps it open to retry", async () => {
    const update = preview({ kind: "update", requiresApproval: true, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    renderCard(fakePlugins({ pick: vi.fn(async () => update), install: vi.fn(async () => Promise.reject(new Error("boom"))) }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    const message = await screen.findByText("Couldn't update Conversation notes. Try again.");
    expect(message).toHaveAttribute("role", "alert");
    expect(document.getElementById("plugin-install-body")).toContainElement(message);
    expect(document.getElementById("plugin-install-confirm")).toBeEnabled();
  });

  it("states the photo limit in update consent as the enforced 1 MB", async () => {
    const update = preview({
      kind: "update",
      requiresApproval: true,
      manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0", permissions: ["media:read"] },
    });
    renderCard(fakePlugins({ pick: vi.fn(async () => update) }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(document.getElementById("plugin-install-reads")).toHaveTextContent("Images up to 1 MB in conversations it can read.");
    expect(document.getElementById("plugin-install-reads")).not.toHaveTextContent("5 MB");
  });

  it("uses the installed plugin's icon in update consent when the preview has none", async () => {
    const icon = "data:image/png;base64,iVBORw0KGgo=";
    const update = preview({ kind: "update", requiresApproval: true, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    renderCard(fakePlugins({ plugins: [{ ...notes, iconDataUrl: icon }, digest, quick], pick: vi.fn(async () => update) }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(document.querySelector("#plugin-install-identity img")).toHaveAttribute("src", icon);
  });

  it("uses the sends notice when the plugin reads messages and can connect", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => preview({ manifest: { ...preview().manifest, origins: ["https://x.example"] } })) }));
    chooseFrom("zip");
    await waitFor(() => expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-egress", "sends"));
    expect(document.getElementById("plugin-install-warning")).toHaveTextContent("This plugin can send what it reads to the internet");
  });

  it("uses the phone notice above an empty reads list for a phone-only plugin", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => preview({ manifest: { ...preview().manifest, permissions: ["phone:rules", "phone:sends"] } })) }));
    chooseFrom("zip");
    await waitFor(() => expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-egress", "phone"));
    const warning = document.getElementById("plugin-install-warning");
    expect(warning).toHaveTextContent("This plugin can act on your phone");
    expect(warning).toHaveTextContent("It can change how your phone handles some texts, listed below.");
    expect(warning).not.toHaveTextContent("on this computer");
    expect(warning).not.toHaveAttribute("data-tone", "warning");
    expect(screen.getByText("Nothing from your messages or contacts.")).toBeInTheDocument();
    expect(Array.from(document.querySelectorAll("#plugin-install-phone b")).map(label => label.textContent)).toEqual(["Organize texts you receive", "Hold or refuse texts you send"]);
  });

  it("shows only the rules row for a rules-only plugin", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => preview({ manifest: { ...preview().manifest, permissions: ["phone:rules"] } })) }));
    chooseFrom("zip");
    await waitFor(() => expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-egress", "phone"));
    const warning = document.getElementById("plugin-install-warning");
    expect(warning).toHaveTextContent("This plugin can act on your phone");
    expect(warning).toHaveTextContent("It can change how your phone handles some texts, listed below.");
    expect(warning).not.toHaveTextContent("on this computer");
    expect(warning).not.toHaveAttribute("data-tone");
    expect(screen.getByText("Nothing from your messages or contacts.")).toBeInTheDocument();
    expect(Array.from(document.querySelectorAll("#plugin-install-phone b")).map(label => label.textContent)).toEqual(["Organize texts you receive"]);
  });

  it("marks only the sends row new when an update adds phone sends to a rules-only plugin", async () => {
    const update = preview({
      kind: "update",
      requiresApproval: true,
      manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0", permissions: ["phone:rules", "phone:sends"] },
      current: { version: "1.2.0", permissions: ["phone:rules"], origins: [], contributes: {} },
      added: { permissions: ["phone:sends"], origins: [], contributions: [] },
    });
    renderCard(fakePlugins({ pick: vi.fn(async () => update) }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-egress", "phone");
    const warning = document.getElementById("plugin-install-warning");
    expect(warning).toHaveTextContent("This plugin can act on your phone");
    expect(warning).not.toHaveTextContent("on this computer");
    expect(warning).not.toHaveAttribute("data-tone");
    expect(document.getElementById("plugin-install-phone-note")).toBeInTheDocument();
    const rows = Array.from(document.querySelectorAll("#plugin-install-phone b"));
    expect(rows.map(label => label.textContent)).toEqual(["Organize texts you receive", "Hold or refuse texts you send"]);
    expect(rows.map(label => label.hasAttribute("data-grant-new"))).toEqual([false, true]);
  });

  it("uses the connects notice, not sends, when phone permissions plus an origin read nothing on this computer", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => preview({ manifest: { ...preview().manifest, permissions: ["phone:rules", "phone:sends"], origins: ["https://api.example"] } })) }));
    chooseFrom("zip");
    await waitFor(() => expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-egress", "connects"));
    expect(document.getElementById("plugin-install-warning")).toHaveTextContent("This plugin can connect to the internet");
    expect(document.getElementById("plugin-install-warning")).toHaveAttribute("data-tone", "warning");
    expect(document.getElementById("plugin-install-phone-note")).toBeInTheDocument();
    expect(screen.getByText("Nothing from your messages or contacts.")).toBeInTheDocument();
    expect(Array.from(document.querySelectorAll("#plugin-install-phone b")).map(label => label.textContent)).toEqual(["Organize texts you receive", "Hold or refuse texts you send"]);
  });

  it("closes consent without an alert when native approval is declined", async () => {
    const install = vi.fn(async () => Promise.reject(Object.assign(new Error("cancelled"), { code: "plugin-approval-declined" })));
    renderCard(fakePlugins({ pick: vi.fn(async () => preview()), install }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-install-consent")).not.toBeInTheDocument());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows host copy, not the raw bridge message, when the package is not a plugin", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => Promise.reject(Object.assign(new Error("raw validator text"), { code: "plugin-invalid-package" }))) }));
    chooseFrom("zip");
    expect(await screen.findByText(/This isn't a Peppy plugin/)).toHaveAttribute("id", "plugins-error");
    expect(screen.queryByText(/raw validator text/)).toBeNull();
  });

  it("opens the help modal with the guide link", async () => {
    renderCard(fakePlugins());
    fireEvent.click(document.getElementById("plugins-help-open") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("About plugins"));
    expect(document.getElementById("plugins-guide-link")).toHaveTextContent("Plugin guide");
    fireEvent.click(document.getElementById("plugins-help-close") as HTMLElement);
    await waitFor(() => expect(document.querySelector("dialog[open]")).toBeNull());
  });

  it("opens the details modal in the requested mode from the frame", async () => {
    const { unmount } = renderCard(fakePlugins(), { pluginRequest: { pluginId: "com.example.notes", mode: "details", nonce: 1 } });
    await waitFor(() => expect(dialogTitle()).toBe("Conversation notes"));
    expect(document.getElementById("plugin-details-body")).toHaveAttribute("data-details-mode", "view");
    unmount();
    renderCard(fakePlugins(), { pluginRequest: { pluginId: "com.example.notes", mode: "remove", nonce: 2 } });
    await waitFor(() => expect(dialogTitle()).toBe("Remove Conversation notes?"));
    expect(document.getElementById("plugin-details-body")).toHaveAttribute("data-details-mode", "remove");
  });

  it("maps a downgrade to the newer-version copy", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-downgrade" }))) }));
    chooseFrom("zip");
    expect(await screen.findByText("A newer version of this plugin is already added. Peppy can't replace it with an older one.")).toHaveAttribute("id", "plugins-error");
  });

  it("explains an unverifiable plugin and offers Add again, which opens the source picker", async () => {
    renderCard(fakePlugins({ plugins: [contacts] }));
    expect(document.getElementById("plugin-status-org_sample_contacts")).toHaveTextContent("Peppy couldn't verify this plugin's files. Add it again to review its access.");
    fireEvent.click(document.getElementById("plugin-add-again-org_sample_contacts") as HTMLElement);
    expect(screen.getByRole("menuitem", { name: "Choose ZIP…" })).toBeInTheDocument();
    expect(document.getElementById("plugin-details-open-org_sample_contacts")).toBeInTheDocument();
  });

  it("lists the phone rules then sends in consent, with the phone note after them, and no phone note without phone access", async () => {
    bridgeMock.bridge.plugins_developer_folders_status = vi.fn(async () => true);
    bridgeMock.bridge.plugins_set_developer_folders = vi.fn(async enabled => enabled);
    renderCard(fakePlugins({ pick: vi.fn(async () => preview({ manifest: { ...preview().manifest, permissions: ["phone:sends", "phone:rules"] } })) }));
    // The developer-folder source is offered only while the host confirms developer folders are on.
    await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
    chooseFrom("folder");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    expect(Array.from(document.querySelectorAll("#plugin-install-phone b")).map(label => label.textContent)).toEqual(["Organize texts you receive", "Hold or refuse texts you send"]);
    expect(document.getElementById("plugin-install-phone-note")).toHaveTextContent("Your phone follows this plugin's rules without asking. You can turn them off on the phone, in Account, then Plugin rules.");
    expect(document.getElementById("plugin-install-phone")?.closest(".plugin-modal-group")?.nextElementSibling).toBe(document.getElementById("plugin-install-phone-note"));
    cleanup();
    renderCard(fakePlugins({ pick: vi.fn(async () => preview()) }));
    await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
    chooseFrom("folder");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    expect(document.getElementById("plugin-install-phone-note")).toBeNull();
  });

  it("says a turned-off plugin with phone access removes its phone rules, whether or not the phone list has any yet", async () => {
    const off = summary("org.sample.quickreplies", { name: "Quick replies", version: "0.9.0", state: "disabled", description: "Short answers.", permissions: ["phone:rules", "storage"] });
    renderCard(fakePlugins({ plugins: [off] }));
    openDetails("org_sample_quickreplies");
    await waitFor(() => expect(document.getElementById("plugin-details-body")).toHaveAttribute("data-details-mode", "view"));
    expect(document.querySelector("#plugin-details-body .plugin-modal-note")?.textContent).toBe("Turned off. Its views and buttons are hidden, and any rules it set on your phones are removed.");
    cleanup();
    renderCard(fakePlugins({ plugins: [quick] }));
    openDetails("org_sample_quickreplies");
    await waitFor(() => expect(document.getElementById("plugin-details-body")).toHaveAttribute("data-details-mode", "view"));
    expect(document.querySelector("#plugin-details-body .plugin-modal-note")?.textContent).toBe("Turned off. Its views and buttons are hidden.");
  });

  it("keys the remove confirmation's rule clause on the phone permission, not on a phone list that may be empty", async () => {
    const phoned = summary("com.example.phone", { name: "Phone helper", permissions: ["phone:rules", "storage"] });
    const { unmount } = renderCard(fakePlugins({ plugins: [phoned] }), { pluginRequest: { pluginId: "com.example.phone", mode: "remove", nonce: 3 } });
    await waitFor(() => expect(dialogTitle()).toBe("Remove Phone helper?"));
    expect(document.getElementById("plugin-remove-confirm-text")?.textContent).toBe("Peppy deletes Phone helper and the data it saved on this computer. Its view and buttons go away, and any rules it set on your phones are removed. This can't be undone.");
    unmount();
    renderCard(fakePlugins({ plugins: [quick] }), { pluginRequest: { pluginId: "org.sample.quickreplies", mode: "remove", nonce: 4 } });
    await waitFor(() => expect(dialogTitle()).toBe("Remove Quick replies?"));
    expect(document.getElementById("plugin-remove-confirm-text")?.textContent).toBe("Peppy deletes Quick replies and the data it saved on this computer. Its view and buttons go away. This can't be undone.");
  });

  it("states the phone note in details for a plugin with phone access, and omits it otherwise", async () => {
    const phoned = summary("com.example.phone", { name: "Phone helper", permissions: ["phone:rules", "phone:sends"] });
    renderCard(fakePlugins({ plugins: [phoned, notes] }));
    openDetails("com_example_phone");
    await waitFor(() => expect(document.getElementById("plugin-details-phone-note")).toHaveTextContent("Your phone follows this plugin's rules without asking. You can turn them off on the phone, in Account, then Plugin rules."));
    cleanup();
    renderCard(fakePlugins({ plugins: [notes] }));
    openDetails("com_example_notes");
    await waitFor(() => expect(document.getElementById("plugin-details-body")).toHaveAttribute("data-details-mode", "view"));
    expect(document.getElementById("plugin-details-phone-note")).toBeNull();
  });

  it("does not repeat aria-checked on the switch", () => {
    renderCard(fakePlugins());
    expect(document.getElementById("plugin-enabled-com_example_notes")).not.toHaveAttribute("aria-checked");
  });

  it("removes from the details modal in place and reports it", async () => {
    const plugins = fakePlugins();
    renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-details-open-com_example_notes") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-details-body")).toHaveAttribute("data-details-mode", "view"));
    expect(document.getElementById("plugin-details-facts")).toHaveTextContent("com.example.notes");
    fireEvent.click(document.getElementById("plugin-details-remove-open") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Remove Conversation notes?"));
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
    fireEvent.click(document.getElementById("plugin-remove-confirm-button") as HTMLElement);
    await waitFor(() => expect(status()).toBe("Conversation notes removed."));
    expect(plugins.remove).toHaveBeenCalledWith("com.example.notes");
  });

  it("shows the locked note and hides the list and the add button while locked", () => {
    renderCard(fakePlugins(), { locked: true });
    expect(document.getElementById("plugins-locked")).toHaveTextContent("Unlock Peppy to see and change plugins.");
    expect(document.getElementById("plugin-list")).toBeNull();
    expect(document.getElementById("plugins-add")).toBeNull();
  });

  it("shows the load error with a retry that refreshes", async () => {
    const plugins = fakePlugins({ loadFailed: true, plugins: [] });
    renderCard(plugins);
    expect(screen.getByText("Couldn't load plugins.")).toHaveAttribute("role", "alert");
    fireEvent.click(document.getElementById("plugins-retry") as HTMLElement);
    await waitFor(() => expect(plugins.refresh).toHaveBeenCalled());
  });

  it("shows the loading note while the list is pending", () => {
    renderCard(fakePlugins({ plugins: [], loading: true }));
    expect(document.getElementById("plugins-loading")).toHaveAttribute("role", "status");
    expect(document.getElementById("plugins-loading")).toHaveTextContent("Loading plugins…");
  });

  it("does not draw a switch for a plugin that needs approval", () => {
    renderCard(fakePlugins({ plugins: [contacts] }));
    expect(document.getElementById("plugin-enabled-org_sample_contacts")).toBeNull();
    expect(document.getElementById("plugin-add-again-org_sample_contacts")).toBeInTheDocument();
  });

  it("shows the empty note when there are no plugins", () => {
    renderCard(fakePlugins({ plugins: [] }));
    expect(document.getElementById("plugins-empty")).toBeInTheDocument();
  });
  it("offers folder and ZIP in the add menu and picks a ZIP package when ZIP is chosen", async () => {
    const plugins = fakePlugins({ pick: vi.fn(async () => preview()) });
    renderCard(plugins);
    fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
    expect(document.getElementById("plugins-add")).toHaveAttribute("aria-expanded", "true");
    expect(screen.queryByRole("menuitem", { name: "Developer folder…" })).toBeNull();
    expect(screen.getByRole("menuitem", { name: "Choose ZIP…" })).toBeInTheDocument();
    fireEvent.click(document.getElementById("plugins-add-zip") as HTMLElement);
    await waitFor(() => expect(plugins.pick).toHaveBeenCalledWith("zip"));
    expect(plugins.pick).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
  });

  it("passes folder when Choose folder is picked", async () => {
    developerFoldersOn();
    const plugins = fakePlugins();
    renderCard(plugins);
    await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
    chooseFrom("folder");
    await waitFor(() => expect(plugins.pick).toHaveBeenCalledWith("folder"));
  });

  it("updates from a folder in details: the details modal closes and consent opens", async () => {
    developerFoldersOn();
    const update = preview({
      kind: "update",
      requiresApproval: true,
      manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0", permissions: ["media:read"] },
      current: { version: "1.2.0", permissions: [], origins: [], contributes: {} },
    });
    const plugins = fakePlugins({ pick: vi.fn(async () => update) });
    renderCard(plugins);
    await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
    openDetails("com_example_notes");
    await waitFor(() => expect(dialogTitle()).toBe("Conversation notes"));
    fireEvent.click(document.getElementById("plugin-details-update-folder") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(plugins.pick).toHaveBeenCalledWith("folder");
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
  });

  it("ignores Update from folder and ZIP while a link update runs", async () => {
    developerFoldersOn();
    const plugins = fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(() => new Promise<InstallPreview | null>(() => undefined)) });
    renderCard(plugins);
    await screen.findByRole("switch", { name: "Run unsigned plugin folders" });
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-details-update-folder")).toHaveAttribute("aria-disabled", "true"));
    expect(document.getElementById("plugin-details-update-zip")).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(document.getElementById("plugin-details-update-folder") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-details-update-zip") as HTMLElement);
    expect(plugins.pick).not.toHaveBeenCalled();
  });

  it("closes the source menu with Escape and returns focus to Add plugin", () => {
    renderCard(fakePlugins());
    fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
    fireEvent.keyDown(screen.getByRole("menu"), { key: "Escape" });
    expect(screen.queryByRole("menu")).toBeNull();
    expect(document.getElementById("plugins-add")).toHaveFocus();
  });

  it("returns to idle when the picker is cancelled", async () => {
    const plugins = fakePlugins({ pick: vi.fn(async () => null) });
    renderCard(plugins);
    chooseFrom("zip");
    await waitFor(() => expect(plugins.pick).toHaveBeenCalledWith("zip"));
    const add = document.getElementById("plugins-add") as HTMLButtonElement;
    await waitFor(() => expect(add).not.toHaveAttribute("aria-busy"));
    expect(add).toBeEnabled();
    expect(add).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(document.querySelector("dialog[open]")).toBeNull();
    expect(status()).toBe("");
    expect(document.getElementById("plugins-error")).toBeNull();
  });

  it("updates from a ZIP in details and keeps details open when the picker is cancelled", async () => {
    const plugins = fakePlugins({ pick: vi.fn(async () => null) });
    renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-details-open-com_example_notes") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Conversation notes"));
    fireEvent.click(document.getElementById("plugin-details-update-zip") as HTMLElement);
    await waitFor(() => expect(plugins.pick).toHaveBeenCalledWith("zip"));
    expect(dialogTitle()).toBe("Conversation notes");
  });

  it("updates from a ZIP in details: the details modal closes and consent opens", async () => {
    const update = preview({
      kind: "update",
      requiresApproval: true,
      manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0", permissions: ["media:read"] },
      current: { version: "1.2.0", permissions: [], origins: [], contributes: {} },
    });
    const plugins = fakePlugins({ pick: vi.fn(async () => update) });
    renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-details-open-com_example_notes") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Conversation notes"));
    fireEvent.click(document.getElementById("plugin-details-update-zip") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(plugins.pick).toHaveBeenCalledWith("zip");
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
  });

  it("reopens the same source after an expired preview", async () => {
    const pick = vi.fn(async () => preview());
    const install = vi.fn(async () => Promise.reject(Object.assign(new Error("expired"), { code: "plugin-preview-expired" })));
    renderCard(fakePlugins({ pick, install }));
    chooseFrom("zip");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await screen.findByText("This preview expired. Choose the plugin again.");
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(pick).toHaveBeenCalledTimes(2));
    expect(pick).toHaveBeenLastCalledWith("zip");
  });
});

describe("PluginSettingsSection", () => {
  const withSettings = (overrides: Partial<PluginSummary> = {}) =>
    summary("com.example.notes", { contributes: { settings: { title: "Conversation notes" } }, ...overrides });
  const renderSection = (plugin: PluginSummary) =>
    render(
      <PluginSettingsSection
        plugin={plugin}
        plugins={fakePlugins({ render: vi.fn(async () => ({ status: "ok" as const, tree: { version: 1 as const, root: { type: "text" as const, text: "Settings body" } } })) })}
        onRemove={vi.fn()}
      />,
    );

  it("draws the heading row from the settings variant and owns the frame hooks exactly once", async () => {
    renderSection(withSettings());
    const section = document.getElementById("settings-plugin-com_example_notes") as HTMLElement;
    expect(section).toHaveAttribute("data-settings-section", "plugin-com_example_notes");
    expect(section).toHaveAttribute("data-plugin-state", "ready");
    expect(section).toHaveAttribute("aria-labelledby", "settings-plugin-com_example_notes-title");
    const heading = document.getElementById("settings-plugin-com_example_notes-title");
    expect(heading?.tagName).toBe("H2");
    expect(heading).toHaveTextContent("Conversation notes");
    expect(section.querySelector(".settings-heading-row")).toBeInTheDocument();
    expect(section.querySelector("[data-plugin-frame-menu-button]")).toBeInTheDocument();
    expect(document.querySelectorAll('[data-plugin-frame="com.example.notes"]')).toHaveLength(1);
    expect(await screen.findByText("Settings body")).toBeInTheDocument();
  });

  it("reports a stopped plugin's real state on the card", () => {
    renderSection(withSettings({ id: "org.sample.digest", name: "Weekly digest", state: "stopped", stopReason: "timeout" }));
    expect(document.getElementById("settings-plugin-org_sample_digest")).toHaveAttribute("data-plugin-state", "stopped");
    expect(document.querySelectorAll('[data-plugin-frame="org.sample.digest"]')).toHaveLength(1);
  });
});

const linkField = () => document.getElementById("plugins-link-url") as HTMLInputElement;
const continueButton = () => document.getElementById("plugins-link-continue") as HTMLButtonElement;
const openLinkDialog = () => {
  fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
  fireEvent.click(document.getElementById("plugins-add-link") as HTMLElement);
};
const typeLink = (value: string) => fireEvent.change(linkField(), { target: { value } });
const continueLink = () => fireEvent.click(continueButton());
const openDetails = (dom: string) => fireEvent.click(document.getElementById(`plugin-details-open-${dom}`) as HTMLElement);
const alertTexts = () => Array.from(document.querySelectorAll('[role="alert"]')).map(element => element.textContent);
const VALID_LINK = "https://github.com/mattv8/peppy-plugins.git#whatsapp";

describe("GitHub link", () => {
  it("lists folder, ZIP and GitHub link in the add menu, and arrow keys and End reach the link", () => {
    renderCard(fakePlugins());
    fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
    expect(screen.getAllByRole("menuitem").map(item => item.id)).toEqual(["plugins-add-zip", "plugins-add-link"]);
    const menu = screen.getByRole("menu", { name: "Add plugin from" });
    document.getElementById("plugins-add-zip")?.focus();
    fireEvent.keyDown(menu, { key: "ArrowDown" });
    expect(document.getElementById("plugins-add-link")).toHaveFocus();
    fireEvent.keyDown(menu, { key: "End" });
    expect(document.getElementById("plugins-add-link")).toHaveFocus();
  });

  it("opens the link dialog with focus in the field, described by the hint", async () => {
    renderCard(fakePlugins());
    openLinkDialog();
    await waitFor(() => expect(dialogTitle()).toBe("Add plugin from GitHub"));
    expect(document.getElementById("plugins-link")).toBeInTheDocument();
    expect(linkField()).toHaveFocus();
    expect(linkField()).toHaveAttribute("aria-describedby", "plugins-link-hint");
  });

  it.each([
    ["", "Paste the plugin's GitHub link."],
    ["http://github.com/a/b#c", "Use a link that starts with https://github.com/."],
    ["https://github.com/a#c", "This link is missing the owner or the repository. Use https://github.com/owner/repo#plugin."],
    ["https://github.com/a/b/tree/main#c", "Use the repository's own link, without /tree, /releases or anything else after its name."],
    ["https://github.com/a/b", "Add # and the plugin's name to the end, for example #whatsapp."],
    ["https://github.com/a/b#", "Add # and the plugin's name to the end, for example #whatsapp."],
    ["https://github.com/a/b#WhatsApp", "The name after # can use only lowercase letters, numbers and hyphens, and starts with a letter."],
    ["https://github.com/a/b/#c", "Remove the / before #."],
  ])("explains why %j is not a plugin link, keeps focus in the field and never resolves it", async (value, message) => {
    const resolveLink = vi.fn(async () => null);
    renderCard(fakePlugins({ resolveLink }));
    openLinkDialog();
    typeLink(value);
    continueLink();
    expect(document.getElementById("plugins-link-error")).toHaveTextContent(message);
    expect(document.getElementById("plugins-link-error")).toHaveAttribute("role", "alert");
    expect(linkField()).toHaveAttribute("aria-invalid", "true");
    expect(linkField()).toHaveAttribute("aria-describedby", "plugins-link-error plugins-link-hint");
    expect(linkField()).toHaveFocus();
    expect(resolveLink).not.toHaveBeenCalled();
  });

  it("clears a validation error as soon as the field is edited", async () => {
    renderCard(fakePlugins());
    openLinkDialog();
    typeLink("https://github.com/a/b");
    continueLink();
    expect(document.getElementById("plugins-link-error")).toBeInTheDocument();
    typeLink("https://github.com/a/b#whatsapp");
    expect(document.getElementById("plugins-link-error")).toBeNull();
    expect(linkField()).not.toHaveAttribute("aria-invalid");
  });

  it("resolves the trimmed link", async () => {
    const resolveLink = vi.fn(() => new Promise<null>(() => undefined));
    renderCard(fakePlugins({ resolveLink }));
    openLinkDialog();
    typeLink(`  ${VALID_LINK}  `);
    continueLink();
    expect(resolveLink).toHaveBeenCalledWith(VALID_LINK, expect.any(AbortSignal));
  });

  it("shows the progress state, keeps Continue focusable, and ignores a second press while resolving", async () => {
    const resolveLink = vi.fn(() => new Promise<null>(() => undefined));
    renderCard(fakePlugins({ resolveLink }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    expect(continueButton()).toHaveTextContent("Getting plugin…");
    expect(continueButton()).toHaveAttribute("aria-disabled", "true");
    expect(continueButton()).toBeEnabled();
    expect(linkField()).toHaveAttribute("readonly");
    expect(document.getElementById("plugins-link-progress")).toHaveTextContent("Getting the newest release from GitHub…");
    expect(document.getElementById("plugins-add")).toHaveAttribute("aria-busy", "true");
    continueLink();
    expect(resolveLink).toHaveBeenCalledTimes(1);
  });

  it("cancels the download with Cancel: aborts it, closes the dialog, returns focus and drops a late preview", async () => {
    let signal: AbortSignal | undefined;
    let deliver: (value: InstallPreview | null) => void = () => undefined;
    const resolveLink = vi.fn((_url: string, requestSignal: AbortSignal) => {
      signal = requestSignal;
      return new Promise<InstallPreview | null>(resolve => {
        deliver = resolve;
      });
    });
    renderCard(fakePlugins({ resolveLink }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    fireEvent.click(document.getElementById("plugins-link-cancel") as HTMLElement);
    expect(document.getElementById("plugins-link")).toBeNull();
    expect(signal?.aborted).toBe(true);
    expect(document.getElementById("plugins-add")).toHaveFocus();
    await act(async () => deliver(preview({ link: { url: REPO_URL, tag: "whatsapp-v0.2.0" } })));
    expect(document.getElementById("plugin-install-consent")).toBeNull();
    expect(status()).toBe("");
  });

  it("cancels the download with Escape", async () => {
    let signal: AbortSignal | undefined;
    renderCard(fakePlugins({ resolveLink: vi.fn((_url: string, requestSignal: AbortSignal) => {
      signal = requestSignal;
      return new Promise<InstallPreview | null>(() => undefined);
    }) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    fireEvent.keyDown(linkField(), { key: "Escape" });
    expect(document.getElementById("plugins-link")).toBeNull();
    expect(signal?.aborted).toBe(true);
  });

  it("hands a new link preview to consent, with its source line", async () => {
    const link = { url: REPO_URL, tag: "whatsapp-v0.2.0" };
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => preview({ link })) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    expect(document.getElementById("plugins-link")).toBeNull();
    expect(document.getElementById("plugin-install-source")).toHaveTextContent("From github.com/mattv8/peppy-plugins, release whatsapp-v0.2.0");
  });

  it("omits the consent source line when the preview has no link", async () => {
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => preview()) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    expect(document.getElementById("plugin-install-source")).toBeNull();
  });

  it("installs a link update that adds no access, and reports an unchanged link without consent", async () => {
    const link = { url: REPO_URL, tag: "whatsapp-v0.2.0" };
    const install = vi.fn(async () => summary("org.sample.tables", { name: "Table tools", version: "1.0.0" }));
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => preview({ kind: "update", requiresApproval: false, link })), install }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    await waitFor(() => expect(status()).toBe("Table tools updated to 1.0.0."));
    expect(document.querySelector("dialog[open]")).toBeNull();
  });

  it("reports an unchanged link without consent", async () => {
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => preview({ kind: "same", requiresApproval: false, link: { url: REPO_URL, tag: "whatsapp-v1.0.0" } })) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    await waitFor(() => expect(status()).toBe("Table tools 1.0.0 is already added and unchanged."));
    expect(document.querySelector("dialog[open]")).toBeNull();
  });

  describe("same version from a link (source change)", () => {
    const sourceChangePreview = () =>
      preview({
        kind: "update",
        requiresApproval: true,
        previewId: "preview-source",
        sourceChangeOnly: true,
        link: { url: REPO_URL, tag: "whatsapp-v1.2.0" },
        manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.2.0" },
        current: { version: "1.2.0", permissions: [], origins: [], contributes: {} },
        added: { permissions: [], origins: [], contributions: [] },
      });

    it("asks to get the plugin's updates from this link, with the same version and source line", async () => {
      renderCard(fakePlugins({ resolveLink: vi.fn(async () => sourceChangePreview()) }));
      openLinkDialog();
      typeLink(VALID_LINK);
      continueLink();
      await waitFor(() => expect(dialogTitle()).toBe("Get Conversation notes updates from this link?"));
      expect(document.getElementById("plugin-install-source-change")?.textContent).toBe("Conversation notes 1.2.0 is already added. Future updates come from mattv8/peppy-plugins on GitHub.");
      expect(document.getElementById("plugin-install-source")).toHaveTextContent("From github.com/mattv8/peppy-plugins, release whatsapp-v1.2.0");
      expect(document.getElementById("plugin-install-confirm")).toHaveTextContent("Use this link");
      expect(document.getElementById("plugin-install-confirm")).toBeDisabled();
    });

    it("records the link when the person checks the box and confirms", async () => {
      const install = vi.fn(async () => summary("com.example.notes", { version: "1.2.0", source: linkSource() }));
      renderCard(fakePlugins({ resolveLink: vi.fn(async () => sourceChangePreview()), install }));
      openLinkDialog();
      typeLink(VALID_LINK);
      continueLink();
      await waitFor(() => expect(dialogTitle()).toBe("Get Conversation notes updates from this link?"));
      fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
      fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
      await waitFor(() => expect(status()).toBe("Peppy now checks mattv8/peppy-plugins for Conversation notes updates."));
      expect(install).toHaveBeenCalledWith("preview-source");
      expect(document.querySelector("dialog[open]")).toBeNull();
    });

    it("says where updates come from, without promising checks, when update checks are off after the change", async () => {
      const install = vi.fn(async () => summary("com.example.notes", { version: "1.2.0", source: linkSource(false) }));
      renderCard(fakePlugins({ resolveLink: vi.fn(async () => sourceChangePreview()), install }));
      openLinkDialog();
      typeLink(VALID_LINK);
      continueLink();
      await waitFor(() => expect(dialogTitle()).toBe("Get Conversation notes updates from this link?"));
      fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
      fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
      await waitFor(() => expect(status()).toBe("Conversation notes now gets updates from mattv8/peppy-plugins."));
    });

    it("uses neutral copy for a same-version link update whose files differ", async () => {
      const install = vi.fn(async () => summary("com.example.notes", { version: "1.2.0", source: linkSource() }));
      const replacing = preview({
        kind: "update",
        requiresApproval: true,
        previewId: "preview-replace",
        sourceChangeOnly: false,
        link: { url: REPO_URL, tag: "whatsapp-v1.2.0" },
        manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.2.0" },
        current: { version: "1.2.0", permissions: [], origins: [], contributes: {} },
      });
      renderCard(fakePlugins({ resolveLink: vi.fn(async () => replacing), install }));
      openLinkDialog();
      typeLink(VALID_LINK);
      continueLink();
      await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes from this link?"));
      expect(document.getElementById("plugin-install-replace")?.textContent).toBe("This replaces Conversation notes's files with the release from mattv8/peppy-plugins. Future updates come from there.");
      expect(document.getElementById("plugin-install-source-change")).toBeNull();
      expect(document.getElementById("plugin-install-confirm")).toHaveTextContent(/^Update$/);
      fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
      fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
      await waitFor(() => expect(status()).toBe("Conversation notes updated to 1.2.0."));
    });

    it("leaves the plugin unchanged when cancelled", async () => {
      renderCard(fakePlugins({ resolveLink: vi.fn(async () => sourceChangePreview()) }));
      openLinkDialog();
      typeLink(VALID_LINK);
      continueLink();
      await waitFor(() => expect(dialogTitle()).toBe("Get Conversation notes updates from this link?"));
      fireEvent.click(document.getElementById("plugin-install-cancel") as HTMLElement);
      await waitFor(() => expect(status()).toBe("Conversation notes is unchanged."));
      expect(document.querySelector("dialog[open]")).toBeNull();
    });

    it("says a same version is already added when nothing changes", async () => {
      renderCard(fakePlugins({ resolveLink: vi.fn(async () => preview({ kind: "same", requiresApproval: false, link: { url: REPO_URL, tag: "whatsapp-v1.2.0" }, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.2.0" } })) }));
      openLinkDialog();
      typeLink(VALID_LINK);
      continueLink();
      await waitFor(() => expect(status()).toBe("Conversation notes 1.2.0 is already added and unchanged."));
      expect(document.querySelector("dialog[open]")).toBeNull();
    });
  });

  it("reopens the link dialog with the link filled in, focused on Continue, when Choose again is pressed", async () => {
    const link = { url: REPO_URL, tag: "whatsapp-v0.2.0" };
    const install = vi.fn(async () => Promise.reject(Object.assign(new Error("expired"), { code: "plugin-preview-expired" })));
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => preview({ link })), install }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await screen.findByText("This preview expired. Choose the plugin again.");
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Add plugin from GitHub"));
    expect(linkField()).toHaveValue(link.url);
    expect(continueButton()).toHaveFocus();
  });

  it("shows a field-type error on the field and focuses it", async () => {
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-repo-not-found" }))) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    expect(await screen.findByText("Peppy couldn't find this repository. Check the link, and that the repository is public.")).toHaveAttribute("id", "plugins-link-error");
    expect(linkField()).toHaveAttribute("aria-invalid", "true");
    expect(linkField()).toHaveFocus();
  });

  it("shows an alert-type error under the form and focuses Continue", async () => {
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-download-failed" }))) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    expect(await screen.findByText("Couldn't reach GitHub. Check your connection and try again.")).toHaveAttribute("role", "alert");
    expect(linkField()).not.toHaveAttribute("aria-invalid");
    expect(continueButton()).toHaveFocus();
    expect(continueButton()).toBeEnabled();
  });

  it("shows the add fallback for an unknown code and never the raw bridge message", async () => {
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => Promise.reject(Object.assign(new Error("raw bridge text"), { code: "something-new" }))) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    expect(await screen.findByText("Couldn't add this plugin. Try again.")).toHaveAttribute("role", "alert");
    expect(screen.queryByText(/raw bridge text/)).toBeNull();
  });
});

describe("update rows", () => {
  it("shows the update badge and button only for an available update that is not waiting for approval", () => {
    const withUpdate = { ...contacts, updateAvailable: { version: "0.4.0", tag: "contacts-v0.4.0" } };
    renderCard(fakePlugins({ plugins: [linked, quick, withUpdate] }));
    const row = document.getElementById("plugin-row-com_example_notes") as HTMLElement;
    expect(row.querySelector('[data-plugin-badge="update"]')).toHaveTextContent("Update available");
    expect(row).toHaveAttribute("data-plugin-update", "available");
    const button = document.getElementById("plugin-update-com_example_notes") as HTMLElement;
    expect(button).toHaveTextContent("Update to 1.3.0");
    expect(button).toHaveAccessibleName("Update Conversation notes to 1.3.0");
    expect(document.getElementById("plugin-update-org_sample_quickreplies")).toBeNull();
    expect(document.getElementById("plugin-update-org_sample_contacts")).toBeNull();
    expect(document.querySelector('#plugin-row-org_sample_contacts [data-plugin-badge="update"]')).toBeNull();
  });

  it("updates a row through fetchUpdate and shows the updating state with a Cancel button", async () => {
    const fetchUpdate = vi.fn(() => new Promise<InstallPreview | null>(() => undefined));
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await waitFor(() => expect(status()).toBe("Getting Conversation notes 1.3.0…"));
    expect(fetchUpdate).toHaveBeenCalledWith("com.example.notes", expect.any(AbortSignal));
    expect(document.getElementById("plugin-row-com_example_notes")).toHaveAttribute("aria-busy", "true");
    expect(document.getElementById("plugin-row-com_example_notes")).toHaveAttribute("data-plugin-update", "updating");
    const button = document.getElementById("plugin-update-com_example_notes") as HTMLElement;
    expect(button).toHaveTextContent("Updating…");
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(document.getElementById("plugin-update-cancel-com_example_notes")).toHaveAccessibleName("Cancel updating Conversation notes");
  });

  it("installs an update that adds no access and moves focus to the row's Details", async () => {
    const fetchUpdate = vi.fn(async () => preview({ kind: "update", requiresApproval: false, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } }));
    const install = vi.fn(async () => summary("com.example.notes", { version: "1.3.0", source: linkSource() }));
    const plugins = fakePlugins({ plugins: [linked], fetchUpdate, install });
    renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await waitFor(() => expect(status()).toBe("Conversation notes updated to 1.3.0."));
    expect(install).toHaveBeenCalledWith("preview-1");
    expect(document.querySelector("dialog[open]")).toBeNull();
    expect(document.getElementById("plugin-details-open-com_example_notes")).toHaveFocus();
  });

  it("opens update consent for an update that adds access; cancelling says so and keeps the badge", async () => {
    const update = preview({ kind: "update", requiresApproval: true, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => update) }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    fireEvent.click(document.getElementById("plugin-install-cancel") as HTMLElement);
    await waitFor(() => expect(status()).toBe("Conversation notes wasn't updated."));
    expect(document.querySelector('#plugin-row-com_example_notes [data-plugin-badge="update"]')).toBeInTheDocument();
    expect(document.getElementById("plugin-update-com_example_notes")).toHaveFocus();
  });

  it("cancels a row update with its Cancel button: aborts, says so and focuses the Update button", async () => {
    const fetchUpdate = vi.fn((_id: string, signal: AbortSignal) => new Promise<InstallPreview | null>(resolve => {
      signal.addEventListener("abort", () => resolve(null));
    }));
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    fireEvent.click(await screen.findByRole("button", { name: "Cancel updating Conversation notes" }));
    await waitFor(() => expect(status()).toBe("Conversation notes wasn't updated."));
    expect(fetchUpdate.mock.calls[0]?.[1].aborted).toBe(true);
    expect(document.getElementById("plugin-update-com_example_notes")).toHaveFocus();
    expect(document.getElementById("plugin-update-cancel-com_example_notes")).toBeNull();
  });

  it("shows a failed update as the row's error and keeps the Update button as the retry", async () => {
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-id-mismatch" }))) }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    expect(await screen.findByText("The newest release is a different plugin, so Peppy kept the version you have. Tell the plugin's author.")).toHaveAttribute("role", "alert");
    expect(document.getElementById("plugin-update-com_example_notes")).toHaveTextContent("Update to 1.3.0");
  });

  it("gives every update row its own unique ids", () => {
    const other = summary("org.sample.other", { name: "Other tool", source: linkSource(), updateAvailable: { version: "2.0.0", tag: "other-v2.0.0" } });
    renderCard(fakePlugins({ plugins: [linked, other] }));
    expect(document.querySelectorAll("#plugin-update-com_example_notes")).toHaveLength(1);
    expect(document.querySelectorAll("#plugin-update-org_sample_other")).toHaveLength(1);
    const ids = Array.from(document.querySelectorAll("[id]"), element => element.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("hides the link item, the badge and the Updates group on a host without the new methods", () => {
    renderCard(fakePlugins({ plugins: [linked], resolveLink: undefined, fetchUpdate: undefined, checkUpdates: undefined, setUpdateChecks: undefined }));
    fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
    expect(document.getElementById("plugins-add-link")).toBeNull();
    fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
    expect(document.querySelector('[data-plugin-badge="update"]')).toBeNull();
    expect(document.getElementById("plugin-update-com_example_notes")).toBeNull();
    openDetails("com_example_notes");
    expect(document.getElementById("plugin-details-facts")).toBeInTheDocument();
    expect(document.getElementById("plugin-details-updates")).toBeNull();
  });
});

describe("plugin details updates", () => {
  it("shows a link plugin's repository as a button that opens it through the bridge", async () => {
    renderCard(fakePlugins({ plugins: [linked] }));
    openDetails("com_example_notes");
    const source = await waitFor(() => {
      const element = document.getElementById("plugin-details-source-link");
      expect(element).toBeInTheDocument();
      return element as HTMLElement;
    });
    expect(source).toHaveTextContent("github.com/mattv8/peppy-plugins#whatsapp");
    fireEvent.click(source);
    expect(bridgeMock.bridge.open_external_url).toHaveBeenCalledWith("https://github.com/mattv8/peppy-plugins");
  });

  it("says a folder or ZIP plugin is never checked, with no switch and no Check now", () => {
    renderCard(fakePlugins());
    openDetails("com_example_notes");
    expect(document.getElementById("plugin-details-facts")).toHaveTextContent("Added from a folder or ZIP file on this computer.");
    expect(document.getElementById("plugin-details-updates")).toBeInTheDocument();
    expect(document.getElementById("plugin-details-update-file-note")).toHaveTextContent("Peppy doesn't check folder or ZIP plugins for updates. To get updates, add it again from its GitHub link.");
    expect(document.getElementById("plugin-details-update-checks")).toBeNull();
    expect(document.getElementById("plugin-details-check")).toBeNull();
  });

  it("shows the available version and an Update button in the Updates group", () => {
    renderCard(fakePlugins({ plugins: [linked] }));
    openDetails("com_example_notes");
    expect(document.getElementById("plugin-details-update-status")).toHaveTextContent("Version 1.3.0 is available.");
    expect(document.getElementById("plugin-details-update")).toHaveTextContent("Update to 1.3.0");
    expect(document.getElementById("plugin-details-check")).not.toHaveAttribute("aria-disabled");
  });

  it("shows the checking state while Check now runs", async () => {
    renderCard(fakePlugins({ plugins: [linked], checkUpdates: vi.fn(() => new Promise<PluginSummary>(() => undefined)) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-check") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-details-update-status")).toHaveTextContent("Checking for updates…"));
    expect(document.getElementById("plugin-details-check")).toHaveAttribute("aria-disabled", "true");
  });

  it("reports the last check when the plugin is up to date", () => {
    renderCard(fakePlugins({ plugins: [summary("com.example.notes", { source: linkSource(true, "2026-12-04T10:00:00.000Z") })] }));
    openDetails("com_example_notes");
    expect(document.getElementById("plugin-details-update-status")?.textContent).toMatch(/^Up to date\. Last checked .+\.$/);
  });

  it("shows a manual check's error in the details alert", async () => {
    renderCard(fakePlugins({ plugins: [linked], checkUpdates: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-rate-limited" }))) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-check") as HTMLElement);
    const error = await screen.findByText("GitHub is limiting requests from this network. Try again in an hour.");
    expect(error).toHaveAttribute("id", "plugin-details-update-error");
    expect(error).toHaveAttribute("role", "alert");
  });

  it("turns update checks off from the switch: the details status, Check now and badge follow, and the card status stays", async () => {
    const setUpdateChecks = vi.fn(async (id: string, enabled: boolean) => summary(id, { source: linkSource(enabled) }));
    const { rerender } = renderCard(fakePlugins({ plugins: [linked], setUpdateChecks }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update-checks") as HTMLElement);
    await waitFor(() => expect(setUpdateChecks).toHaveBeenCalledWith("com.example.notes", false));
    rerender(<PluginsSettings plugins={fakePlugins({ plugins: [summary("com.example.notes", { source: linkSource(false) })], setUpdateChecks })} locked={false} />);
    expect(document.getElementById("plugin-details-update-status")).toHaveTextContent("Update checks are off. Peppy won't tell you about new versions.");
    expect(document.getElementById("plugin-details-check")).toHaveAttribute("aria-disabled", "true");
    expect(document.querySelector('#plugin-row-com_example_notes [data-plugin-badge="update"]')).toBeNull();
    expect(status()).toBe("");
  });

  it("clears an earlier 'Updated to' note when checks are switched off", async () => {
    const fetchUpdate = vi.fn(async () => preview({ kind: "update", requiresApproval: false, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } }));
    const install = vi.fn(async () => summary("com.example.notes", { version: "1.3.0", source: linkSource() }));
    const setUpdateChecks = vi.fn(async (id: string, enabled: boolean) => summary(id, { source: linkSource(enabled) }));
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate, install, setUpdateChecks }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-details-update-status")).toHaveTextContent("Updated to 1.3.0."));
    fireEvent.click(document.getElementById("plugin-details-update-checks") as HTMLElement);
    await waitFor(() => expect(setUpdateChecks).toHaveBeenCalledWith("com.example.notes", false));
    await waitFor(() => expect(document.getElementById("plugin-details-update-status")).not.toHaveTextContent("Updated to 1.3.0."));
  });

  it("shows 'Update checks are on.' in details when checks are switched on", async () => {
    const setUpdateChecks = vi.fn(async (id: string, enabled: boolean) => summary(id, { source: linkSource(enabled) }));
    renderCard(fakePlugins({ plugins: [summary("com.example.notes", { source: linkSource(false) })], setUpdateChecks }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update-checks") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-details-update-status")).toHaveTextContent("Update checks are on."));
    expect(status()).toBe("");
  });

  it("uses the turn-on/turn-off copy when a switch change fails, in details", async () => {
    renderCard(fakePlugins({ plugins: [linked], setUpdateChecks: vi.fn(async () => Promise.reject(new Error("boom"))) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update-checks") as HTMLElement);
    expect(await screen.findByText("Couldn't turn update checks off for Conversation notes. Try again.")).toHaveAttribute("role", "alert");
  });

  it("announces a failed update in exactly one alert while details is open", async () => {
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-download-failed" }))) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update") as HTMLElement);
    await waitFor(() => expect(alertTexts()).toContain("Couldn't reach GitHub. Check your connection and try again."));
    expect(alertTexts()).toEqual(["Couldn't reach GitHub. Check your connection and try again."]);
    expect(document.getElementById("plugin-details-update-error")).toBeInTheDocument();
  });

  it("closes details before consent for an update that adds access", async () => {
    const update = preview({ kind: "update", requiresApproval: true, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => update) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
  });

  it("shows the About copy for link and folder updates and the empty state's three sources", () => {
    const { unmount } = renderCard(fakePlugins({ plugins: [] }));
    expect(document.getElementById("plugins-empty")).toHaveTextContent("No plugins yet.");
    unmount();
    renderCard(fakePlugins());
    fireEvent.click(document.getElementById("plugins-help-open") as HTMLElement);
    expect(document.getElementById("plugins-help-body")).toHaveTextContent("Plugins added from a GitHub link get update checks, and Peppy asks again before an update gets more access. Plugins added from a folder or ZIP file never update.");
  });
});

describe("fix round", () => {
  it("aborts a running update when the app locks", async () => {
    let signal: AbortSignal | undefined;
    const fetchUpdate = vi.fn((_id: string, requestSignal: AbortSignal) => {
      signal = requestSignal;
      return new Promise<InstallPreview | null>(() => undefined);
    });
    const plugins = fakePlugins({ plugins: [linked], fetchUpdate });
    const { rerender } = renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await waitFor(() => expect(fetchUpdate).toHaveBeenCalled());
    rerender(<PluginsSettings plugins={plugins} locked />);
    expect(signal?.aborted).toBe(true);
    expect(document.getElementById("plugins-locked")).toBeInTheDocument();
  });

  it("cancels a details update from its Cancel button and focuses the Update button", async () => {
    let signal: AbortSignal | undefined;
    const fetchUpdate = vi.fn((_id: string, requestSignal: AbortSignal) => {
      signal = requestSignal;
      return new Promise<InstallPreview | null>(resolve => {
        requestSignal.addEventListener("abort", () => resolve(null));
      });
    });
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update") as HTMLElement);
    fireEvent.click(await waitFor(() => {
      const cancel = document.getElementById("plugin-details-update-cancel");
      expect(cancel).toBeInTheDocument();
      return cancel as HTMLElement;
    }));
    await waitFor(() => expect(document.getElementById("plugin-details-update-status")).toHaveTextContent("Conversation notes wasn't updated."));
    expect(signal?.aborted).toBe(true);
    expect(document.getElementById("plugin-details-update")).toHaveFocus();
    expect(document.getElementById("plugin-details-update-cancel")).toBeNull();
    expect(status()).toBe("");
  });

  it("does not crash on a stored check time that isn't a date", () => {
    renderCard(fakePlugins({ plugins: [summary("com.example.notes", { source: linkSource(true, "not a date") })] }));
    openDetails("com_example_notes");
    expect(document.getElementById("plugin-details-update-status")?.textContent).toBe("Up to date.");
  });

  it("keeps an error announced in details quiet on the row after details closes", async () => {
    const copy = "Couldn't reach GitHub. Check your connection and try again.";
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-download-failed" }))) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update") as HTMLElement);
    await waitFor(() => expect(alertTexts()).toEqual([copy]));
    fireEvent.click(document.getElementById("plugin-details-close") as HTMLElement);
    await waitFor(() => expect(document.querySelector("dialog[open]")).toBeNull());
    expect(screen.getByText(copy)).not.toHaveAttribute("role");
    expect(alertTexts()).toEqual([]);
  });

  it("shows 'Couldn't check for updates.' in the status line when a manual check fails", async () => {
    renderCard(fakePlugins({ plugins: [linked], checkUpdates: vi.fn(async () => Promise.reject(Object.assign(new Error("raw"), { code: "plugin-rate-limited" }))) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-check") as HTMLElement);
    await screen.findByText("GitHub is limiting requests from this network. Try again in an hour.");
    expect(document.getElementById("plugin-details-update-status")?.textContent).toBe("Couldn't check for updates.");
  });
});

describe("review fix round 2", () => {
  const stale = () => Object.assign(new Error("stale"), { code: "stale" });
  const deferred = <T,>() => {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>(next => {
      resolve = next;
    });
    return { promise, resolve };
  };

  it("keeps a second approval queued behind the first: unchecked, and closing the first doesn't close it", async () => {
    const other = summary("org.sample.other", { name: "Other tool", version: "2.0.0", source: linkSource(), updateAvailable: { version: "2.1.0", tag: "other-v2.1.0" } });
    const first = deferred<InstallPreview | null>();
    const second = deferred<InstallPreview | null>();
    const fetchUpdate = vi.fn((id: string) => (id === "com.example.notes" ? first.promise : second.promise));
    const updateA = preview({ kind: "update", requiresApproval: true, previewId: "preview-a", manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    const updateB = preview({ kind: "update", requiresApproval: true, previewId: "preview-b", manifest: { ...preview().manifest, id: "org.sample.other", name: "Other tool", version: "2.1.0" } });
    renderCard(fakePlugins({ plugins: [linked, other], fetchUpdate }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-update-org_sample_other") as HTMLElement);
    await act(async () => first.resolve(updateA));
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    expect(document.getElementById("plugin-install-check")).toBeChecked();
    await act(async () => second.resolve(updateB));
    expect(dialogTitle()).toBe("Update Conversation notes?");
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
    fireEvent.click(document.getElementById("plugin-install-cancel") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Other tool?"));
    expect(document.getElementById("plugin-install-check")).not.toBeChecked();
    expect(document.getElementById("plugin-install-confirm")).toBeDisabled();
    expect(status()).toBe("Conversation notes wasn't updated.");
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
  });

  it("closes the link dialog silently when resolving is rejected as stale", async () => {
    renderCard(fakePlugins({ resolveLink: vi.fn(async () => Promise.reject(stale())) }));
    openLinkDialog();
    typeLink(VALID_LINK);
    continueLink();
    await waitFor(() => expect(document.getElementById("plugins-link")).toBeNull());
    expect(alertTexts()).toEqual([]);
    expect(status()).toBe("");
  });

  it("ends a row update silently when fetching is rejected as stale, with no 'Getting' status left", async () => {
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => Promise.reject(stale())) }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-row-com_example_notes")).not.toHaveAttribute("aria-busy"));
    expect(alertTexts()).toEqual([]);
    expect(document.querySelector(".plugin-row-error")).toBeNull();
    expect(status()).toBe("");
  });

  it("ends a details update silently when fetching is rejected as stale", async () => {
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => Promise.reject(stale())) }));
    openDetails("com_example_notes");
    fireEvent.click(document.getElementById("plugin-details-update") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-details-update")).not.toHaveAttribute("aria-busy"));
    expect(alertTexts()).toEqual([]);
    expect(document.getElementById("plugin-details-update-status")?.textContent).toBe("Version 1.3.0 is available.");
  });

  it("ends a direct update install silently when it is rejected as stale", async () => {
    const fetchUpdate = vi.fn(async () => preview({ kind: "update", requiresApproval: false, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } }));
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate, install: vi.fn(async () => Promise.reject(stale())) }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-row-com_example_notes")).not.toHaveAttribute("aria-busy"));
    expect(alertTexts()).toEqual([]);
    expect(document.querySelector(".plugin-row-error")).toBeNull();
    expect(status()).toBe("");
  });

  it("closes update consent silently when its install is rejected as stale", async () => {
    const update = preview({ kind: "update", requiresApproval: true, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    renderCard(fakePlugins({ plugins: [linked], fetchUpdate: vi.fn(async () => update), install: vi.fn(async () => Promise.reject(stale())) }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(document.querySelector("dialog[open]")).toBeNull());
    expect(alertTexts()).toEqual([]);
    expect(status()).toBe("");
  });
});

describe("final gate: one plugin dialog at a time", () => {
  const deferredPreview = () => {
    let resolve!: (value: InstallPreview | null) => void;
    const promise = new Promise<InstallPreview | null>(next => {
      resolve = next;
    });
    return { promise, resolve };
  };
  const otherTool = summary("org.sample.other", { name: "Other tool", version: "2.0.0", source: linkSource(), updateAvailable: { version: "2.1.0", tag: "other-v2.1.0" } });
  const approvals = (installImpl: (previewId: string) => Promise<PluginSummary>) => {
    const install = vi.fn(installImpl);
    const first = deferredPreview();
    const second = deferredPreview();
    const link = { url: REPO_URL, tag: "whatsapp-v1.3.0" };
    const updateA = preview({ kind: "update", requiresApproval: true, previewId: "preview-a", link, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    const updateB = preview({ kind: "update", requiresApproval: true, previewId: "preview-b", link, manifest: { ...preview().manifest, id: "org.sample.other", name: "Other tool", version: "2.1.0" } });
    const fetchUpdate = vi.fn((id: string) => (id === "com.example.notes" ? first.promise : second.promise));
    return { fetchUpdate, install, first, second, updateA, updateB };
  };

  it("shows only the link retry when an expired approval chooses again, and the queued approval waits until it settles", async () => {
    const expired = Object.assign(new Error("expired"), { code: "plugin-preview-expired" });
    const flow = approvals(async () => Promise.reject(expired));
    renderCard(fakePlugins({ plugins: [linked, otherTool], fetchUpdate: flow.fetchUpdate, install: flow.install }));
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-update-org_sample_other") as HTMLElement);
    await act(async () => flow.first.resolve(flow.updateA));
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes from this link?"));
    await act(async () => flow.second.resolve(flow.updateB));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await screen.findByText("This preview expired. Choose the plugin again.");
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Add plugin from GitHub"));
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
    expect(document.getElementById("plugin-install-consent")).toBeNull();
    fireEvent.click(document.getElementById("plugins-link-cancel") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Other tool from this link?"));
    expect(document.querySelectorAll("dialog[open]")).toHaveLength(1);
    expect(document.getElementById("plugin-install-check")).not.toBeChecked();
  });

  it("closes an open approval and drops a queued one on lock, and installs nothing", async () => {
    const flow = approvals(async () => summary("com.example.notes"));
    const plugins = fakePlugins({ plugins: [linked, otherTool], fetchUpdate: flow.fetchUpdate, install: flow.install });
    const { rerender } = renderCard(plugins);
    fireEvent.click(document.getElementById("plugin-update-com_example_notes") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-update-org_sample_other") as HTMLElement);
    await act(async () => flow.first.resolve(flow.updateA));
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes from this link?"));
    await act(async () => flow.second.resolve(flow.updateB));
    rerender(<PluginsSettings plugins={plugins} locked />);
    expect(document.querySelector("dialog[open]")).toBeNull();
    expect(flow.install).not.toHaveBeenCalled();
    rerender(<PluginsSettings plugins={plugins} locked={false} />);
    expect(document.querySelector("dialog[open]")).toBeNull();
    expect(flow.install).not.toHaveBeenCalled();
  });
});
