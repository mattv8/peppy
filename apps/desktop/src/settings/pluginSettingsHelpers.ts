import type { KeyboardEvent, RefObject } from "react";
import { stopReasonText } from "@peppy/desktop-ui/plugin-ui";
import type { InstallPreview, PluginSummary } from "@peppy/generated/plugins";
import type { PluginPhoneRules, PluginPhoneRulesEntry } from "@peppy/desktop-ui/bridge-contracts";
import { bridge } from "../bridge/bridge";
import { handleMenuKeyDown } from "../shared/menuKeyboard";
import { linkRepoName } from "./PluginInstallConsent";
import { LOAD_FAILURE_COPY } from "./pluginDisplay";

export type DetailsState = { pluginId: string; mode: "view" | "remove"; fromFrame: boolean };

/** The picker source: a package folder or a ZIP file (ux.md §2.3). */
export type PackageSource = "folder" | "zip";

export type LinkSource = Extract<PluginSummary["source"], { kind: "link" }>;
export type Available = PluginSummary["updateAvailable"];

/** The link dialog's state; a new nonce remounts it, so each open starts clean. */
export type LinkDialogRequest = { url: string; focusContinue: boolean; nonce: number };

/** A preview that needs approval, with the element consent returns focus to. */
export type ConsentRequest = { preview: InstallPreview; opener: RefObject<HTMLElement | null>; fallback: RefObject<HTMLElement | null> };

export const PLUGIN_GUIDE_URL = "https://peppy.pro/docs/plugins";
export const ADD_ERROR_COPY = "Couldn't add this plugin. Try again.";
export const CHECK_ERROR_COPY = "Couldn't check for updates. Try again.";
/** The status line after a failed manual check; the alert under it carries the reason and the retry. */
const CHECK_FAILED_STATUS = "Couldn't check for updates.";
export const NEEDS_APPROVAL_COPY = "Peppy couldn't verify this plugin's files. Add it again to review its access.";

/** Opens a plugin link in the browser through the bridge. Hosts without the method simply do nothing. */
export const openExternal = (url: string): void => {
  void bridge.open_external_url?.(url)?.catch(() => undefined);
};

export const onOff = (enabled: boolean): string => (enabled ? "on" : "off");

export const focusById = (id: string): void => document.getElementById(id)?.focus();

/** A plugin that stopped, or failed to start, keeps its switch on and its row explains why. */
export const isStopped = (plugin: PluginSummary): boolean => plugin.state === "stopped" || plugin.state === "error";

export const stoppedReason = (plugin: PluginSummary): string => (plugin.state === "error" ? LOAD_FAILURE_COPY : stopReasonText(plugin.stopReason));

/** The saved check time as a short date, or undefined when the stored value isn't a date. */
const formatCheckTime = (value: string): string | undefined => {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? undefined : new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(date);
};

/** The Updates status line for a link plugin. A note from this modal (just updated) shows over the saved state. */
export function updateStatus(source: LinkSource, available: Available, checking: boolean, updating: boolean, note: string, checkFailed: boolean): string {
  if (checking) return "Checking for updates…";
  if (updating) return available ? `Getting version ${available.version}…` : "Getting the newest version…";
  if (checkFailed) return CHECK_FAILED_STATUS;
  if (note) return note;
  if (!source.checkUpdates) return "Update checks are off. Peppy won't tell you about new versions.";
  if (available) return `Version ${available.version} is available.`;
  if (source.lastCheckedAt) {
    const checked = formatCheckTime(source.lastCheckedAt);
    return checked ? `Up to date. Last checked ${checked}.` : "Up to date.";
  }
  return "Not checked yet.";
}

/**
 * Status after an approved install. A source-only change names where updates come from, and says it checks them only
 * when update checks are on after the change.
 */
export function installedCopy(preview: InstallPreview, summary: PluginSummary): string {
  if (preview.sourceChangeOnly && summary.source.kind === "link") {
    const repo = linkRepoName(summary.source.url);
    return summary.source.checkUpdates ? `Peppy now checks ${repo} for ${summary.name} updates.` : `${summary.name} now gets updates from ${repo}.`;
  }
  return preview.kind === "update" ? `${summary.name} updated to ${summary.version}.` : `${summary.name} added.`;
}

/** Copy for a preview that is already installed with the same source. */
export function sameCopy(preview: InstallPreview): string {
  const { name, version } = preview.manifest;
  return `${name} ${version} is already added and unchanged.`;
}

export const omitKey = <T,>(record: Readonly<Record<string, T>>, key: string): Record<string, T> =>
  Object.fromEntries(Object.entries(record).filter(([id]) => id !== key));

/** The phones that hold this computer's rule sets for one plugin. */
export const phonesOf = (rules: PluginPhoneRules[], pluginId: string): PluginPhoneRulesEntry[] => rules.find(entry => entry.pluginId === pluginId)?.phones ?? [];

/** Arrow keys move through the source menu, Home and End jump, Escape closes it and returns focus to Add plugin. */
export function onSourceMenuKeyDown(event: KeyboardEvent<HTMLDivElement>, close: () => void, trigger: RefObject<HTMLElement | null>) {
  handleMenuKeyDown(event, {
    onEscape: () => {
      event.preventDefault();
      close();
      trigger.current?.focus();
    },
  });
}
