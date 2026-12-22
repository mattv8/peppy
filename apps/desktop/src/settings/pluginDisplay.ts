import type { ComponentType } from "react";
import { Archive, Database, Globe, Image as ImageIcon, List, MessageSquare, MessageSquareText, Settings, Timer, Users, errorCode } from "@peppy/desktop-ui";
import { pluginIcon } from "@peppy/desktop-ui/plugin-ui";
import type { Contributions, Permission, PermissionDelta } from "@peppy/generated/plugins";
import { networkNamesText } from "../connectors/connectorDisplay";

export type GrantIcon = ComponentType<{ size?: number; strokeWidth?: number; "aria-hidden"?: boolean }>;

/** One line in a consent or details list. `isNew` is set only when an update adds it. */
export type GrantRow = { key: string; icon: GrantIcon; title: string; detail?: string; isNew: boolean; origin?: true };

export type GrantSource = { permissions: Permission[]; origins: string[]; contributes: Contributions };

export type Egress = "sends" | "connects" | "local" | "phone" | "none";

/** Copy for a plugin that is stopped without a runtime reason, or that failed to load. */
export const LOAD_FAILURE_COPY = "It couldn't start.";

const PICK_ERROR_COPY: Record<string, string> = {
  "plugin-invalid-package": "This isn't a Peppy plugin. Choose a folder or ZIP file with a peppy-plugin.json file in it.",
  "plugin-invalid-package:link": "This release isn't a Peppy plugin. It has no peppy-plugin.json file.",
  "plugin-limit": "This plugin is too large. A plugin ZIP can be up to 128 MB, and the files Peppy uses up to 40 MB, with up to 500 files.",
  "plugin-preview-expired": "This preview expired. Choose the plugin again.",
  "plugin-downgrade": "A newer version of this plugin is already added. Peppy can't replace it with an older one.",
  "plugin-link-invalid": "This isn't a plugin link. Use https://github.com/owner/repo#plugin.",
  "plugin-repo-not-found": "Peppy couldn't find this repository. Check the link, and that the repository is public.",
  "plugin-release-not-found": "This repository has no release of this plugin. Check the name after #.",
  "plugin-release-asset-missing": "The newest release doesn't include the plugin's ZIP file. Ask the plugin's author to fix the release.",
  "plugin-release-signature-missing": "This release doesn't provide a usable plugin signature (.sig). Ask the plugin's author to fix the release.",
  "plugin-checksum-mismatch": "The download didn't match the checksum in the release, so Peppy didn't use it. Try again later, or tell the plugin's author.",
  "plugin-download-failed": "Couldn't reach GitHub. Check your connection and try again.",
  "plugin-rate-limited": "GitHub is limiting requests from this network. Try again in an hour.",
  "plugin-id-mismatch": "The newest release is a different plugin, so Peppy kept the version you have. Tell the plugin's author.",
  "plugin-version-mismatch": "The newest release's version doesn't match its tag, so Peppy kept the version you have. Tell the plugin's author.",
  locked: "Unlock Peppy to add plugins.",
  "app-locked": "Unlock Peppy to add plugins.",
};

/**
 * Host copy for a bridge error. Raw messages from the bridge are never shown.
 * With `context: "link"`, a `<code>:link` variant wins over the plain code when one exists.
 */
export function pluginErrorText(error: unknown, fallback: string, context?: "link"): string {
  const code = errorCode(error);
  if (code === undefined) return fallback;
  const linkKey = `${code}:link`;
  if (context === "link" && Object.hasOwn(PICK_ERROR_COPY, linkKey)) return PICK_ERROR_COPY[linkKey];
  return Object.hasOwn(PICK_ERROR_COPY, code) ? PICK_ERROR_COPY[code] : fallback;
}

const READ_ROWS: Record<string, { icon: GrantIcon; title: string; detail: string }> = {
  "conversations:list": { icon: List, title: "Your conversation list", detail: "Names, unread counts and when each was last active. Not message text." },
  "messages:read:open": { icon: MessageSquareText, title: "The conversation you have open", detail: "Only while one of its views is showing for that conversation." },
  "messages:read:all": { icon: MessageSquareText, title: "All your messages", detail: "Every conversation, including older messages." },
  "contacts:read": { icon: Users, title: "Your contacts", detail: "Names and phone numbers from your synced contact books." },
  "media:read": { icon: ImageIcon, title: "Photos in your messages", detail: "Images up to 1 MB in conversations it can read." },
  storage: { icon: Database, title: "Its own saved data on this computer", detail: "Up to 5 MB, encrypted. Deleted when you remove the plugin." },
};

const READ_ORDER = ["conversations:list", "messages:read:open", "messages:read:all", "contacts:read", "media:read", "messageActions", "storage"] as const;

const NETWORK_LABELS = new Map([["whatsapp", "WhatsApp"], ["phone", "text"]]);

function conversationKinds(networks: string[]): string {
  return networkNamesText(networks.map(network => {
    const known = NETWORK_LABELS.get(network);
    if (known) return known;
    const readable = network.replace(/[-_]+/g, " ").trim();
    const name = readable.charAt(0).toUpperCase() + readable.slice(1);
    return /--|-$/.test(network) || [...NETWORK_LABELS.values()].some(label => label.toLowerCase() === name.toLowerCase()) ? `${name} (${network})` : name;
  }));
}

/** The phone permissions act on the phone, not on this computer. They render in their own group, rules then sends. */
const PHONE_PERMISSIONS = ["phone:rules", "phone:sends"] as const;

const PHONE_ROWS: Record<(typeof PHONE_PERMISSIONS)[number], { icon: GrantIcon; title: string; detail: string }> = {
  "phone:rules": { icon: Archive, title: "Organize texts you receive", detail: "Archive, pin or mark them as read, and see when that happened." },
  "phone:sends": { icon: Timer, title: "Hold or refuse texts you send", detail: "Hold them for up to 5 hours, or stop them so they're never sent." },
};

/** A permission that acts on the phone rather than on this computer. */
const isPhonePermission = (permission: string): boolean => (PHONE_PERMISSIONS as readonly string[]).includes(permission);

/** Reads for the egress notice: every read grant except saved data, plus any message action. Phone permissions act on the phone, not on this computer. */
const readsMessagesOrContacts = (source: GrantSource): boolean =>
  source.permissions.some(permission => permission !== "storage" && !isPhonePermission(permission)) || (source.contributes.messageActions?.length ?? 0) > 0;

/** Whether the plugin acts on texts on the phone. These aren't on-computer reads and don't connect to the internet. */
const actsOnPhone = (source: GrantSource): boolean => source.permissions.some(isPhonePermission);

export function egressLevel(source: GrantSource): Egress {
  const reads = readsMessagesOrContacts(source);
  const connects = source.origins.length > 0;
  if (reads && connects) return "sends";
  if (connects) return "connects";
  if (reads) return "local";
  return actsOnPhone(source) ? "phone" : "none";
}

/** The rows for "It can read", "It can connect to" and "It adds", in the order of ux.md §3.3. */
export function grantLists(source: GrantSource, added?: PermissionDelta): { reads: GrantRow[]; origins: GrantRow[]; adds: GrantRow[]; phone: GrantRow[] } {
  const newPermission = (permission: string) => added?.permissions.includes(permission as Permission) ?? false;
  const reads: GrantRow[] = [];
  for (const key of READ_ORDER) {
    if (key === "messageActions") {
      const first = source.contributes.messageActions?.[0];
      if (first) reads.push({ key, icon: MessageSquare, title: `A message when you use ${first.title} on it`, detail: "Only that one message.", isNew: added?.contributions.includes("messageActions:" + first.id) ?? false });
    } else if (source.permissions.includes(key)) {
      const row = READ_ROWS[key];
      reads.push({ key, ...row, isNew: newPermission(key) });
    }
  }
  const origins = source.origins.map(origin => ({ key: origin, icon: Globe, title: origin, isNew: added?.origins.includes(origin) ?? false, origin: true as const }));
  const adds: GrantRow[] = [];
  const contributes = source.contributes;
  for (const tab of contributes.conversationTabs ?? []) adds.push({ key: `conversationTabs:${tab.id}`, icon: MessageSquare, title: `A tab in ${tab.networks ? conversationKinds(tab.networks) : "all"} conversations: ${tab.title}`, isNew: added?.contributions.some(key => key === `conversationTabs:${tab.id}` || key.startsWith(`conversationTabs:${tab.id}:networks:`)) ?? false });
  for (const action of contributes.messageActions ?? []) adds.push({ key: `messageActions:${action.id}`, icon: MessageSquare, title: `An action on messages: ${action.title}`, isNew: added?.contributions.includes(`messageActions:${action.id}`) ?? false });
  for (const action of contributes.composerActions ?? []) adds.push({ key: `composerActions:${action.id}`, icon: pluginIcon(action.icon), title: `A button in the message box: ${action.title}`, isNew: added?.contributions.includes(`composerActions:${action.id}`) ?? false });
  for (const view of contributes.views ?? []) adds.push({ key: `views:${view.id}`, icon: pluginIcon(view.icon), title: `A view in the navigation: ${view.title}`, isNew: added?.contributions.includes(`views:${view.id}`) ?? false });
  if (contributes.settings) adds.push({ key: "settings:settings", icon: Settings, title: "A section in Settings", isNew: added?.contributions.includes("settings:settings") ?? false });
  const phone: GrantRow[] = PHONE_PERMISSIONS
    .filter(permission => source.permissions.includes(permission))
    .map(permission => ({ key: permission, ...PHONE_ROWS[permission], isNew: newPermission(permission) }));
  return { reads, origins, adds, phone };
}

/** Plugin icons arrive as data URLs; anything else is not drawn (the Puzzle piece is used instead). */
export const pluginIconSrc = (value: string | undefined): string | undefined =>
  value !== undefined && /^data:image\/(?:png|jpeg|webp);base64,/.test(value) ? value : undefined;
