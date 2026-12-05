import type { UiTree } from "@peppy/generated/plugins";

/** Mirrors `crates/plugin-api` `validate_tree`: the webview never trusts a tree the native side already checked. */
export const MAX_TREE_NODES = 2000;
export const MAX_TREE_DEPTH = 12;
export const MAX_TREE_BYTES = 256 * 1024;
/** Serialized tree after native image rewrite (`contracts-plugins.md` §8). */
export const MAX_REWRITTEN_TREE_BYTES = 4 * 1024 * 1024;
/** Decoded size of one rewritten image (`contracts-plugins.md` §8). */
export const MAX_IMAGE_BYTES = 512 * 1024;
const MAX_STRING = 4000;
const NODE_ID = /^[A-Za-z0-9_-]{1,64}$/;
const CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f]/;
/** Body text allows `\n` and `\t` only. `\r` is rejected, as in `crates/plugin-api` `body_text`. */
const BODY_CONTROL_CHARS = /[\u0000-\u0008\u000b-\u000d\u000e-\u001f\u007f-\u009f]/;
const DATA_IMAGE_URL = /^data:image\/(?:png|jpeg|webp);base64,/;
const DATA_IMAGE_PAYLOAD = /^(?:png|jpeg|webp);base64,([A-Za-z0-9+/]*={0,2})$/;
const TONES = ["neutral", "info", "success", "warning", "error"];
const GAPS = ["none", "small", "medium", "large"];
const ROW_ALIGN = ["start", "center", "end", "between"];
const COLUMN_ALIGN = ["start", "end"];
const BUTTON_VARIANTS = ["primary", "secondary", "danger"];

/** Keys each object may carry. Anything else is rejected, as `deny_unknown_fields` does natively. */
const FIELDS = {
  tree: ["version", "root"],
  stack: ["type", "gap", "children"],
  row: ["type", "gap", "align", "wrap", "children"],
  heading: ["type", "level", "text"],
  text: ["type", "text", "tone", "muted", "monospace"],
  list: ["type", "items"],
  table: ["type", "columns", "rows"],
  keyValue: ["type", "items"],
  badge: ["type", "text", "tone"],
  button: ["type", "id", "label", "variant", "disabled"],
  link: ["type", "url", "label"],
  textInput: ["type", "id", "label", "value", "placeholder", "multiline", "maxLength"],
  select: ["type", "id", "label", "options", "value"],
  switch: ["type", "id", "label", "checked", "description"],
  form: ["type", "id", "submitLabel", "children"],
  divider: ["type"],
  empty: ["type", "title", "text"],
  image: ["type", "src", "alt", "width", "height"],
  listItem: ["id", "title", "subtitle", "trailing", "badge", "actionId"],
  listItemBadge: ["text", "tone"],
  tableColumn: ["id", "label", "align"],
  tableRow: ["id", "cells"],
  keyValueItem: ["label", "value"],
  selectOption: ["value", "label"],
} as const;

export type TreeCheck = { ok: true; tree: UiTree } | { ok: false; reason: string };

class InvalidTree extends Error {}

function ensure(condition: unknown, reason: string): asserts condition {
  if (!condition) throw new InvalidTree(reason);
}

const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

/** Rejects any own key outside `allowed`, so a plugin cannot smuggle fields past the renderer. */
function onlyFields(value: Record<string, unknown>, allowed: readonly string[]): void {
  ensure(Object.keys(value).every(key => allowed.includes(key)), "unknown field");
}

/** Decoded byte length of a `data:` image payload, or `undefined` when the payload is not base64. */
function decodedImageBytes(src: string): number | undefined {
  const match = DATA_IMAGE_PAYLOAD.exec(src.slice("data:image/".length));
  if (!match || match[1].length % 4 !== 0) return undefined;
  const padding = match[1].endsWith("==") ? 2 : match[1].endsWith("=") ? 1 : 0;
  return (match[1].length / 4) * 3 - padding;
}

const isOneOf = (value: unknown, allowed: readonly string[]): boolean => typeof value === "string" && allowed.includes(value);

const optionalOneOf = (value: unknown, allowed: readonly string[]): boolean => value === undefined || isOneOf(value, allowed);

const optionalBoolean = (value: unknown): boolean => value === undefined || typeof value === "boolean";

/** One line of text: 1..max code points and no control characters. */
function plainText(value: unknown, min: number, max: number): boolean {
  if (typeof value !== "string") return false;
  const length = Array.from(value).length;
  return length >= min && length <= max && !CONTROL_CHARS.test(value);
}

/** Body text may also contain line breaks and tabs. */
function bodyText(value: unknown, min: number, max: number): boolean {
  if (typeof value !== "string") return false;
  const length = Array.from(value).length;
  return length >= min && length <= max && !BODY_CONTROL_CHARS.test(value);
}

/** Links are HTTPS only; the renderer opens them through the injected `openExternal`. */
export function isHttpsUrl(value: unknown): value is string {
  if (!plainText(value, 1, 2048)) return false;
  try {
    const url = new URL(value as string);
    return url.protocol === "https:" && url.hostname !== "";
  } catch {
    return false;
  }
}

/** Images accept only the data URLs the native side writes after validating the package file. */
export function isPluginImageSrc(value: unknown): value is string {
  return typeof value === "string" && DATA_IMAGE_URL.test(value);
}

class TreeWalker {
  private nodes = 0;
  private readonly controlIds = new Set<string>();
  private readonly actionOwners = new Map<string, number>();
  private lists = 0;
  /** Bytes of image `src` values; the pre-rewrite size check excludes them. */
  imageSourceBytes = 0;

  walk(node: unknown, depth: number, inForm: boolean): void {
    this.nodes += 1;
    ensure(this.nodes <= MAX_TREE_NODES, "tree has too many nodes");
    ensure(depth <= MAX_TREE_DEPTH, "tree is nested too deeply");
    ensure(isRecord(node), "node is not an object");
    if (typeof node.type === "string" && Object.hasOwn(FIELDS, node.type)) onlyFields(node, FIELDS[node.type as keyof typeof FIELDS]);
    switch (node.type) {
      case "stack":
        ensure(optionalOneOf(node.gap, GAPS), "invalid gap");
        return this.children(node.children, depth, inForm);
      case "row":
        ensure(optionalOneOf(node.gap, GAPS), "invalid gap");
        ensure(optionalOneOf(node.align, ROW_ALIGN), "invalid align");
        ensure(optionalBoolean(node.wrap), "invalid wrap");
        return this.children(node.children, depth, inForm);
      case "heading":
        ensure(node.level === 2 || node.level === 3, "heading level must be 2 or 3");
        return ensure(bodyText(node.text, 1, MAX_STRING), "invalid heading text");
      case "text":
        ensure(bodyText(node.text, 0, MAX_STRING), "invalid text");
        ensure(optionalOneOf(node.tone, TONES), "invalid tone");
        ensure(optionalBoolean(node.muted) && optionalBoolean(node.monospace), "invalid text flags");
        return;
      case "list":
        return this.list(node.items);
      case "table":
        return this.table(node.columns, node.rows);
      case "keyValue":
        return this.keyValue(node.items);
      case "badge":
        ensure(bodyText(node.text, 1, 40), "invalid badge text");
        return ensure(optionalOneOf(node.tone, TONES), "invalid tone");
      case "button":
        this.control(node.id);
        ensure(plainText(node.label, 1, 40), "invalid button label");
        ensure(optionalOneOf(node.variant, BUTTON_VARIANTS), "invalid button variant");
        return ensure(optionalBoolean(node.disabled), "invalid disabled");
      case "link":
        ensure(isHttpsUrl(node.url), "link must be https");
        return ensure(plainText(node.label, 1, 120), "invalid link label");
      case "textInput":
        this.control(node.id);
        ensure(plainText(node.label, 1, 120), "invalid textInput label");
        ensure(node.value === undefined || bodyText(node.value, 0, 10_000), "textInput value too long");
        ensure(node.placeholder === undefined || plainText(node.placeholder, 0, 120), "invalid placeholder");
        ensure(optionalBoolean(node.multiline), "invalid multiline");
        return ensure(node.maxLength === undefined || (Number.isInteger(node.maxLength) && (node.maxLength as number) >= 1 && (node.maxLength as number) <= 10_000), "invalid maxLength");
      case "select":
        this.control(node.id);
        ensure(plainText(node.label, 1, 120), "invalid select label");
        return this.select(node.options, node.value);
      case "switch":
        this.control(node.id);
        ensure(plainText(node.label, 1, 120), "invalid switch label");
        ensure(typeof node.checked === "boolean", "invalid switch state");
        return ensure(node.description === undefined || plainText(node.description, 0, 280), "invalid switch description");
      case "form":
        ensure(!inForm, "form cannot be nested inside another form");
        this.control(node.id);
        ensure(plainText(node.submitLabel, 1, 40), "invalid submitLabel");
        return this.children(node.children, depth, true);
      case "divider":
        return;
      case "empty":
        ensure(plainText(node.title, 1, 120), "invalid empty title");
        return ensure(node.text === undefined || bodyText(node.text, 0, MAX_STRING), "invalid empty text");
      case "image": {
        ensure(isPluginImageSrc(node.src), "image src must be a data:image URL");
        const bytes = decodedImageBytes(node.src as string);
        ensure(bytes !== undefined, "image data is not base64");
        ensure(bytes <= MAX_IMAGE_BYTES, "image exceeds 512 KiB");
        this.imageSourceBytes += (node.src as string).length;
        ensure(plainText(node.alt, 0, 280), "invalid image alt");
        for (const size of [node.width, node.height]) {
          ensure(size === undefined || (Number.isInteger(size) && (size as number) >= 1 && (size as number) <= 640), "image size out of range");
        }
        return;
      }
      default:
        throw new InvalidTree("unknown node type");
    }
  }

  /** Every control id is unique across the whole tree. */
  finish(): void {
    for (const action of this.actionOwners.keys()) {
      ensure(!this.controlIds.has(action), "list actionId equals a node id");
    }
  }

  private children(children: unknown, depth: number, inForm: boolean): void {
    ensure(Array.isArray(children), "children must be an array");
    for (const child of children) this.walk(child, depth + 1, inForm);
  }

  private control(id: unknown): void {
    ensure(typeof id === "string" && NODE_ID.test(id), "invalid node id");
    ensure(!this.controlIds.has(id), "duplicate node id");
    this.controlIds.add(id);
  }

  private list(items: unknown): void {
    ensure(Array.isArray(items) && items.length <= 500, "list has too many items");
    this.lists += 1;
    const list = this.lists;
    for (const item of items) {
      ensure(isRecord(item), "invalid list item");
      onlyFields(item, FIELDS.listItem);
      ensure(plainText(item.id, 1, 64), "invalid list item id");
      ensure(plainText(item.title, 1, 120), "invalid list item title");
      ensure(item.subtitle === undefined || plainText(item.subtitle, 0, MAX_STRING), "list item subtitle too long");
      ensure(item.trailing === undefined || plainText(item.trailing, 0, 40), "list item trailing too long");
      if (item.badge !== undefined) {
        ensure(isRecord(item.badge) && bodyText(item.badge.text, 1, 40), "invalid list item badge");
        onlyFields(item.badge, FIELDS.listItemBadge);
        ensure(optionalOneOf(item.badge.tone, TONES), "invalid list item badge tone");
      }
      if (item.actionId !== undefined) {
        ensure(typeof item.actionId === "string" && NODE_ID.test(item.actionId), "invalid list item actionId");
        const owner = this.actionOwners.get(item.actionId) ?? list;
        ensure(owner === list, "list actionId used by two lists");
        this.actionOwners.set(item.actionId, list);
      }
    }
  }

  private table(columns: unknown, rows: unknown): void {
    ensure(Array.isArray(columns) && columns.length >= 1 && columns.length <= 12, "table needs 1 to 12 columns");
    const columnIds = new Set<string>();
    for (const column of columns) {
      ensure(isRecord(column), "invalid table column");
      onlyFields(column, FIELDS.tableColumn);
      ensure(plainText(column.id, 1, 32), "invalid table column id");
      ensure(plainText(column.label, 1, 120), "invalid table column label");
      ensure(optionalOneOf(column.align, COLUMN_ALIGN), "invalid table column align");
      ensure(!columnIds.has(column.id as string), "duplicate table column id");
      columnIds.add(column.id as string);
    }
    ensure(Array.isArray(rows) && rows.length <= 500, "table has too many rows");
    const rowIds = new Set<string>();
    for (const row of rows) {
      ensure(isRecord(row) && plainText(row.id, 1, 64), "invalid table row id");
      onlyFields(row, FIELDS.tableRow);
      ensure(!rowIds.has(row.id as string), "duplicate table row id");
      rowIds.add(row.id as string);
      ensure(isRecord(row.cells), "invalid table cells");
      for (const [key, value] of Object.entries(row.cells)) {
        ensure(columnIds.has(key), "table cell has no column");
        ensure(plainText(value, 0, MAX_STRING), "table cell too long");
      }
    }
  }

  private keyValue(items: unknown): void {
    ensure(Array.isArray(items) && items.length <= 100, "keyValue has too many items");
    for (const item of items) {
      ensure(isRecord(item) && plainText(item.label, 1, 120) && plainText(item.value, 0, MAX_STRING), "invalid keyValue item");
      onlyFields(item, FIELDS.keyValueItem);
    }
  }

  private select(options: unknown, value: unknown): void {
    ensure(Array.isArray(options) && options.length >= 1 && options.length <= 100, "select needs 1 to 100 options");
    const values = new Set<string>();
    for (const option of options) {
      ensure(isRecord(option) && plainText(option.value, 0, 120) && plainText(option.label, 1, 120), "invalid select option");
      onlyFields(option, FIELDS.selectOption);
      ensure(!values.has(option.value as string), "duplicate select option value");
      values.add(option.value as string);
    }
    ensure(value === undefined || (typeof value === "string" && values.has(value)), "select value is not an option");
  }
}

/** Re-validates a tree received over the bridge. Callers show the frame's error state when `ok` is false. */
export function validateUiTree(value: unknown): TreeCheck {
  try {
    ensure(isRecord(value) && value.version === 1, "unsupported tree version");
    onlyFields(value, FIELDS.tree);
    const bytes = new TextEncoder().encode(JSON.stringify(value)).byteLength;
    ensure(bytes <= MAX_REWRITTEN_TREE_BYTES, "tree exceeds 4 MiB after image rewrite");
    const walker = new TreeWalker();
    walker.walk(value.root, 1, false);
    walker.finish();
    ensure(bytes - walker.imageSourceBytes <= MAX_TREE_BYTES, "tree exceeds 256 KiB");
    return { ok: true, tree: value as unknown as UiTree };
  } catch (error) {
    return { ok: false, reason: error instanceof Error ? error.message : "invalid tree" };
  }
}
