import ts from "@peppy/typescript-ast";
import { BROWSER_ERROR_CODES, INVOCATIONS } from "@peppy/browser-runtime/host";
import { describe, expect, it } from "vitest";

const BRIDGE_SOURCE = "./browser-bridge.ts";
const HOST_SOURCE = "../../../packages/browser-runtime/src/host.ts";
const RPC_ALLOWLIST_SOURCE = "../../../packages/browser-runtime/src/rpc-allowlist.ts";
const DESKTOP_ERROR_FIXTURE = "../../../packages/contracts/fixtures/bridge-error-codes.json";
const WORKER_PRIVATE_PREFIX = "_worker_";
const BRIDGE_CALL_NAMES = new Set(["call", "mediaOpen"]);
const ALLOWLIST_SET_NAMES = new Set(["NATIVE_ONLY", "HISTORY_COMMANDS"]);

/** Browser-emittable codes that the desktop fixture does not list. Adding one must be a deliberate edit here. */
const BROWSER_ONLY_ERROR_CODES = [
  "admission_key_unavailable", "already-open", "busy", "device-revoked", "device_not_eligible", "epoch-mismatch", "http-401", "http-403",
  "identity-exists", "identity-unavailable", "invalid-profile", "invalid-rotation", "promotion_limited", "request-too-large", "stale_device_epoch", "unavailable", "unknown-command",
];

function sourceAt(relativePath: string): string {
  const path = decodeURIComponent(new URL(relativePath, import.meta.url).pathname);
  return ts.sys.readFile(path) ?? "";
}

function parseTypeScript(relativePath: string): ts.SourceFile {
  return ts.createSourceFile(relativePath, sourceAt(relativePath), ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
}

function walk(node: ts.Node, visit: (node: ts.Node) => void): void {
  visit(node);
  ts.forEachChild(node, child => walk(child, visit));
}

function stringText(node: ts.Node | undefined): string | undefined {
  return node && (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) ? node.text : undefined;
}

function propertyNameText(name: ts.PropertyName): string | undefined {
  return ts.isIdentifier(name) || ts.isStringLiteral(name) ? name.text : undefined;
}

function calleeName(expression: ts.Expression): string | undefined {
  if (ts.isIdentifier(expression)) return expression.text;
  return ts.isPropertyAccessExpression(expression) ? expression.name.text : undefined;
}

function isCommandReference(expression: ts.Expression): boolean {
  return (ts.isIdentifier(expression) || ts.isPropertyAccessExpression(expression)) && calleeName(expression) === "command";
}

function bridgeCommandNames(): string[] {
  const names: string[] = [];
  walk(parseTypeScript(BRIDGE_SOURCE), node => {
    if (!ts.isCallExpression(node) || !BRIDGE_CALL_NAMES.has(calleeName(node.expression) ?? "")) return;
    const command = stringText(node.arguments[0]);
    if (command !== undefined) names.push(command);
  });
  return names;
}

function allowlistDeclarationCommands(name: string, initializer: ts.Expression): string[] {
  if (name === "INVOCATIONS" && ts.isObjectLiteralExpression(initializer)) {
    return initializer.properties.flatMap(property => {
      const command = ts.isPropertyAssignment(property) ? propertyNameText(property.name) : undefined;
      return command === undefined ? [] : [command];
    });
  }
  const isSetLiteral = ALLOWLIST_SET_NAMES.has(name) && ts.isNewExpression(initializer) && ts.isIdentifier(initializer.expression) && initializer.expression.text === "Set";
  const setArgument = isSetLiteral ? initializer.arguments?.[0] : undefined;
  const elements = setArgument && ts.isArrayLiteralExpression(setArgument) ? setArgument.elements : [];
  return elements.flatMap(element => {
    const command = stringText(element);
    return command === undefined ? [] : [command];
  });
}

function dispatchedCommands(sourceFile: ts.SourceFile): string[] {
  const commands: string[] = [];
  walk(sourceFile, node => {
    if (ts.isCaseClause(node)) {
      const command = stringText(node.expression);
      if (command !== undefined) commands.push(command);
    } else if (ts.isBinaryExpression(node) && node.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken) {
      const other = isCommandReference(node.left) ? node.right : isCommandReference(node.right) ? node.left : undefined;
      const command = stringText(other);
      if (command !== undefined) commands.push(command);
    } else if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer) {
      commands.push(...allowlistDeclarationCommands(node.name.text, node.initializer));
    }
  });
  return commands;
}

function handledCommands(): Set<string> {
  const commands = new Set<string>(Object.keys(INVOCATIONS));
  for (const relativePath of [HOST_SOURCE, RPC_ALLOWLIST_SOURCE]) {
    for (const command of dispatchedCommands(parseTypeScript(relativePath))) commands.add(command);
  }
  return commands;
}

describe("renderer command allowlist", () => {
  it("handles every command the browser bridge sends", () => {
    const names = [...new Set(bridgeCommandNames())];
    const handled = handledCommands();
    expect(names.length).toBeGreaterThan(90);
    expect(names.filter(name => !handled.has(name))).toEqual([]);
  });

  it("never routes renderer commands to worker-private core commands", () => {
    const renderer = [...Object.keys(INVOCATIONS), ...bridgeCommandNames()];
    expect(renderer.filter(name => name.startsWith(WORKER_PRIVATE_PREFIX))).toEqual([]);
    expect(Object.values(INVOCATIONS).map(invocation => invocation.coreCommand).filter(command => command.startsWith(WORKER_PRIVATE_PREFIX))).toEqual([]);
  });
});

describe("browser error-code allowlist", () => {
  it("is the single source of renderer codes, and differs from the desktop fixture only by the listed browser-only codes", () => {
    const desktopCodes: string[] = JSON.parse(sourceAt(DESKTOP_ERROR_FIXTURE));
    const browserOnly = [...BROWSER_ERROR_CODES].filter(code => !desktopCodes.includes(code)).sort();
    expect(browserOnly).toEqual(BROWSER_ONLY_ERROR_CODES);
  });

  it("keeps the desktop codes the browser maps to their own category", () => {
    for (const code of ["stale-draft", "draft-moved", "invalid-request", "media-pending", "contact-book-deleted"]) {
      expect(BROWSER_ERROR_CODES.has(code)).toBe(true);
    }
  });
});
