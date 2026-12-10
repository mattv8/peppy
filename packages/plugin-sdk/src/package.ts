import { closeSync, constants, fstatSync, lstatSync, openSync, opendirSync, readSync } from "node:fs";
import { join } from "node:path";
import { createHarness } from "./harness.js";
import { createZip } from "./zip.js";
import { LIMITS, checkRelativePath, hasImageExtension, imageMime, validateManifest } from "./validate.js";
import type { PluginManifest } from "../types/peppy.js";

export interface PackageFile {
  /** Forward-slash path relative to the package root. */
  readonly path: string;
  readonly absolutePath: string;
  readonly size: number;
  readonly bytes: Buffer;
}

export interface PackageCheck {
  readonly issues: string[];
  readonly manifest?: PluginManifest;
  readonly files: PackageFile[];
  /** Present only when `issues` is empty. */
  readonly zip?: Buffer;
}

/** Names left out of packages. Everything else in the folder is packed. */
const SKIPPED_NAMES = new Set([".git", "node_modules", ".DS_Store"]);

/** Collision key: Unicode NFC and lower case, as the desktop store compares names. */
function foldName(path: string): string {
  return path.normalize("NFC").toLowerCase();
}

/** Reads the file's first bytes and checks the image magic numbers. */
function isImage(file: PackageFile): boolean {
  return imageMime(file.bytes) !== undefined;
}

function readRegularFile(
  path: string,
  absolutePath: string,
  stats: ReturnType<typeof lstatSync>,
  unpacked: number,
  record: (result: PackageFile | string) => void,
): void {
  const fd = openSync(absolutePath, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0));
  try {
    const opened = fstatSync(fd);
    if (!opened.isFile() || opened.dev !== stats.dev || opened.ino !== stats.ino) {
      record(`${path}: file changed while opening`);
      return;
    }
    if (opened.nlink !== 1) {
      record(`${path}: hard links are not allowed`);
      return;
    }
    if (opened.size > LIMITS.fileBytes || unpacked + opened.size > LIMITS.unpackedBytes) {
      record(`${path}: package size limit exceeded`);
      return;
    }
    const buffer = Buffer.alloc(opened.size + 1);
    let length = 0;
    while (length < buffer.length) {
      const count = readSync(fd, buffer, length, buffer.length - length, null);
      if (count === 0) break;
      length += count;
    }
    const after = fstatSync(fd);
    if (length !== opened.size || after.size !== opened.size || after.mtimeMs !== opened.mtimeMs || after.ctimeMs !== opened.ctimeMs || after.nlink !== 1) {
      record(`${path}: file changed while reading`);
      return;
    }
    record({ path, absolutePath, size: length, bytes: buffer.subarray(0, length) });
  } finally {
    closeSync(fd);
  }
}

/** Lists the regular files under `root`, rejecting links and special files. */
export function collectFiles(root: string): { files: PackageFile[]; issues: string[] } {
  const files: PackageFile[] = [];
  const issues: string[] = [];

  try {
    if (lstatSync(root).isSymbolicLink()) {
      return { files, issues: [".: symbolic links are not allowed"] };
    }
  } catch (error) {
    return { files, issues: [`.: cannot read the folder (${error instanceof Error ? error.message.split(",")[0] : "unknown error"})`] };
  }
  const pending = [{ directory: root, prefix: "" }];
  let scanned = 0;
  let unpacked = 0;
  while (pending.length > 0) {
    const { directory, prefix } = pending.pop()!;
    try {
      const dir = opendirSync(directory);
      try {
        let entry: { name: string } | null;
        while ((entry = dir.readSync()) !== null) {
          const name = entry.name;
          if (++scanned > LIMITS.entriesScanned) {
            issues.push("package: exceeds the 2000 entry scan limit");
            return { files, issues };
          }
          if (SKIPPED_NAMES.has(name)) continue;
          const absolutePath = join(directory, name);
          const path = prefix === "" ? name : `${prefix}/${name}`;
          const stats = lstatSync(absolutePath);
          if (stats.isSymbolicLink()) {
            issues.push(`${path}: symbolic links are not allowed`);
          } else if (stats.isDirectory()) {
            pending.push({ directory: absolutePath, prefix: path });
          } else if (stats.isFile()) {
            if (files.length >= LIMITS.fileCount) {
              issues.push("package: file count exceeds the limit");
              return { files, issues };
            }
            readRegularFile(path, absolutePath, stats, unpacked, (file) => {
              if (typeof file === "string") {
                issues.push(file);
              } else {
                unpacked += file.size;
                files.push(file);
              }
            });
          } else {
            issues.push(`${path}: only regular files are allowed`);
          }
        }
      } finally {
        dir.closeSync();
      }
    } catch (error) {
      issues.push(`${prefix || "."}: cannot read the folder (${error instanceof Error ? error.message.split(",")[0] : "unknown error"})`);
    }
  }
  files.sort((a, b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0);
  return { files, issues };
}

/**
 * Checks a plugin folder the way `check` and `pack` need: the manifest, the package limits,
 * the names and assets, and that main.js loads and registers exactly the manifest's handlers.
 * Executes plugin source in Node: trusted source only, not a sandbox.
 */
export function checkPackage(root: string): PackageCheck {
  const { files, issues } = collectFiles(root);
  const byPath = new Map(files.map((file) => [file.path, file]));
  checkFileNames(files, issues);

  const manifestFile = byPath.get("peppy-plugin.json");
  if (!manifestFile) {
    issues.push("peppy-plugin.json: missing from the package root");
    return { issues, files };
  }

  return checkPackageManifest(files, issues, byPath, manifestFile);
}

function checkFileNames(files: PackageFile[], issues: string[]): void {
  for (const file of files) {
    const reason = checkRelativePath(file.path);
    if (reason) {
      issues.push(`${file.path}: name ${reason}`);
    }
  }
  const folded = new Map<string, string>();
  for (const file of files) {
    const key = foldName(file.path);
    const other = folded.get(key);
    if (other !== undefined) {
      issues.push(`${file.path}: collides with ${other} when case and Unicode are ignored`);
    }
    folded.set(key, file.path);
  }
  for (const file of files) {
    const parts = file.path.split("/");
    for (let depth = 1; depth < parts.length; depth += 1) {
      const prefix = parts.slice(0, depth).join("/");
      if (folded.has(foldName(prefix))) {
        issues.push(`${file.path}: needs ${prefix} to be a folder`);
      }
    }
  }

}

function checkPackageManifest(files: PackageFile[], issues: string[], byPath: Map<string, PackageFile>, manifestFile: PackageFile): PackageCheck {
  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(manifestFile.bytes));
  } catch (error) {
    issues.push(`peppy-plugin.json: ${error instanceof Error ? error.message : String(error)}`);
    return { issues, files };
  }
  const manifestIssues = validateManifest(parsed);
  issues.push(...manifestIssues);
  if (manifestIssues.length > 0) {
    return { issues, files };
  }
  const manifest = parsed as PluginManifest;

  if (manifest.icon !== undefined) {
    const icon = byPath.get(manifest.icon);
    if (!icon) {
      issues.push(`${manifest.icon}: manifest.icon names a file that is not in the package`);
    } else if (icon.size > LIMITS.iconBytes) {
      issues.push(`${manifest.icon}: icon is larger than 256 KiB`);
    } else if (!isImage(icon)) {
      issues.push(`${manifest.icon}: icon is not a PNG, JPEG or WebP image`);
    }
  }
  for (const file of files) {
    if (!file.path.startsWith("assets/")) {
      continue;
    }
    if (!hasImageExtension(file.path)) {
      issues.push(`${file.path}: assets must be .png, .jpg, .jpeg or .webp`);
    } else if (!isImage(file)) {
      issues.push(`${file.path}: asset is not a PNG, JPEG or WebP image`);
    }
  }

  const main = byPath.get(manifest.main);
  if (!main) {
    issues.push(`${manifest.main}: manifest.main names a file that is not in the package`);
    return { issues, manifest, files };
  }
  if (main.size > LIMITS.sourceBytes) {
    issues.push(`${manifest.main}: main.js is larger than 1 MiB`);
    return { issues, manifest, files };
  }

  try {
    let source: string;
    try {
      source = new TextDecoder("utf-8", { fatal: true }).decode(main.bytes);
    } catch {
      throw new Error("source must be valid UTF-8");
    }
    createHarness({ manifest, source });
  } catch (error) {
    issues.push(`${manifest.main}: ${error instanceof Error ? error.message : String(error)}`);
    return { issues, manifest, files };
  }

  if (issues.length > 0) {
    return { issues, manifest, files };
  }
  const zip = createZip(files.map((file) => ({ name: file.path, data: file.bytes })));
  if (zip.length > LIMITS.packedBytes) {
    issues.push("package: packed size exceeds 20 MiB");
    return { issues, manifest, files };
  }
  return { issues, manifest, files, zip };
}
