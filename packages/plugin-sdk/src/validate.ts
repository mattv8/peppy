// Validators mirror .opencode/sessions/plugins-and-connectors/contracts-plugins.md (authoritative)
// and spec §4. Each returns human-readable issues; an empty array means valid.

const KIB = 1024;
const MIB = 1024 * KIB;

/** Limits shared by `check`, `pack` and the harness (spec §4 and contracts-plugins.md §8). */
export const LIMITS = {
  packedBytes: 20 * MIB,
  fileCount: 500,
  entriesScanned: 2000,
  unpackedBytes: 40 * MIB,
  fileBytes: 4 * MIB,
  iconBytes: 256 * KIB,
  /** Bytes of one entry name, including separators. */
  pathBytes: 1024,
  /** Bytes of one path component. */
  componentBytes: 255,
  sourceBytes: MIB,
  /** `media.read` output and `attach` bytes, decoded. */
  mediaBytes: MIB,
  /** Serialized `action` or `run` result. */
  actionBytes: MIB + 512 * KIB,
  /** Serialized `host_call` request. */
  hostRequestBytes: 512 * KIB,
  /** Serialized `host_call` response. */
  hostResponseBytes: MIB + 512 * KIB,
  fetchBodyBytes: 256 * KIB,
  fetchResponseBytes: MIB,
  storageValueBytes: 64 * KIB,
  treeNodes: 2000,
  treeDepth: 12,
  treeBytes: 256 * KIB,
  /** Labels and titles. */
  label: 120,
  /** Free text bodies. */
  text: 4000,
} as const;

const MANIFEST_KEYS = [
  "id",
  "name",
  "version",
  "apiVersion",
  "description",
  "author",
  "homepage",
  "main",
  "icon",
  "permissions",
  "origins",
  "contributes",
];
const REQUIRED_MANIFEST_KEYS = ["id", "name", "version", "apiVersion", "main", "permissions", "origins", "contributes"];
const CONTRIBUTION_KEYS = ["views", "conversationTabs", "messageActions", "composerActions", "settings"];
const PERMISSIONS: readonly string[] = [
  "conversations:list",
  "messages:read:open",
  "messages:read:all",
  "contacts:read",
  "media:read",
  "storage",
  "phone:rules",
  "phone:sends",
];
const ICON_NAMES: readonly string[] = [
  "puzzle",
  "inbox",
  "message-circle",
  "file-text",
  "languages",
  "sparkles",
  "bookmark",
  "star",
  "tag",
  "calendar",
  "clock",
  "search",
  "list",
  "bell",
  "user",
  "users",
  "phone",
  "link",
  "image",
  "notebook-pen",
];
const TONES: readonly string[] = ["neutral", "info", "success", "warning", "error"];
const GAPS: readonly string[] = ["none", "small", "medium", "large"];
const ROW_ALIGNS: readonly string[] = ["start", "center", "end", "between"];
const COLUMN_ALIGNS: readonly string[] = ["start", "end"];
const BUTTON_VARIANTS: readonly string[] = ["primary", "secondary", "danger"];
const NOTICE_TONES: readonly string[] = ["info", "warning", "error"];
const ATTACH_MEDIA_TYPES: readonly string[] = ["image/png", "image/jpeg", "image/webp"];
const IMAGE_SOURCES: readonly string[] = [".png", ".jpg", ".jpeg", ".webp"];

const PLUGIN_ID = /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$/;
const CONTRIBUTION_ID = /^[a-z][a-z0-9-]{0,31}$/;
const NODE_ID = /^[A-Za-z0-9_-]{1,64}$/;
const SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$/;
const MAX_SEMVER_NUMBER = 18446744073709551615n;
const ORIGIN = /^https:\/\/([a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*)(:[1-9][0-9]{0,4})?$/;
const BASE64 = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/;
const WINDOWS_RESERVED = /^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$/i;
/** Characters Windows forbids in names. Separators and control characters are checked separately. */
const FORBIDDEN_NAME_CHARACTERS = /[:<>"|?*]/;

/** Control characters other than tab and newline. */
const CONTROL = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/;
/** Control characters, including tab and newline. */
const CONTROL_WITH_BREAKS = /[\u0000-\u001f\u007f-\u009f]/;

interface StringRule {
  readonly min?: number;
  readonly max: number;
  /** `text` bodies may contain newlines and tabs. */
  readonly lineBreaks?: boolean;
  readonly pattern?: RegExp;
  readonly patternMessage?: string;
}

class Report {
  readonly issues: string[] = [];

  add(path: string, message: string): void {
    this.issues.push(`${path}: ${message}`);
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function isOneOf(list: readonly string[], value: unknown): value is string {
  return typeof value === "string" && list.includes(value);
}

function checkKeys(report: Report, value: Record<string, unknown>, allowed: readonly string[], path: string): void {
  for (const key of Object.keys(value)) {
    if (!allowed.includes(key)) {
      report.add(`${path}.${key}`, "is not a known field");
    }
  }
}

function checkString(report: Report, value: unknown, path: string, rule: StringRule): value is string {
  if (typeof value !== "string") {
    report.add(path, "must be a string");
    return false;
  }
  const length = [...value].length;
  const min = rule.min ?? 0;
  if (length < min || length > rule.max) {
    report.add(path, `must be ${min} to ${rule.max} characters`);
    return false;
  }
  if ((rule.lineBreaks ? CONTROL : CONTROL_WITH_BREAKS).test(value)) {
    report.add(path, "must not contain control characters");
    return false;
  }
  if (rule.pattern && !rule.pattern.test(value)) {
    report.add(path, rule.patternMessage ?? "has an invalid format");
    return false;
  }
  return true;
}

function checkOptionalString(report: Report, value: unknown, path: string, rule: StringRule): void {
  if (value !== undefined) {
    checkString(report, value, path, rule);
  }
}

function checkOptionalEnum(report: Report, value: unknown, list: readonly string[], path: string): void {
  if (value !== undefined && !isOneOf(list, value)) {
    report.add(path, `must be one of ${list.join(", ")}`);
  }
}

function checkOptionalBoolean(report: Report, value: unknown, path: string): void {
  if (value !== undefined && typeof value !== "boolean") {
    report.add(path, "must be true or false");
  }
}

function checkOptionalInteger(report: Report, value: unknown, path: string, min: number, max: number): void {
  if (value !== undefined && (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max)) {
    report.add(path, `must be an integer from ${min} to ${max}`);
  }
}

function checkArray(report: Report, value: unknown, path: string, min: number, max: number): unknown[] | undefined {
  if (!Array.isArray(value)) {
    report.add(path, "must be an array");
    return undefined;
  }
  if (value.length < min || value.length > max) {
    report.add(path, `must have ${min} to ${max} entries`);
  }
  return value;
}

export function hasImageExtension(path: string): boolean {
  return hasExactImageExtension(path.toLowerCase());
}

function hasExactImageExtension(path: string): boolean {
  return IMAGE_SOURCES.some((extension) => path.endsWith(extension));
}

function isSemver(value: string): boolean {
  const match = SEMVER.exec(value);
  if (!match || match.slice(1, 4).some((part) => BigInt(part) > MAX_SEMVER_NUMBER)) return false;
  return !match[4] || match[4].slice(1).split(".").every((part) => !/^0\d+$/.test(part));
}

export type ImageMime = "image/png" | "image/jpeg" | "image/webp";

/** The MIME type of PNG, JPEG or WebP bytes, judged by their magic numbers. Mirrors `image_mime` in crates/plugin-package. */
export function imageMime(bytes: Uint8Array): ImageMime | undefined {
  const startsWith = (signature: readonly number[], offset = 0): boolean =>
    signature.every((byte, index) => bytes[offset + index] === byte);
  const bytesOf = (text: string): number[] => [...text].map((char) => char.charCodeAt(0));
  if (startsWith([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) {
    return "image/png";
  }
  if (startsWith([0xff, 0xd8, 0xff])) {
    return "image/jpeg";
  }
  if (startsWith(bytesOf("RIFF")) && startsWith(bytesOf("WEBP"), 8)) {
    return "image/webp";
  }
  return undefined;
}

/** The host of an origin, or undefined when the URL parser refuses it (for example a port above 65535). */
function originHostname(origin: string): string | undefined {
  try {
    return new URL(origin).hostname;
  } catch {
    return undefined;
  }
}

function isHttpsUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return url.protocol === "https:" && url.username === "" && url.password === "";
  } catch {
    return false;
  }
}

/**
 * Checks a package-relative path. Returns the reason it is invalid, or undefined.
 * Mirrors the archive rules: no traversal, absolute paths, backslashes, control characters,
 * non-NFC names or Windows reserved names.
 */
export function checkRelativePath(path: string): string | undefined {
  if (path.length === 0) {
    return "must not be empty";
  }
  if (path.startsWith("/") || /^[A-Za-z]:/.test(path)) {
    return "must be relative";
  }
  if (Buffer.byteLength(path, "utf8") > LIMITS.pathBytes) {
    return "is longer than 1,024 bytes";
  }
  if (path.includes("\\")) {
    return "must use / separators";
  }
  if (CONTROL_WITH_BREAKS.test(path)) {
    return "must not contain control characters";
  }
  if (FORBIDDEN_NAME_CHARACTERS.test(path)) {
    return 'must not contain any of : < > " | ? *';
  }
  if (path.normalize("NFC") !== path) {
    return "must be NFC-normalized";
  }
  for (const segment of path.split("/")) {
    if (segment === "" || segment === "." || segment === "..") {
      return 'must not contain empty, "." or ".." segments';
    }
    if (Buffer.byteLength(segment, "utf8") > LIMITS.componentBytes) {
      return "has a path component that is longer than 255 bytes";
    }
    if (segment.endsWith(".") || segment.endsWith(" ")) {
      return "names must not end with a dot or space";
    }
    if (WINDOWS_RESERVED.test(segment.split(".")[0] ?? "")) {
      return "uses a reserved Windows name";
    }
  }
  return undefined;
}

/** Validates `peppy-plugin.json` against the manifest rules. */
export function validateManifest(value: unknown): string[] {
  const report = new Report();
  if (!isRecord(value)) {
    report.add("manifest", "must be a JSON object");
    return report.issues;
  }
  checkKeys(report, value, MANIFEST_KEYS, "manifest");
  for (const key of REQUIRED_MANIFEST_KEYS) {
    if (value[key] === undefined) {
      report.add(`manifest.${key}`, "is required");
    }
  }

  checkString(report, value.id, "manifest.id", { min: 3, max: 100, pattern: PLUGIN_ID, patternMessage: "must be reverse-DNS with at least two labels" });
  checkString(report, value.name, "manifest.name", { min: 1, max: 48 });
  if (checkString(report, value.version, "manifest.version", { min: 1, max: LIMITS.text }) && !isSemver(value.version)) {
    report.add("manifest.version", "must be semver without build metadata");
  }
  if (value.apiVersion !== undefined && value.apiVersion !== 1) {
    report.add("manifest.apiVersion", "must be 1");
  }
  checkOptionalString(report, value.description, "manifest.description", { max: 280 });
  checkOptionalString(report, value.author, "manifest.author", { max: 80 });
  if (value.homepage !== undefined && checkString(report, value.homepage, "manifest.homepage", { max: 200 }) && !isHttpsUrl(value.homepage)) {
    report.add("manifest.homepage", "must be an https URL");
  }
  if (value.main !== undefined && checkString(report, value.main, "manifest.main", { max: 256 })) {
    const reason = checkRelativePath(value.main);
    if (reason) {
      report.add("manifest.main", reason);
    } else if (!value.main.endsWith(".js")) {
      report.add("manifest.main", "must name a .js file");
    }
  }
  if (value.icon !== undefined && checkString(report, value.icon, "manifest.icon", { max: 256 })) {
    const reason = checkRelativePath(value.icon);
    if (reason) {
      report.add("manifest.icon", reason);
    } else if (!hasExactImageExtension(value.icon)) {
      report.add("manifest.icon", "must be a .png, .jpg, .jpeg or .webp file");
    }
  }

  const permissions = checkArray(report, value.permissions, "manifest.permissions", 0, PERMISSIONS.length);
  permissions?.forEach((permission, index) => {
    const path = `manifest.permissions[${index}]`;
    if (!isOneOf(PERMISSIONS, permission)) {
      report.add(path, `must be one of ${PERMISSIONS.join(", ")}`);
    } else if (permissions.indexOf(permission) !== index) {
      report.add(path, "must be unique");
    }
  });
  if (permissions?.includes("phone:sends") && !permissions.includes("phone:rules")) {
    report.add("manifest.permissions", "phone:sends requires phone:rules");
  }

  const origins = checkArray(report, value.origins, "manifest.origins", 0, 8);
  origins?.forEach((origin, index) => {
    const path = `manifest.origins[${index}]`;
    if (!checkString(report, origin, path, { max: 200, pattern: ORIGIN, patternMessage: "must be https://host or https://host:port, lowercase, with no path" })) {
      return;
    }
    const host = originHostname(origin);
    if (host === undefined) {
      report.add(path, "must have a port from 1 to 65535");
    } else if (/^[0-9.]+$/.test(host) || host.startsWith("[")) {
      report.add(path, "must not be an IP address");
    }
  });

  validateContributions(report, value.contributes, "manifest.contributes");
  return report.issues;
}

function validateContributions(report: Report, value: unknown, path: string): void {
  if (!isRecord(value)) {
    if (value !== undefined) {
      report.add(path, "must be an object");
    }
    return;
  }
  checkKeys(report, value, CONTRIBUTION_KEYS, path);

  let total = 0;
  for (const category of ["views", "conversationTabs", "messageActions", "composerActions"] as const) {
    const entries = value[category];
    if (entries === undefined) {
      continue;
    }
    const max = { views: 3, conversationTabs: 3, messageActions: 5, composerActions: 5 }[category];
    const titleMax = { views: 32, conversationTabs: 24, messageActions: 40, composerActions: 40 }[category];
    const list = checkArray(report, entries, `${path}.${category}`, 0, max);
    total += list?.length ?? 0;
    const ids = new Set<string>();
    list?.forEach((entry, index) => {
      const entryPath = `${path}.${category}[${index}]`;
      if (!isRecord(entry)) {
        report.add(entryPath, "must be an object");
        return;
      }
      checkKeys(report, entry, category === "conversationTabs" ? ["id", "title", "networks"] : ["id", "title", "icon"], entryPath);
      if (checkString(report, entry.id, `${entryPath}.id`, { min: 1, max: 32, pattern: CONTRIBUTION_ID, patternMessage: "must match ^[a-z][a-z0-9-]{0,31}$" })) {
        if (ids.has(entry.id)) {
          report.add(`${entryPath}.id`, "must be unique within its category");
        }
        ids.add(entry.id);
      }
      checkString(report, entry.title, `${entryPath}.title`, { min: 1, max: titleMax });
      if (category === "conversationTabs" && entry.networks !== undefined) {
        const networks = checkArray(report, entry.networks, `${entryPath}.networks`, 1, 8);
        const seen = new Set<string>();
        networks?.forEach((network, index) => {
          const networkPath = `${entryPath}.networks[${index}]`;
          if (checkString(report, network, networkPath, { min: 1, max: 32, pattern: CONTRIBUTION_ID })) {
            if (seen.has(network)) report.add(networkPath, "must be unique");
            seen.add(network);
          }
        });
      }
      if (entry.icon !== undefined && !isOneOf(ICON_NAMES, entry.icon)) {
        report.add(`${entryPath}.icon`, "is not a known icon");
      }
    });
  }

  if (value.settings !== undefined) {
    total += 1;
    if (!isRecord(value.settings)) {
      report.add(`${path}.settings`, "must be an object");
    } else {
      checkKeys(report, value.settings, ["title"], `${path}.settings`);
      checkString(report, value.settings.title, `${path}.settings.title`, { min: 1, max: 48 });
    }
  }

  if (total === 0) {
    report.add(path, "must declare at least one contribution");
  }
}

interface TreeState {
  nodes: number;
  nodeIds: Map<string, string>;
  actions: { id: string; list: string; path: string }[];
}

/** Validates a UiTree against the node schema and the limits in contracts-plugins.md §2. */
export function validateUiTree(value: unknown): string[] {
  const report = new Report();
  if (!isRecord(value)) {
    report.add("tree", "must be an object");
    return report.issues;
  }
  checkKeys(report, value, ["version", "root"], "tree");
  if (value.version !== 1) {
    report.add("tree.version", "must be 1");
  }
  const state: TreeState = { nodes: 0, nodeIds: new Map(), actions: [] };
  checkNode(report, value.root, "tree.root", 1, state, false);

  for (const action of state.actions) {
    const owner = state.nodeIds.get(action.id);
    if (owner !== undefined) {
      report.add(action.path, `actionId must not equal the id of ${owner}`);
    }
  }
  const listOwner = new Map<string, string>();
  for (const action of state.actions) {
    const previous = listOwner.get(action.id);
    if (previous !== undefined && previous !== action.list) {
      report.add(action.path, "actionId must not be shared by two different lists");
    }
    listOwner.set(action.id, action.list);
  }

  const serialized = JSON.stringify(value);
  if (serialized !== undefined && Buffer.byteLength(serialized, "utf8") > LIMITS.treeBytes) {
    report.add("tree", "serialized size exceeds 256 KiB");
  }
  return report.issues;
}

function checkNodeId(report: Report, value: unknown, path: string, state: TreeState): void {
  if (!checkString(report, value, path, { min: 1, max: 64, pattern: NODE_ID, patternMessage: "must match ^[A-Za-z0-9_-]{1,64}$" })) {
    return;
  }
  const id = value;
  const owner = state.nodeIds.get(id);
  if (owner !== undefined) {
    report.add(path, `duplicates the id at ${owner}`);
  } else {
    state.nodeIds.set(id, path);
  }
}

function checkChildren(report: Report, value: unknown, path: string, depth: number, state: TreeState, inForm: boolean): void {
  const children = checkArray(report, value, `${path}.children`, 0, LIMITS.treeNodes);
  children?.forEach((child, index) => {
    checkNode(report, child, `${path}.children[${index}]`, depth + 1, state, inForm);
  });
}

function checkBadge(report: Report, value: unknown, path: string): void {
  if (!isRecord(value)) {
    report.add(path, "must be an object");
    return;
  }
  checkKeys(report, value, ["text", "tone"], path);
  checkString(report, value.text, `${path}.text`, { min: 1, max: 40 });
  checkOptionalEnum(report, value.tone, TONES, `${path}.tone`);
}

function checkListItem(report: Report, value: unknown, path: string, state: TreeState, listPath: string): void {
  if (!isRecord(value)) {
    report.add(path, "must be an object");
    return;
  }
  checkKeys(report, value, ["id", "title", "subtitle", "trailing", "badge", "actionId"], path);
  checkString(report, value.id, `${path}.id`, { min: 1, max: 64 });
  checkString(report, value.title, `${path}.title`, { min: 1, max: LIMITS.label });
  checkOptionalString(report, value.subtitle, `${path}.subtitle`, { max: LIMITS.text });
  checkOptionalString(report, value.trailing, `${path}.trailing`, { max: 40 });
  if (value.badge !== undefined) {
    checkBadge(report, value.badge, `${path}.badge`);
  }
  if (value.actionId !== undefined && checkString(report, value.actionId, `${path}.actionId`, { min: 1, max: 64, pattern: NODE_ID })) {
    state.actions.push({ id: value.actionId, list: listPath, path: `${path}.actionId` });
  }
}

function checkTable(report: Report, node: Record<string, unknown>, path: string): void {
  const columns = checkArray(report, node.columns, `${path}.columns`, 1, 12);
  const columnIds = new Set<string>();
  columns?.forEach((column, index) => {
    const columnPath = `${path}.columns[${index}]`;
    if (!isRecord(column)) {
      report.add(columnPath, "must be an object");
      return;
    }
    checkKeys(report, column, ["id", "label", "align"], columnPath);
    if (checkString(report, column.id, `${columnPath}.id`, { min: 1, max: 32 })) {
      if (columnIds.has(column.id)) {
        report.add(`${columnPath}.id`, "must be unique");
      }
      columnIds.add(column.id);
    }
    checkString(report, column.label, `${columnPath}.label`, { min: 1, max: LIMITS.label });
    checkOptionalEnum(report, column.align, COLUMN_ALIGNS, `${columnPath}.align`);
  });

  const rows = checkArray(report, node.rows, `${path}.rows`, 0, 500);
  const rowIds = new Set<string>();
  rows?.forEach((row, index) => {
    const rowPath = `${path}.rows[${index}]`;
    if (!isRecord(row)) {
      report.add(rowPath, "must be an object");
      return;
    }
    checkKeys(report, row, ["id", "cells"], rowPath);
    if (checkString(report, row.id, `${rowPath}.id`, { min: 1, max: 64 })) {
      if (rowIds.has(row.id)) {
        report.add(`${rowPath}.id`, "must be unique");
      }
      rowIds.add(row.id);
    }
    if (!isRecord(row.cells)) {
      report.add(`${rowPath}.cells`, "must be an object");
      return;
    }
    for (const [key, cell] of Object.entries(row.cells)) {
      if (!columnIds.has(key)) {
        report.add(`${rowPath}.cells.${key}`, "is not a declared column id");
      }
      checkString(report, cell, `${rowPath}.cells.${key}`, { max: LIMITS.text });
    }
  });
}

function checkKeyValueItems(report: Report, node: Record<string, unknown>, path: string): void {
  const items = checkArray(report, node.items, `${path}.items`, 0, 100);
  items?.forEach((item, index) => {
    const itemPath = `${path}.items[${index}]`;
    if (!isRecord(item)) {
      report.add(itemPath, "must be an object");
      return;
    }
    checkKeys(report, item, ["label", "value"], itemPath);
    checkString(report, item.label, `${itemPath}.label`, { min: 1, max: LIMITS.label });
    checkString(report, item.value, `${itemPath}.value`, { max: LIMITS.text });
  });
}

function checkSelectNode(report: Report, node: Record<string, unknown>, path: string, state: TreeState): void {
  checkKeys(report, node, ["type", "id", "label", "options", "value"], path);
  checkNodeId(report, node.id, `${path}.id`, state);
  checkString(report, node.label, `${path}.label`, { min: 1, max: LIMITS.label });
  const options = checkArray(report, node.options, `${path}.options`, 1, 100);
  const values = new Set<string>();
  options?.forEach((option, index) => {
    const optionPath = `${path}.options[${index}]`;
    if (!isRecord(option)) {
      report.add(optionPath, "must be an object");
      return;
    }
    checkKeys(report, option, ["value", "label"], optionPath);
    if (checkString(report, option.value, `${optionPath}.value`, { max: 120 })) {
      if (values.has(option.value)) {
        report.add(`${optionPath}.value`, "must be unique within the select");
      }
      values.add(option.value);
    }
    checkString(report, option.label, `${optionPath}.label`, { min: 1, max: LIMITS.label });
  });
  if (node.value !== undefined && checkString(report, node.value, `${path}.value`, { max: 120 }) && !values.has(node.value)) {
    report.add(`${path}.value`, "must equal one of the option values");
  }
}

function checkImageNode(report: Report, node: Record<string, unknown>, path: string): void {
  checkKeys(report, node, ["type", "src", "alt", "width", "height"], path);
  if (checkString(report, node.src, `${path}.src`, { min: 1, max: 256 })) {
    const reason = checkRelativePath(node.src);
    if (reason) {
      report.add(`${path}.src`, reason);
    } else if (!hasImageExtension(node.src)) {
      report.add(`${path}.src`, "must be a .png, .jpg, .jpeg or .webp file in the package");
    }
  }
  checkString(report, node.alt, `${path}.alt`, { max: 280 });
  checkOptionalInteger(report, node.width, `${path}.width`, 1, 640);
  checkOptionalInteger(report, node.height, `${path}.height`, 1, 640);
}

function checkNode(report: Report, node: unknown, path: string, depth: number, state: TreeState, inForm: boolean): void {
  state.nodes += 1;
  if (state.nodes === LIMITS.treeNodes + 1) {
    report.add("tree", "exceeds 2,000 nodes");
  }
  if (depth > LIMITS.treeDepth) {
    report.add(path, "exceeds depth 12");
    return;
  }
  if (!isRecord(node)) {
    report.add(path, "must be an object");
    return;
  }

  checkNodeContent(report, node, path, depth, state, inForm);
}

function checkNodeContent(report: Report, node: Record<string, unknown>, path: string, depth: number, state: TreeState, inForm: boolean): void {
  switch (node.type) {
    case "stack":
      checkKeys(report, node, ["type", "gap", "children"], path);
      checkOptionalEnum(report, node.gap, GAPS, `${path}.gap`);
      checkChildren(report, node.children, path, depth, state, inForm);
      return;
    case "row":
      checkKeys(report, node, ["type", "gap", "align", "wrap", "children"], path);
      checkOptionalEnum(report, node.gap, GAPS, `${path}.gap`);
      checkOptionalEnum(report, node.align, ROW_ALIGNS, `${path}.align`);
      checkOptionalBoolean(report, node.wrap, `${path}.wrap`);
      checkChildren(report, node.children, path, depth, state, inForm);
      return;
    case "heading":
      checkKeys(report, node, ["type", "level", "text"], path);
      if (node.level !== 2 && node.level !== 3) {
        report.add(`${path}.level`, "must be 2 or 3");
      }
      checkString(report, node.text, `${path}.text`, { min: 1, max: LIMITS.text });
      return;
    case "text":
      checkKeys(report, node, ["type", "text", "tone", "muted", "monospace"], path);
      checkString(report, node.text, `${path}.text`, { max: LIMITS.text, lineBreaks: true });
      checkOptionalEnum(report, node.tone, TONES, `${path}.tone`);
      checkOptionalBoolean(report, node.muted, `${path}.muted`);
      checkOptionalBoolean(report, node.monospace, `${path}.monospace`);
      return;
    case "list": {
      checkKeys(report, node, ["type", "items"], path);
      const items = checkArray(report, node.items, `${path}.items`, 0, 500);
      items?.forEach((item, index) => checkListItem(report, item, `${path}.items[${index}]`, state, path));
      return;
    }
    case "table":
      checkKeys(report, node, ["type", "columns", "rows"], path);
      checkTable(report, node, path);
      return;
    case "keyValue": {
      checkKeys(report, node, ["type", "items"], path);
      checkKeyValueItems(report, node, path);
      return;
    }
    case "badge":
      checkKeys(report, node, ["type", "text", "tone"], path);
      checkString(report, node.text, `${path}.text`, { min: 1, max: 40 });
      checkOptionalEnum(report, node.tone, TONES, `${path}.tone`);
      return;
    default:
      checkInteractiveNode(report, node, path, depth, state, inForm);
  }
}

function checkInteractiveNode(report: Report, node: Record<string, unknown>, path: string, depth: number, state: TreeState, inForm: boolean): void {
  switch (node.type) {
    case "button":
      checkKeys(report, node, ["type", "id", "label", "variant", "disabled"], path);
      checkNodeId(report, node.id, `${path}.id`, state);
      checkString(report, node.label, `${path}.label`, { min: 1, max: 40 });
      checkOptionalEnum(report, node.variant, BUTTON_VARIANTS, `${path}.variant`);
      checkOptionalBoolean(report, node.disabled, `${path}.disabled`);
      return;
    case "link":
      checkKeys(report, node, ["type", "url", "label"], path);
      if (checkString(report, node.url, `${path}.url`, { min: 1, max: 2048 }) && !isHttpsUrl(node.url)) {
        report.add(`${path}.url`, "must be an https URL");
      }
      checkString(report, node.label, `${path}.label`, { min: 1, max: LIMITS.label });
      return;
    case "textInput":
      checkKeys(report, node, ["type", "id", "label", "value", "placeholder", "multiline", "maxLength"], path);
      checkNodeId(report, node.id, `${path}.id`, state);
      checkString(report, node.label, `${path}.label`, { min: 1, max: LIMITS.label });
      checkOptionalString(report, node.value, `${path}.value`, { max: 10000, lineBreaks: true });
      checkOptionalString(report, node.placeholder, `${path}.placeholder`, { max: 120 });
      checkOptionalBoolean(report, node.multiline, `${path}.multiline`);
      checkOptionalInteger(report, node.maxLength, `${path}.maxLength`, 1, 10000);
      return;
    case "select": {
      checkSelectNode(report, node, path, state);
      return;
    }
    case "switch":
      checkKeys(report, node, ["type", "id", "label", "checked", "description"], path);
      checkNodeId(report, node.id, `${path}.id`, state);
      checkString(report, node.label, `${path}.label`, { min: 1, max: LIMITS.label });
      if (typeof node.checked !== "boolean") {
        report.add(`${path}.checked`, "must be true or false");
      }
      checkOptionalString(report, node.description, `${path}.description`, { max: 280 });
      return;
    default:
      checkContainerOrDisplayNode(report, node, path, depth, state, inForm);
  }
}

function checkContainerOrDisplayNode(report: Report, node: Record<string, unknown>, path: string, depth: number, state: TreeState, inForm: boolean): void {
  switch (node.type) {
    case "form":
      checkKeys(report, node, ["type", "id", "submitLabel", "children"], path);
      if (inForm) {
        report.add(path, "a form must not be nested inside another form");
      }
      checkNodeId(report, node.id, `${path}.id`, state);
      checkString(report, node.submitLabel, `${path}.submitLabel`, { min: 1, max: 40 });
      checkChildren(report, node.children, path, depth, state, true);
      return;
    case "divider":
      checkKeys(report, node, ["type"], path);
      return;
    case "empty":
      checkKeys(report, node, ["type", "title", "text"], path);
      checkString(report, node.title, `${path}.title`, { min: 1, max: LIMITS.label });
      checkOptionalString(report, node.text, `${path}.text`, { max: LIMITS.text, lineBreaks: true });
      return;
    case "image":
      checkImageNode(report, node, path);
      return;
    default:
      report.add(`${path}.type`, "is not a known node type");
  }
}

/** Validates an ActionResult returned by an `action` or `run` handler. */
export function validateActionResult(value: unknown): string[] {
  const report = new Report();
  if (!isRecord(value)) {
    report.add("result", "must be an object");
    return report.issues;
  }
  const serialized = JSON.stringify(value);
  if (serialized !== undefined && Buffer.byteLength(serialized, "utf8") > LIMITS.actionBytes) {
    report.add("result", "serialized size exceeds 1.5 MiB");
  }
  switch (value.kind) {
    case "none":
      checkKeys(report, value, ["kind"], "result");
      break;
    case "render":
      checkKeys(report, value, ["kind", "tree"], "result");
      report.issues.push(...validateUiTree(value.tree));
      break;
    case "insert":
      checkKeys(report, value, ["kind", "text"], "result");
      checkString(report, value.text, "result.text", { max: LIMITS.text, lineBreaks: true });
      break;
    case "attach": {
      checkKeys(report, value, ["kind", "name", "mediaType", "bytesBase64"], "result");
      checkString(report, value.name, "result.name", { min: 1, max: 255, pattern: /^[^/\\]+$/, patternMessage: "must be a file name, not a path" });
      if (typeof value.name === "string" && (Buffer.byteLength(value.name, "utf8") > 255 || value.name === "." || value.name === "..")) {
        report.add("result.name", "must be a plain basename of at most 255 bytes");
      }
      if (!isOneOf(ATTACH_MEDIA_TYPES, value.mediaType)) report.add("result.mediaType", "must be a supported media type");
      const maxEncoded = Math.ceil(LIMITS.mediaBytes / 3) * 4;
      if (checkString(report, value.bytesBase64, "result.bytesBase64", { max: maxEncoded, pattern: BASE64, patternMessage: "must be base64" })) {
        if (Buffer.from(value.bytesBase64, "base64").length > LIMITS.mediaBytes) {
          report.add("result.bytesBase64", "decodes to more than 1 MiB");
        }
      }
      break;
    }
    case "notice":
      checkKeys(report, value, ["kind", "tone", "text"], "result");
      if (!isOneOf(NOTICE_TONES, value.tone)) report.add("result.tone", "must be a supported tone");
      checkString(report, value.text, "result.text", { min: 1, max: 280 });
      break;
    case "copy":
      checkKeys(report, value, ["kind", "text"], "result");
      checkString(report, value.text, "result.text", { max: LIMITS.text, lineBreaks: true });
      break;
    case "open":
      checkKeys(report, value, ["kind", "conversationId"], "result");
      if (typeof value.conversationId !== "string" || value.conversationId.length === 0 || Buffer.byteLength(value.conversationId, "utf8") > 255) {
        report.add("result.conversationId", "must be a nonempty string of at most 255 bytes");
      }
      break;
    default:
      report.add("result.kind", "is not a known result kind");
  }
  return report.issues;
}
