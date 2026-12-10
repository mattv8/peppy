import { chmodSync, lstatSync, mkdirSync, mkdtempSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve } from "node:path";
import { checkPackage } from "./package.js";

export interface CliStreams {
  out(text: string): void;
  err(text: string): void;
}

const USAGE = [
  "Usage:",
  "  peppy-plugin check <dir>",
  "  peppy-plugin pack <dir> --out <file.zip>",
  "Executes plugin source in Node: trusted source only; not a sandbox.",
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
  streams.err("notice: executes plugin source in Node; trusted source only, not a sandbox\n");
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
  const parsed = parsePackArgs(args);
  if (parsed === undefined) {
    streams.err(USAGE);
    return 2;
  }
  const { root, target } = parsed;
  if (isInside(root, target)) {
    streams.err("error: write the ZIP outside the plugin folder\n");
    return 2;
  }

  streams.err("notice: executes plugin source in Node; trusted source only, not a sandbox\n");
  const result = checkPackage(root);
  if (result.issues.length > 0 || !result.zip) {
    for (const issue of result.issues) {
      streams.err(`error: ${issue}\n`);
    }
    return 1;
  }
  const status = writeAtomicZip(root, target, result.zip, streams);
  if (status !== 0) return status;
  streams.out(`wrote ${target} (${result.zip.length} bytes, ${result.files.length} files)\n`);
  return 0;
}

function parsePackArgs(args: readonly string[]): { root: string; target: string } | undefined {
  const positional: string[] = [];
  let out: string | undefined;
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === "--out") {
      out = args[index + 1];
      index += 1;
    } else if (arg.startsWith("--")) {
      return undefined;
    } else {
      positional.push(arg);
    }
  }
  if (positional.length !== 1 || out === undefined) {
    return undefined;
  }

  return { root: resolve(positional[0]), target: resolve(out) };
}

function writeAtomicZip(root: string, target: string, zip: Buffer, streams: CliStreams): number {
  let temporary: string | undefined;
  try {
    mkdirSync(dirname(target), { recursive: true });
    const parent = realpathSync(dirname(target));
    if (isInside(realpathSync(root), parent)) {
      streams.err("error: write the ZIP outside the plugin folder\n");
      return 2;
    }
    const destination = join(parent, basename(target));
    let mode: number | undefined;
    try {
      const existing = lstatSync(destination);
      if (existing.isFile()) mode = existing.mode & 0o777;
    } catch (error) {
      if ((error as { code?: string }).code !== "ENOENT") throw error;
    }
    temporary = mkdtempSync(join(parent, ".peppy-pack-"));
    const draft = join(temporary, "package.zip");
    writeFileSync(draft, zip, { mode: mode ?? 0o666 });
    if (mode !== undefined) chmodSync(draft, mode);
    renameSync(draft, destination);
  } catch (error) {
    streams.err(`error: cannot write ZIP (${error instanceof Error ? error.message : "unknown error"})\n`);
    return 1;
  } finally {
    if (temporary !== undefined) {
      try {
        rmSync(temporary, { recursive: true, force: true });
      } catch {
        streams.err("warning: could not remove temporary package directory\n");
      }
    }
  }
  return 0;
}

function isInside(root: string, target: string): boolean {
  const rel = relative(root, target);
  return rel === "" || (rel.split(/[\\/]/)[0] !== ".." && !isAbsolute(rel));
}
