import type {
  ButtonVariant,
  Gap,
  KeyValueItem,
  ListItem,
  PeppyUi,
  RowAlign,
  SelectOption,
  TableColumn,
  TableRow,
  Tone,
  UiNode,
  UiTree,
} from "../types/peppy.js";

/** Drops undefined fields so the node serializes as plain JSON. */
function node<T extends UiNode>(value: T): T {
  return Object.fromEntries(Object.entries(value).filter(([, field]) => field !== undefined)) as T;
}

/** Builders for UI tree nodes. Plain JSON works too; these only save typing. */
export const ui = {
  tree: (root: UiNode): UiTree => ({ version: 1, root }),
  stack: (children: UiNode[], gap?: Gap): UiNode => node<UiNode>({ type: "stack", gap, children }),
  row: (children: UiNode[], options: { gap?: Gap; align?: RowAlign; wrap?: boolean } = {}): UiNode =>
    node<UiNode>({ type: "row", ...options, children }),
  heading: (level: 2 | 3, text: string): UiNode => ({ type: "heading", level, text }),
  text: (text: string, options: { tone?: Tone; muted?: boolean; monospace?: boolean } = {}): UiNode =>
    node<UiNode>({ type: "text", text, ...options }),
  list: (items: ListItem[]): UiNode => ({ type: "list", items }),
  table: (columns: TableColumn[], rows: TableRow[]): UiNode => ({ type: "table", columns, rows }),
  keyValue: (items: KeyValueItem[]): UiNode => ({ type: "keyValue", items }),
  badge: (text: string, tone?: Tone): UiNode => node<UiNode>({ type: "badge", text, tone }),
  button: (id: string, label: string, options: { variant?: ButtonVariant; disabled?: boolean } = {}): UiNode =>
    node<UiNode>({ type: "button", id, label, ...options }),
  link: (url: string, label: string): UiNode => ({ type: "link", url, label }),
  textInput: (
    id: string,
    label: string,
    options: { value?: string; placeholder?: string; multiline?: boolean; maxLength?: number } = {},
  ): UiNode => node<UiNode>({ type: "textInput", id, label, ...options }),
  select: (id: string, label: string, options: SelectOption[], value?: string): UiNode =>
    node<UiNode>({ type: "select", id, label, options, value }),
  switch: (id: string, label: string, checked: boolean, description?: string): UiNode =>
    node<UiNode>({ type: "switch", id, label, checked, description }),
  form: (id: string, submitLabel: string, children: UiNode[]): UiNode => ({ type: "form", id, submitLabel, children }),
  divider: (): UiNode => ({ type: "divider" }),
  empty: (title: string, text?: string): UiNode => node<UiNode>({ type: "empty", title, text }),
  image: (src: string, alt: string, size: { width?: number; height?: number } = {}): UiNode =>
    node<UiNode>({ type: "image", src, alt, ...size }),
} satisfies PeppyUi;
