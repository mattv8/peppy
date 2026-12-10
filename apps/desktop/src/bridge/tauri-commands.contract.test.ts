import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import ts from "../../../../packages/typescript-ast/index.js";
import { expect, it } from "vitest";

it("uses only commands in the Tauri contract", () => {
  const source = readFileSync(resolve(__dirname, "bridge.ts"), "utf8");
  const contract = JSON.parse(
    readFileSync(resolve(__dirname, "../../../../packages/contracts/fixtures/tauri-commands.json"), "utf8"),
  ) as { command: string; args: string[] }[];
  const commands = new Map(contract.map(({ command, args }) => [command, args]));
  const file = ts.createSourceFile("bridge.ts", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  const calls: ts.CallExpression[] = [];
  const visit = (node: ts.Node): void => {
    if (ts.isCallExpression(node)) {
      let callee: ts.Expression = node.expression;
      while (ts.isParenthesizedExpression(callee)) callee = callee.expression;
      if (ts.isIdentifier(callee) && (callee.text === "invoke" || callee.text === "invokeRaw")) calls.push(node);
    }
    ts.forEachChild(node, visit);
  };
  visit(file);

  expect(calls.length).toBeGreaterThan(0);
  for (const call of calls) {
    let commandExpression = call.arguments[0];
    while (commandExpression && ts.isParenthesizedExpression(commandExpression)) commandExpression = commandExpression.expression;
    expect(commandExpression && ts.isStringLiteral(commandExpression), `non-literal command at ${file.getLineAndCharacterOfPosition(call.getStart()).line + 1}`).toBe(true);
    if (!commandExpression || !ts.isStringLiteral(commandExpression)) continue;
    const command = commandExpression.text;
    const args = commands.get(command);
    expect(args, `command ${command} is missing from the contract`).toBeDefined();
    let argument = call.arguments[1];
    while (argument && ts.isParenthesizedExpression(argument)) argument = argument.expression;
    if (!args || !argument || !ts.isObjectLiteralExpression(argument)) continue;
    for (const property of argument.properties) {
      if (ts.isSpreadAssignment(property)) continue;
      const name = property.name;
      expect(name && (ts.isIdentifier(name) || ts.isStringLiteral(name)), `non-static argument for ${command}`).toBe(true);
      if (name && (ts.isIdentifier(name) || ts.isStringLiteral(name))) {
        expect(args, `unexpected argument ${name.text} for ${command}`).toContain(name.text);
      }
    }
  }
});
