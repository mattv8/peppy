import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, relative, resolve } from "node:path";
import { checkPackage } from "./package.js";

export interface CliStreams {
  out(text: string): void;
  err(text: string): void;
}

const USAGE = [
  "Usage:",
  "  peppy-plugin check <dir>",
  "  peppy-plugin pack <dir> --out <file.zip>",
  "",
].join("\n");

const defaultStreams: CliStreams = {
  out: (text) => process.stdout.write(text),
  err: (text) => process.stderr.write(text),
};

/** Runs the peppy-plugin CLI. Returns the process exit code: 0 ok, 1 invalid package, 2 usage. */
export function runCli(argv: readonly string[], streams: CliStreams = defaultStreams): number {
  const [command, ...args] = argv;
  if (command === "check") {
    return runCheck(args, streams);
  }
  if (command === "pack") {
    return runPack(args, streams);
  }
  streams.err(USAGE);
  return 2;
}

function runCheck(args: readonly string[], streams: CliStreams): number {
  if (args.length !== 1) {
    streams.err(USAGE);
    return 2;
  }
  const result = checkPackage(resolve(args[0]));
  if (result.issues.length > 0 || !result.manifest || !result.zip) {
    for (const issue of result.issues) {
      streams.err(`error: ${issue}\n`);
    }
    return 1;
  }
  streams.out(
    `ok: ${result.manifest.id} ${result.manifest.version} (${result.files.length} files, ${result.zip.length} bytes packed)\n`,
  );
  return 0;
}

function runPack(args: readonly string[], streams: CliStreams): number {
  const positional: string[] = [];
  let out: string | undefined;
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === "--out") {
      out = args[index + 1];
      index += 1;
    } else if (arg.startsWith("--")) {
      streams.err(USAGE);
      return 2;
    } else {
      positional.push(arg);
    }
  }
  if (positional.length !== 1 || out === undefined) {
    streams.err(USAGE);
    return 2;
  }

  const root = resolve(positional[0]);
  const target = resolve(out);
  if (isInside(root, target)) {
    streams.err("error: write the ZIP outside the plugin folder\n");
    return 2;
  }

  const result = checkPackage(root);
  if (result.issues.length > 0 || !result.zip) {
    for (const issue of result.issues) {
      streams.err(`error: ${issue}\n`);
    }
    return 1;
  }
  mkdirSync(dirname(target), { recursive: true });
  writeFileSync(target, result.zip);
  streams.out(`wrote ${target} (${result.zip.length} bytes, ${result.files.length} files)\n`);
  return 0;
}

function isInside(root: string, target: string): boolean {
  const rel = relative(root, target);
  return rel === "" || (rel.split(/[\\/]/)[0] !== ".." && !isAbsolute(rel));
}
