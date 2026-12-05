import "@testing-library/jest-dom/vitest";
import { readFileSync } from "node:fs";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { InstallPreview, PluginSummary } from "@peppy/generated/plugins";
import type { PluginSettingsRequest, PluginsApi } from "./PluginsSettings";
import { PluginSettingsSection, PluginsSettings } from "./PluginsSettings";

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
  ...overrides,
});

const notes = summary("com.example.notes");
const digest = summary("org.sample.digest", { name: "Weekly digest", version: "2.0.1", state: "stopped", stopReason: "timeout", description: undefined });
const contacts = summary("org.sample.contacts", { name: "Contact import", version: "0.3.0", state: "needs_approval", description: undefined });
const quick = summary("org.sample.quickreplies", { name: "Quick replies", version: "0.9.0", state: "disabled", description: "Short answers." });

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
    ...overrides,
  } as PluginsApi;
}

const renderCard = (plugins: PluginsApi, props: { locked?: boolean; pluginRequest?: PluginSettingsRequest } = {}) => render(<PluginsSettings plugins={plugins} locked={props.locked ?? false} pluginRequest={props.pluginRequest} />);
/** Opens the Add plugin source menu and picks one source, as the person does. */
const chooseFrom = (source: "folder" | "zip") => {
  fireEvent.click(document.getElementById("plugins-add") as HTMLElement);
  fireEvent.click(document.getElementById(`plugins-add-${source}`) as HTMLElement);
};
const status = () => document.getElementById("plugins-status")?.textContent ?? "";
const dialogTitle = () => document.querySelector("dialog[open] h2")?.textContent ?? "";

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
    chooseFrom("folder");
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
    chooseFrom("folder");
    await waitFor(() => expect(status()).toBe("Table tools 1.0.0 is already added and unchanged."));
    expect(document.querySelector("dialog[open]")).toBeNull();
  });

  it("installs an update that adds no access directly", async () => {
    const plugins = fakePlugins({
      pick: vi.fn(async () => preview({ kind: "update", requiresApproval: false, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } })),
      install: vi.fn(async () => summary("com.example.notes", { version: "1.3.0" })),
    });
    renderCard(plugins);
    chooseFrom("folder");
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
    chooseFrom("folder");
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
    chooseFrom("folder");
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
    chooseFrom("folder");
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
    chooseFrom("folder");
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
    chooseFrom("folder");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(document.getElementById("plugin-install-reads")).toHaveTextContent("Images up to 1 MB in conversations it can read.");
    expect(document.getElementById("plugin-install-reads")).not.toHaveTextContent("5 MB");
  });

  it("uses the installed plugin's icon in update consent when the preview has none", async () => {
    const icon = "data:image/png;base64,iVBORw0KGgo=";
    const update = preview({ kind: "update", requiresApproval: true, manifest: { ...preview().manifest, id: "com.example.notes", name: "Conversation notes", version: "1.3.0" } });
    renderCard(fakePlugins({ plugins: [{ ...notes, iconDataUrl: icon }, digest, quick], pick: vi.fn(async () => update) }));
    chooseFrom("folder");
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(document.querySelector("#plugin-install-identity img")).toHaveAttribute("src", icon);
  });

  it("uses the sends notice when the plugin reads messages and can connect", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => preview({ manifest: { ...preview().manifest, origins: ["https://x.example"] } })) }));
    chooseFrom("folder");
    await waitFor(() => expect(document.getElementById("plugin-install-body")).toHaveAttribute("data-egress", "sends"));
    expect(document.getElementById("plugin-install-warning")).toHaveTextContent("This plugin can send what it reads to the internet");
  });

  it("closes consent without an alert when native approval is declined", async () => {
    const install = vi.fn(async () => Promise.reject(Object.assign(new Error("cancelled"), { code: "plugin-approval-declined" })));
    renderCard(fakePlugins({ pick: vi.fn(async () => preview()), install }));
    chooseFrom("folder");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(document.getElementById("plugin-install-consent")).not.toBeInTheDocument());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("offers Choose again after the preview expired", async () => {
    const pick = vi.fn(async () => preview());
    const install = vi.fn(async () => Promise.reject(Object.assign(new Error("expired"), { code: "plugin-preview-expired" })));
    renderCard(fakePlugins({ pick, install }));
    chooseFrom("folder");
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
    fireEvent.click(document.getElementById("plugin-install-check") as HTMLElement);
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    expect(await screen.findByText("This preview expired. Choose the plugin again.")).toHaveAttribute("role", "alert");
    fireEvent.click(document.getElementById("plugin-install-confirm") as HTMLElement);
    await waitFor(() => expect(pick).toHaveBeenCalledTimes(2));
  });

  it("shows host copy, not the raw bridge message, when the package is not a plugin", async () => {
    renderCard(fakePlugins({ pick: vi.fn(async () => Promise.reject(Object.assign(new Error("raw validator text"), { code: "plugin-invalid-package" }))) }));
    chooseFrom("folder");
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
    chooseFrom("folder");
    expect(await screen.findByText("A newer version of this plugin is already added. Peppy can't replace it with an older one.")).toHaveAttribute("id", "plugins-error");
  });

  it("explains an unverifiable plugin and offers Add again, which opens the source picker", async () => {
    renderCard(fakePlugins({ plugins: [contacts] }));
    expect(document.getElementById("plugin-status-org_sample_contacts")).toHaveTextContent("Peppy couldn't verify this plugin's files. Add it again to review its access.");
    fireEvent.click(document.getElementById("plugin-add-again-org_sample_contacts") as HTMLElement);
    expect(screen.getByRole("menuitem", { name: "Choose ZIP…" })).toBeInTheDocument();
    expect(document.getElementById("plugin-details-open-org_sample_contacts")).toBeInTheDocument();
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
    expect(screen.getByRole("menuitem", { name: "Choose folder…" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Choose ZIP…" })).toBeInTheDocument();
    fireEvent.click(document.getElementById("plugins-add-zip") as HTMLElement);
    await waitFor(() => expect(plugins.pick).toHaveBeenCalledWith("zip"));
    expect(plugins.pick).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(dialogTitle()).toBe("Add Table tools?"));
  });

  it("passes folder when Choose folder is picked", async () => {
    const plugins = fakePlugins();
    renderCard(plugins);
    chooseFrom("folder");
    await waitFor(() => expect(plugins.pick).toHaveBeenCalledWith("folder"));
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

  it("updates from a folder in details: the details modal closes and consent opens", async () => {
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
    fireEvent.click(document.getElementById("plugin-details-update-folder") as HTMLElement);
    await waitFor(() => expect(dialogTitle()).toBe("Update Conversation notes?"));
    expect(plugins.pick).toHaveBeenCalledWith("folder");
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
