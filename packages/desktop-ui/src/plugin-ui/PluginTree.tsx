import { createContext, useCallback, useContext, useEffect, useMemo, useState, type CSSProperties, type ReactElement } from "react";
import { ExternalLink } from "lucide-react";
import type { Gap, RowAlign, Tone, UiEvent, UiNode, UiTree } from "@peppy/generated/plugins";
import { controlDomId } from "./domId";
import { isPluginImageSrc, isHttpsUrl } from "./validateTree";

export type PluginTreeProps = {
  /** Must already be validated with `validateUiTree`. */
  tree: UiTree;
  /** Prefix for generated DOM ids: `plugin-<domId>-<surface>`. */
  scope: string;
  onEvent?(event: UiEvent): void;
  /** Injected host opener. Links are disabled when it is absent. */
  openExternal?(url: string): void;
};

type FormValue = string | boolean;
type FormState = { values: Record<string, FormValue>; setValue(id: string, value: FormValue): void };
type FormNode = Extract<UiNode, { type: "form" }>;
type RenderContext = { scope: string; boundaryIds: Map<UiNode, string>; onEvent?(event: UiEvent): void; openExternal?(url: string): void };

const FormContext = createContext<FormState | null>(null);

const GAP_PX: Record<Gap, number> = { none: 0, small: 4, medium: 8, large: 16 };
const BUTTON_CLASS = { primary: "primary-button", secondary: "secondary-button", danger: "destructive-button" } as const;

const toneAttribute = (tone: Tone | undefined): string => tone ?? "neutral";
const gapStyle = (gap: Gap | undefined): CSSProperties => ({ "--plugin-gap": `${GAP_PX[gap ?? "medium"]}px` }) as CSSProperties;
const hasOwn = (record: Record<string, string>, key: string): boolean => Object.hasOwn(record, key);

/**
 * DOM ids for list and table boundaries. A list with an `actionId` takes it (the validator makes it unique to one list);
 * otherwise, and for every table, the id is the boundary's position among the tree's lists or tables, because the contract gives them no id.
 */
function boundaryIds(root: UiNode, scope: string): Map<UiNode, string> {
  const ids = new Map<UiNode, string>();
  let lists = 0;
  let tables = 0;
  const visit = (node: UiNode): void => {
    if (node.type === "list") {
      const action = node.items.find(item => item.actionId !== undefined)?.actionId;
      ids.set(node, action !== undefined ? `${scope}-list-${action}` : `${scope}-list-${++lists}`);
    } else if (node.type === "table") {
      ids.set(node, `${scope}-table-${++tables}`);
    }
    if (node.type === "stack" || node.type === "row" || node.type === "form") node.children.forEach(visit);
  };
  visit(root);
  return ids;
}

/** Renders a validated UiTree with desktop-ui tokens. Plugin text is always React text, never markup. */
export function PluginTree({ tree, scope, onEvent, openExternal }: PluginTreeProps): ReactElement {
  const boundaryIdMap = useMemo(() => boundaryIds(tree.root, scope), [tree.root, scope]);
  return <div className="plugin-ui-tree" data-plugin-tree="">{renderNode(tree.root, { scope, boundaryIds: boundaryIdMap, onEvent, openExternal })}</div>;
}

function renderNode(node: UiNode, ctx: RenderContext): ReactElement | null {
  switch (node.type) {
    case "stack":
      return <div className="plugin-ui-stack" style={gapStyle(node.gap)}>{renderChildren(node.children, ctx)}</div>;
    case "row":
      return (
        <div
          className="plugin-ui-row"
          style={{
            ...gapStyle(node.gap),
            alignItems: rowAlignItems(node.align),
            justifyContent: node.align === "between" ? "space-between" : undefined,
            flexWrap: node.wrap === false ? "nowrap" : "wrap",
          } as CSSProperties}
        >
          {renderChildren(node.children, ctx)}
        </div>
      );
    case "heading":
      return node.level === 2 ? <h2 className="plugin-ui-heading">{node.text}</h2> : <h3 className="plugin-ui-heading" data-level="3">{node.text}</h3>;
    case "text":
      return (
        <p className="plugin-ui-text" data-tone={node.tone && node.tone !== "neutral" ? node.tone : undefined} data-muted={node.muted ? "" : undefined} data-monospace={node.monospace ? "" : undefined}>
          {node.text}
        </p>
      );
    case "list":
      return (
        <ul className="plugin-ui-list" id={ctx.boundaryIds.get(node)} data-plugin-list="">
          {node.items.map((item, index) => <li key={`${index}:${item.id}`} data-plugin-list-item={item.id}>{renderListItem(item, ctx)}</li>)}
        </ul>
      );
    case "table":
      return <PluginTable id={ctx.boundaryIds.get(node)} columns={node.columns} rows={node.rows} />;
    case "keyValue":
      return <dl className="plugin-ui-kv">{node.items.map((item, index) => <div key={index}><dt>{item.label}</dt><dd>{item.value}</dd></div>)}</dl>;
    case "badge":
      return <Badge text={node.text} tone={node.tone} />;
    case "button":
      return <PluginButton node={node} ctx={ctx} />;
    case "link":
      return <PluginLink url={node.url} label={node.label} openExternal={ctx.openExternal} />;
    case "textInput":
      return <PluginTextInput node={node} ctx={ctx} />;
    case "select":
      return <PluginSelect node={node} ctx={ctx} />;
    case "switch":
      return <PluginSwitch node={node} ctx={ctx} />;
    case "form":
      return <PluginForm node={node} ctx={ctx} />;
    case "divider":
      return <hr className="plugin-ui-divider" />;
    case "empty":
      return <div className="plugin-ui-empty"><strong>{node.title}</strong>{node.text ? <p>{node.text}</p> : null}</div>;
    case "image":
      return isPluginImageSrc(node.src) ? <img className="plugin-ui-image" src={node.src} alt={node.alt} width={node.width} height={node.height} /> : null;
    default:
      return null;
  }
}

function renderChildren(children: UiNode[], ctx: RenderContext): ReactElement[] {
  return children.map((child, index) => <RenderedNode key={index} node={child} ctx={ctx} />);
}

function RenderedNode({ node, ctx }: { node: UiNode; ctx: RenderContext }): ReactElement | null {
  return renderNode(node, ctx);
}

function rowAlignItems(align: RowAlign | undefined): CSSProperties["alignItems"] {
  if (align === "end") return "flex-end";
  if (align === "center" || align === "between") return "center";
  return "flex-start";
}

function Badge({ text, tone }: { text: string; tone?: Tone }): ReactElement {
  return <span className={tone === "info" ? "plugin-ui-badge plugin-ui-badge-info" : "plugin-ui-badge"} data-tone={toneAttribute(tone)}>{text}</span>;
}

function renderListItem(item: Extract<UiNode, { type: "list" }>["items"][number], ctx: RenderContext): ReactElement {
  const content = (
    <>
      <span className="plugin-ui-list-copy">
        <b>{item.title}</b>
        {item.subtitle ? <small>{item.subtitle}</small> : null}
      </span>
      {item.trailing ? <span data-trailing="">{item.trailing}</span> : null}
      {item.badge ? <Badge text={item.badge.text} tone={item.badge.tone} /> : null}
    </>
  );
  if (item.actionId === undefined) return <div className="plugin-ui-list-item">{content}</div>;
  const actionId = item.actionId;
  return (
    <button type="button" className="plugin-ui-list-item" onClick={() => ctx.onEvent?.({ type: "click", id: actionId, itemId: item.id })}>
      {content}
    </button>
  );
}

function PluginTable({ id, columns, rows }: { id?: string; columns: Extract<UiNode, { type: "table" }>["columns"]; rows: Extract<UiNode, { type: "table" }>["rows"] }): ReactElement {
  return (
    <div className="plugin-ui-table-wrap">
      <table className="plugin-ui-table" id={id} data-plugin-table="">
        <thead>
          <tr>
            {columns.map(column => <th key={column.id} scope="col" data-align={column.align ?? "start"}>{column.label}</th>)}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, rowIndex) => (
            <tr key={`${rowIndex}:${row.id}`}>
              {columns.map(column => <td key={column.id} data-align={column.align ?? "start"}>{hasOwn(row.cells, column.id) ? row.cells[column.id] : ""}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function PluginButton({ node, ctx }: { node: Extract<UiNode, { type: "button" }>; ctx: RenderContext }): ReactElement {
  return (
    <button
      type="button"
      id={controlDomId(ctx.scope, node.id)}
      data-plugin-control-id={node.id}
      className={BUTTON_CLASS[node.variant ?? "secondary"]}
      disabled={node.disabled}
      onClick={() => ctx.onEvent?.({ type: "click", id: node.id })}
    >
      {node.label}
    </button>
  );
}

function PluginLink({ url, label, openExternal }: { url: string; label: string; openExternal?(url: string): void }): ReactElement {
  const safe = isHttpsUrl(url);
  return (
    <button type="button" className="link-button" disabled={!openExternal || !safe} onClick={() => openExternal?.(url)}>
      <ExternalLink size={13} strokeWidth={1.75} aria-hidden />
      <span>{label}</span>
      <span className="sr-only"> (opens in your browser)</span>
    </button>
  );
}

function PluginTextInput({ node, ctx }: { node: Extract<UiNode, { type: "textInput" }>; ctx: RenderContext }): ReactElement {
  const form = useContext(FormContext);
  const [local, setLocal] = useState(node.value ?? "");
  useEffect(() => setLocal(node.value ?? ""), [node.value]);
  const value = form ? String(form.values[node.id] ?? "") : local;
  const onChange = (next: string) => (form ? form.setValue(node.id, next) : setLocal(next));
  const id = controlDomId(ctx.scope, node.id);
  const common = {
    id,
    value,
    placeholder: node.placeholder,
    maxLength: node.maxLength,
    autoComplete: "off",
    "data-plugin-control-id": node.id,
    onChange: (event: { target: { value: string } }) => onChange(event.target.value),
  };
  return (
    <label className="plugin-ui-field">
      <span>{node.label}</span>
      {node.multiline ? <textarea {...common} /> : <input type="text" {...common} />}
    </label>
  );
}

function PluginSelect({ node, ctx }: { node: Extract<UiNode, { type: "select" }>; ctx: RenderContext }): ReactElement {
  const form = useContext(FormContext);
  const [local, setLocal] = useState(node.value ?? node.options[0]?.value ?? "");
  useEffect(() => setLocal(node.value ?? node.options[0]?.value ?? ""), [node.value, node.options]);
  const value = form ? String(form.values[node.id] ?? "") : local;
  const onChange = (next: string) => {
    if (form) {
      form.setValue(node.id, next);
      return;
    }
    setLocal(next);
    ctx.onEvent?.({ type: "change", id: node.id, value: next });
  };
  return (
    <label className="plugin-ui-field">
      <span>{node.label}</span>
      <select id={controlDomId(ctx.scope, node.id)} data-plugin-control-id={node.id} value={value} onChange={event => onChange(event.target.value)}>
        {node.options.map(option => <option key={option.value} value={option.value}>{option.label}</option>)}
      </select>
    </label>
  );
}

function PluginSwitch({ node, ctx }: { node: Extract<UiNode, { type: "switch" }>; ctx: RenderContext }): ReactElement {
  const form = useContext(FormContext);
  const [local, setLocal] = useState(node.checked);
  useEffect(() => setLocal(node.checked), [node.checked]);
  const checked = form ? Boolean(form.values[node.id]) : local;
  const id = controlDomId(ctx.scope, node.id);
  const onChange = (next: boolean) => {
    if (form) {
      form.setValue(node.id, next);
      return;
    }
    setLocal(next);
    ctx.onEvent?.({ type: "change", id: node.id, value: next });
  };
  return (
    <div className="plugin-ui-switch-row" data-plugin-control-id={node.id}>
      <label htmlFor={id}>
        <span>{node.label}</span>
        {node.description ? <small>{node.description}</small> : null}
      </label>
      <span className="plugin-ui-switch">
        <input id={id} type="checkbox" role="switch" checked={checked} onChange={event => onChange(event.target.checked)} />
      </span>
    </div>
  );
}

/** A form's values. The prototype is null so an input id such as `__proto__` is an ordinary key. */
type FormValues = Record<string, FormValue>;
const emptyValues = (): FormValues => Object.create(null) as FormValues;

/** Input values a form starts with, keyed by node id. Only stacks and rows can hold inputs. */
function collectFormValues(children: UiNode[], values: FormValues = emptyValues()): FormValues {
  for (const node of children) {
    if (node.type === "stack" || node.type === "row") collectFormValues(node.children, values);
    if (node.type === "textInput") values[node.id] = node.value ?? "";
    if (node.type === "select") values[node.id] = node.value ?? node.options[0]?.value ?? "";
    if (node.type === "switch") values[node.id] = node.checked;
  }
  return values;
}

function PluginForm({ node, ctx }: { node: FormNode; ctx: RenderContext }): ReactElement {
  const initial = useMemo(() => collectFormValues(node.children), [node.children]);
  const [values, setValues] = useState<FormValues>(initial);
  useEffect(() => setValues(initial), [initial]);
  const setValue = useCallback(
    (id: string, value: FormValue) =>
      setValues(previous => {
        const next = emptyValues();
        Object.assign(next, previous);
        next[id] = value;
        return next;
      }),
    [],
  );
  const state = useMemo<FormState>(() => ({ values, setValue }), [values, setValue]);
  return (
    <form
      id={controlDomId(ctx.scope, node.id)}
      className="plugin-ui-form"
      data-plugin-control-id={node.id}
      onSubmit={event => {
        event.preventDefault();
        ctx.onEvent?.({ type: "submit", id: node.id, values });
      }}
    >
      <FormContext.Provider value={state}>{renderChildren(node.children, ctx)}</FormContext.Provider>
      <div className="plugin-ui-form-actions">
        <button type="submit" className="primary-button" data-plugin-form-submit={node.id}>{node.submitLabel}</button>
      </div>
    </form>
  );
}
